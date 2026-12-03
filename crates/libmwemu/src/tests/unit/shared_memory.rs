use crate::emu64;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::writes::{MemoryWriteCursor, WriteOrigin};
use crate::serialization::Serialization;

const FIRST: u64 = 0x4000_0000;
const SECOND: u64 = 0x5000_0000;
const PAGE: u64 = 0x1000;

fn views() -> Maps {
    let mut maps = Maps::default();
    let storage = maps
        .create_shared_storage(vec![0; 3 * PAGE as usize])
        .unwrap();
    maps.create_shared_view(
        "first",
        FIRST,
        3 * PAGE,
        storage,
        0,
        Permission::READ_WRITE_EXECUTE,
    )
    .unwrap();
    maps.create_shared_view(
        "second",
        SECOND,
        2 * PAGE,
        storage,
        PAGE,
        Permission::READ_WRITE,
    )
    .unwrap();
    maps
}

#[test]
fn views_share_scalar_bulk_and_direct_writes_with_independent_protection() {
    let mut maps = views();
    let mut writes = Vec::new();
    maps.drain_code_writes(&mut writes);
    maps.get_mem_by_addr_mut(SECOND)
        .unwrap()
        .write_dword(SECOND, 0x12345678);
    assert_eq!(maps.read_dword(FIRST + PAGE), Some(0x12345678));
    assert!(maps.has_code_writes());
    maps.drain_code_writes(&mut writes);
    assert!(writes.contains(&(0, u64::MAX)));
    assert!(!maps.has_code_writes());
    maps.get_mem_by_addr_mut(FIRST)
        .unwrap()
        .set_permission_range(FIRST + PAGE, PAGE, Permission::READ);
    assert!(!maps.write_byte(FIRST + PAGE, 0));
    assert!(maps.write_bytes(SECOND, &[1, 2, 3, 4]));
    assert_eq!(maps.read_dword(FIRST + PAGE), Some(0x04030201));
    assert!(maps.fill_range(SECOND + PAGE, 0xab, 16));
    assert_eq!(
        &maps.get_mem("first").get_bytes()[2 * PAGE as usize..2 * PAGE as usize + 4],
        &[0xab; 4]
    );
    maps.dealloc(FIRST);
    assert_eq!(maps.read_dword(SECOND), Some(0x04030201));
}

#[test]
fn partial_unmap_keeps_offsets_and_aliasing_of_the_remaining_view() {
    let mut maps = views();
    maps.unmap_range(FIRST + PAGE, PAGE);
    assert!(!maps.is_mapped(FIRST + PAGE));
    assert!(maps.write_dword(SECOND + PAGE, 0x12345678));
    assert_eq!(maps.read_dword(FIRST + 2 * PAGE), Some(0x12345678));
    assert!(maps.write_byte(FIRST, 0x42));
    assert!(maps.mem_test());
}

#[test]
fn clone_and_native_snapshot_preserve_aliases_without_sharing_with_the_source() {
    let mut emu = emu64();
    emu.maps = views();
    emu.maps.write_dword(SECOND, 1);
    let mut clone = emu.maps.clone();
    assert!(clone.has_code_writes());
    clone.write_dword(SECOND, 2);
    assert_eq!(clone.read_dword(FIRST + PAGE), Some(2));
    assert_eq!(emu.maps.read_dword(FIRST + PAGE), Some(1));
    let mut restored = Serialization::deserialize(&Serialization::serialize(&emu));
    restored.maps.write_dword(SECOND, 3);
    assert_eq!(restored.maps.read_dword(FIRST + PAGE), Some(3));
    assert_eq!(emu.maps.read_dword(FIRST + PAGE), Some(1));
}

#[test]
fn overlapping_alias_copy_reads_the_source_before_writing() {
    let mut maps = views();
    maps.write_bytes(SECOND, &[1, 2, 3, 4, 5]);
    assert!(maps.copy_range(FIRST + PAGE + 1, SECOND, 4));
    assert_eq!(maps.read_bytes(SECOND, 5).as_ref(), &[1, 1, 2, 3, 4]);
}

