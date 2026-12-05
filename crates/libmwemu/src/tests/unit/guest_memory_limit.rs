use crate::api::windows::common::sections;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::GuestMemoryLimitExceeded;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::serialization::Serialization;
use crate::syscall::linux::constants::syscalls::{NR64_MMAP, NRA64_MMAP};
use crate::syscall::linux::mappings;
use crate::windows::constants::errors::STATUS_NO_MEMORY;
use crate::windows::constants::memory::PAGE_READWRITE;

const BASE: u64 = 0x400000;
const ALIAS: u64 = 0x500000;
const RW: Permission = Permission::READ_WRITE;
const MAP_SHARED: u64 = 1;
const MAP_PRIVATE: u64 = 2;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

#[test]
fn private_growth_and_release_charge_only_live_bytes() {
    let mut maps = Maps::default();
    maps.set_guest_memory_limit(Some(3 * PAGE_SIZE)).unwrap();
    maps.create_map("one", BASE, PAGE_SIZE, RW).unwrap();
    let two = maps.create_map("two", ALIAS, 2 * PAGE_SIZE, RW).unwrap();
    two.write_byte(ALIAS, 42);
    assert!(two.try_set_size(2 * PAGE_SIZE + 1).is_err());
    assert_eq!(two.get_bottom(), ALIAS + 2 * PAGE_SIZE);
    assert_eq!(two.read_byte(ALIAS), 42);
    let stop = GuestMemoryLimitExceeded {
        limit: 3 * PAGE_SIZE,
        used: 3 * PAGE_SIZE,
        requested: 1,
    };
    assert_eq!(maps.guest_memory_limit_exceeded(), Some(stop));
    maps.free("one");
    assert_eq!(maps.backing_bytes_used(), 2 * PAGE_SIZE);
    assert!(maps.create_map("retry", BASE, PAGE_SIZE, RW).is_err());
    assert_eq!(maps.guest_memory_limit_exceeded(), Some(stop));
    maps.set_guest_memory_limit(Some(3 * PAGE_SIZE)).unwrap();
    maps.create_map("retry", BASE, PAGE_SIZE, RW).unwrap();
    maps.clear();
    assert_eq!(maps.backing_bytes_used(), 0);
}

#[test]
fn views_split_at_the_limit_and_fork_charges_the_shared_store_once_per_process() {
    let mut emu = Emu::new(Arch::X86_64);
    let size = 3 * PAGE_SIZE;
    emu.maps.set_guest_memory_limit(Some(size)).unwrap();
    let store = emu
        .maps
        .create_shared_storage(vec![0; size as usize])
        .unwrap();
    for (name, base) in [("first", BASE), ("alias", ALIAS)] {
        emu.maps
            .create_shared_view(name, base, size, store, 0, RW)
            .unwrap();
    }
    emu.maps.unmap_range(BASE + PAGE_SIZE, PAGE_SIZE);
    emu.maps.write_byte(BASE + 2 * PAGE_SIZE, 42);
    assert_eq!(emu.maps.read_byte(ALIAS + 2 * PAGE_SIZE), Some(42));
    assert_eq!(emu.maps.backing_bytes_used(), size);
    let parent = emu.processes.pid;
    assert_eq!(emu.fork_begin().unwrap_err().requested, size);
    assert_eq!(emu.processes.pid, parent);
    assert!(!emu.processes.in_child());
    emu.maps.set_guest_memory_limit(Some(2 * size)).unwrap();
    let child = emu.fork_begin().unwrap();
    assert_eq!(emu.maps.backing_bytes_used(), 2 * size);
    emu.maps.write_byte(ALIAS, 7);
    assert_eq!(emu.maps.read_byte(BASE), Some(7));
    assert_eq!(emu.process_exit(0), Some(child));
    assert_eq!(emu.maps.backing_bytes_used(), size);
    assert_eq!(emu.maps.read_byte(BASE), Some(0));
}

#[test]
fn snapshot_restores_backing_sizes_under_the_readers_policy() {
    let mut emu = Emu::new(Arch::X86);
    emu.maps
        .set_guest_memory_limit(Some(2 * PAGE_SIZE))
        .unwrap();
    emu.maps.create_map("private", BASE, PAGE_SIZE, RW).unwrap();
    let id = emu
        .maps
        .create_shared_storage(vec![0; PAGE_SIZE as usize])
        .unwrap();
    emu.maps
        .create_shared_view("view", ALIAS, PAGE_SIZE, id, 0, RW)
        .unwrap();
    let mut restored = Serialization::deserialize(&Serialization::serialize(&emu));
    assert_eq!(restored.maps.backing_bytes_used(), 2 * PAGE_SIZE);
    assert_eq!(restored.maps.guest_memory_limit(), None);
    assert!(
        restored
            .maps
            .set_guest_memory_limit(Some(PAGE_SIZE))
            .is_err()
    );
    restored.maps.free("private");
    restored
        .maps
        .set_guest_memory_limit(Some(PAGE_SIZE))
        .unwrap();
    assert!(restored.maps.create_map("extra", BASE, 1, RW).is_err());
    assert_eq!(emu.maps.guest_memory_limit_exceeded(), None);
}

#[test]
fn guest_mmap_stops_cached_and_single_step_execution() {
    for (arch, step) in [Arch::X86_64, Arch::Aarch64]
        .into_iter()
        .flat_map(|arch| [false, true].map(|step| (arch, step)))
    {
        let mut emu = Emu::new(arch);
        emu.set_os(OperatingSystem::Linux);
        emu.cfg.console_enabled = false;
        emu.maps
            .create_map("code", BASE, PAGE_SIZE, Permission::READ_WRITE_EXECUTE)
            .unwrap();

        emu.set_pc(BASE);
        emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
        let flags = MAP_PRIVATE | MAP_ANONYMOUS;
        let prot = RW.bits() as u64;
        let next = if arch == Arch::Aarch64 {
            let regs = emu.regs_aarch64_mut();
            regs.x[..6].copy_from_slice(&[0, PAGE_SIZE, prot, flags, u64::MAX, 0]);
            regs.x[8] = NRA64_MMAP;
            // svc #0; nop
            emu.maps
                .write_bytes(BASE, &[1, 0, 0, 0xd4, 0x1f, 0x20, 3, 0xd5]);
            BASE + 4
        } else {
            let regs = emu.regs_mut();
            regs.rax = NR64_MMAP;
            regs.rsi = PAGE_SIZE;
            regs.rdx = prot;
            regs.r10 = flags;
            regs.r8 = u64::MAX;
            // syscall; nop
            emu.maps.write_bytes(BASE, &[0x0f, 0x05, 0x90]);
            BASE + 2
        };
        let stop = GuestMemoryLimitExceeded {
            limit: PAGE_SIZE,
            used: PAGE_SIZE,
            requested: PAGE_SIZE,
        };
        if step {
            assert!(!emu.step());
        } else {
            assert_eq!(
                emu.run(Some(next)).unwrap_err().guest_memory_limit_exceeded,
                Some(stop)
            );
        }
        assert_eq!(emu.maps.guest_memory_limit_exceeded(), Some(stop));
        let position = emu.pos;
        assert_eq!(
            emu.run(None).unwrap_err().guest_memory_limit_exceeded,
            Some(stop)
        );
        assert!(!emu.step());
        assert_eq!(emu.pos, position);
    }
}