#[test]
fn cursors_see_committed_bytes_through_aliases_and_leave_decoder_writes_pending() {
    let mut maps = views();
    let mut first = maps.observe_writes();
    let mut second = first.clone();
    let location = first.location(&maps, FIRST + PAGE).unwrap();
    assert_eq!(second.location(&maps, SECOND), Some(location));
    assert_eq!(location.offset, PAGE);
    maps.get_mem_mut("first")
        .set_permission(Permission::READ_EXECUTE);
    maps.drain_code_writes(&mut Vec::new());

    assert!(!maps.write_byte(FIRST + PAGE, 9));
    assert!(!maps.write_word(SECOND + 2 * PAGE - 1, 9));
    assert!(maps.write_bytes(SECOND, &[]));
    assert!(first.read().writes.is_empty());
    maps.get_mem_mut("second").write_word(SECOND, 17);
    let batch = first.read();
    assert_eq!(batch.missed, 0);
    assert_eq!(batch.writes.len(), 1);
    let write = batch.writes[0];
    assert_eq!((write.backing, write.len), (location, 2));
    assert_eq!(write.origin, WriteOrigin::Mapped(SECOND));
    assert!(write.changed);
    assert!(maps.has_code_writes());
    maps.drain_code_writes(&mut Vec::new());
    let mut late = maps.observe_writes();
    assert!(maps.write_word(SECOND, 17));
    let repeat = late.read().writes;
    assert_eq!(repeat.len(), 1);
    assert!(!repeat[0].changed);
    assert_eq!(repeat[0].generation, write.generation + 1);
    assert_eq!(second.read().writes, [write, repeat[0]]);
    assert_eq!(first.read().writes, repeat);
}

#[test]
fn cross_map_writes_report_only_the_bytes_committed_to_each_backing() {
    let mut maps = Maps::default();
    maps.create_map("left", FIRST, PAGE, Permission::READ_WRITE)
        .unwrap();
    let right = FIRST + PAGE;
    maps.create_map("right", right, PAGE, Permission::READ)
        .unwrap();
    let mut cursor = maps.observe_writes();
    let left_location = cursor.location(&maps, right - 1).unwrap();
    let right_location = cursor.location(&maps, right).unwrap();
    assert!(!maps.write_bytes(right - 1, &[1, 2, 3]));
    assert_eq!(maps.read_byte(right - 1), Some(0));
    assert!(cursor.read().writes.is_empty());

    maps.get_mem_mut("right")
        .set_permission(Permission::READ_WRITE);
    assert!(maps.write_bytes(right - 1, &[1, 2, 3]));
    let events = cursor.read().writes;
    assert_eq!(events.len(), 2);
    assert_eq!((events[0].backing, events[0].len), (left_location, 1));
    assert_eq!((events[1].backing, events[1].len), (right_location, 2));
    maps.get_mem_mut("right").set_permission(Permission::READ);
    maps.get_mem_mut("right").force_write_byte(right, 7);
    assert_eq!(cursor.read().writes[0].backing, right_location);
    drop(cursor);
    maps.get_mem_mut("right").force_write_byte(right, 8);
    let mut fresh = maps.observe_writes();
    assert!(fresh.read().writes.is_empty());
    assert_ne!(fresh.location(&maps, right).unwrap().id, right_location.id);
}