#[test]
fn fixed_mmap_preserves_live_bytes_on_refusal_and_reuses_replaced_private_bytes() {
    let mut emu = Emu::new(Arch::X86_64);
    let flags = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
    let request = |size| [BASE, size, RW.bits() as u64, flags, u64::MAX, 0];
    emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
    emu.maps
        .create_map("original", BASE, PAGE_SIZE, RW)
        .unwrap()
        .write_byte(BASE, 42);
    assert!(mappings::map(&mut emu, Arch::X86_64, request(2 * PAGE_SIZE)).is_err());
    assert_eq!(emu.maps.read_byte(BASE), Some(42));
    emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
    assert_eq!(
        mappings::map(&mut emu, Arch::X86_64, request(PAGE_SIZE)),
        Ok(BASE)
    );
    assert_eq!(emu.maps.read_byte(BASE), Some(0));
    assert_eq!(emu.maps.backing_bytes_used(), PAGE_SIZE);
}

#[test]
fn shared_file_growth_preserves_existing_views_on_refusal() {
    let mut emu = Emu::new(Arch::X86_64);
    emu.set_linux_files(Vec::new(), b"hello".to_vec());
    emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
    let map = |emu: &mut Emu, base, size| {
        let stdin = 0;
        let args = [
            base,
            size,
            Permission::READ.bits() as u64,
            MAP_SHARED,
            stdin,
            0,
        ];
        mappings::map(emu, Arch::X86_64, args)
    };
    assert_eq!(map(&mut emu, BASE, PAGE_SIZE), Ok(BASE));
    assert!(map(&mut emu, ALIAS, 2 * PAGE_SIZE).is_err());
    assert_eq!(emu.maps.read_byte(BASE), Some(b'h'));
    assert!(emu.maps.read_byte(ALIAS).is_none());
    assert_eq!(emu.maps.backing_bytes_used(), PAGE_SIZE);
    emu.maps
        .set_guest_memory_limit(Some(2 * PAGE_SIZE))
        .unwrap();
    assert_eq!(map(&mut emu, ALIAS, 2 * PAGE_SIZE), Ok(ALIAS));
    assert_eq!(emu.maps.read_byte(ALIAS), Some(b'h'));
    assert_eq!(emu.maps.backing_bytes_used(), 2 * PAGE_SIZE);
    mappings::unmap(&mut emu, ALIAS, 2 * PAGE_SIZE).unwrap();
    mappings::unmap(&mut emu, BASE, PAGE_SIZE).unwrap();
    assert_eq!(emu.maps.backing_bytes_used(), 0);
}

#[test]
fn section_creation_refuses_backing_before_publishing_a_handle() {
    let mut emu = Emu::new(Arch::X86_64);
    emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
    let name = "budget-section";
    assert_eq!(
        sections::create(&mut emu, None, PAGE_SIZE + 1, PAGE_READWRITE, name.into()),
        Err(STATUS_NO_MEMORY)
    );
    assert!(emu.handle_management.named_section(name).is_none());
    assert_eq!(emu.maps.backing_bytes_used(), 0);
    emu.maps.set_guest_memory_limit(Some(PAGE_SIZE)).unwrap();
    assert!(sections::create(&mut emu, None, PAGE_SIZE, PAGE_READWRITE, name.into()).is_ok());
    assert_eq!(emu.maps.backing_bytes_used(), PAGE_SIZE);
}

#[test]
fn loaders_surface_the_first_refusal_on_each_guest_format() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures");
    for (arch, file) in [
        (Arch::X86, "hello_win_x86.exe"),
        (Arch::X86_64, "hello_win_x64.exe"),
        (Arch::X86_64, "hello_linux_x64"),
        (Arch::Aarch64, "hello_mac_arm64"),
    ] {
        let mut emu = Emu::new(arch);
        emu.maps.set_guest_memory_limit(Some(0)).unwrap();
        let error = emu
            .load_code(fixtures.join(file).to_str().unwrap())
            .unwrap_err();
        let stop = error
            .guest_memory_limit_exceeded
            .unwrap_or_else(|| panic!("{file}: {error}"));
        assert_eq!(stop.used, 0, "{file}");
        assert!(stop.requested > 0, "{file}");
        assert_eq!(emu.maps.backing_bytes_used(), 0, "{file}");
    }
}