#[test]
fn backing_offsets_survive_trimming_and_splitting_but_not_address_reuse() {
    let mut maps = Maps::default();
    maps.set_guest_memory_limit(Some(4 * PAGE)).unwrap();
    let mut cursor = maps.observe_writes();
    maps.create_map("private", FIRST, 4 * PAGE, Permission::READ_WRITE)
        .unwrap();
    let start = cursor.location(&maps, FIRST + PAGE).unwrap();
    let end = cursor.location(&maps, FIRST + 3 * PAGE).unwrap();
    maps.unmap_range(FIRST, PAGE);
    maps.unmap_range(FIRST + 2 * PAGE, PAGE);
    assert_eq!(maps.backing_bytes_used(), 2 * PAGE);
    assert_eq!(cursor.location(&maps, FIRST + PAGE), Some(start));
    assert_eq!(cursor.location(&maps, FIRST + 3 * PAGE), Some(end));
    assert!(cursor.read().writes.is_empty());
    assert!(maps.fill_range(FIRST + 3 * PAGE, 42, 4));
    assert_eq!(cursor.read().writes[0].backing, end);
    maps.unmap_range(FIRST + 3 * PAGE, PAGE);
    maps.create_map(
        "replacement",
        FIRST + 3 * PAGE,
        PAGE,
        Permission::READ_WRITE,
    )
    .unwrap();
    let new = cursor.location(&maps, FIRST + 3 * PAGE).unwrap();
    assert_ne!(new.id, end.id);
    assert_eq!(new.offset, 0);
}

#[test]
fn loading_new_backing_changes_identity_only_after_a_complete_read() {
    let mut maps = Maps::default();
    maps.create_map("private", FIRST, 4, Permission::READ_WRITE)
        .unwrap();
    let mut cursor = maps.observe_writes();
    let before = cursor.location(&maps, FIRST).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/tests/fixtures/hello_linux_x64"
    );
    maps.set_guest_memory_limit(Some(4)).unwrap();
    assert!(!maps.get_mem_mut("private").load_chunk(fixture, 0, 5));
    assert_eq!(maps.guest_memory_limit_exceeded().unwrap().requested, 1);
    assert_eq!(maps.backing_bytes_used(), 4);
    assert_eq!(cursor.location(&maps, FIRST), Some(before));
    assert_eq!(maps.read_dword(FIRST), Some(0));
    assert!(cursor.read().writes.is_empty());

    maps.set_guest_memory_limit(Some(4)).unwrap();
    assert!(
        !maps
            .get_mem_mut("private")
            .load_chunk(fixture, u32::MAX as u64, 4)
    );
    assert_eq!(maps.read_dword(FIRST), Some(0));
    assert_eq!(cursor.location(&maps, FIRST), Some(before));
    assert!(maps.get_mem_mut("private").load_chunk(fixture, 0, 4));
    assert_eq!(maps.read_bytes(FIRST, 4).as_ref(), b"\x7fELF");
    assert_ne!(cursor.location(&maps, FIRST).unwrap().id, before.id);
    assert!(cursor.read().writes.is_empty());
}

#[test]
fn a_slow_cursor_reports_loss_and_clones_start_new_sessions() {
    let mut emu = emu64();
    emu.maps = views();
    let mut slow = emu.maps.observe_writes();
    let mut fast = slow.clone();
    for _ in 0..MemoryWriteCursor::CAPACITY {
        assert!(emu.maps.write_byte(SECOND, 1));
    }
    assert_eq!(fast.read().missed, 0);
    assert!(emu.maps.write_byte(SECOND, 2));
    assert_eq!(fast.read().writes.len(), 1);
    let overflow = slow.read();
    assert_eq!(overflow.missed, 1);
    assert_eq!(overflow.writes.len(), MemoryWriteCursor::CAPACITY);
    assert_eq!(overflow.writes[0].generation, 2);

    for mut independent in [
        emu.maps.clone(),
        Serialization::deserialize(&Serialization::serialize(&emu)).maps,
    ] {
        assert!(slow.location(&independent, SECOND).is_none());
        let mut cursor = independent.observe_writes();
        assert!(independent.write_byte(SECOND, 3));
        assert_eq!(cursor.read().writes.len(), 1);
        assert!(slow.read().writes.is_empty());
    }
}
