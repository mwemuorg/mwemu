use super::linux_syscall::syscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::maps::writes::WriteOrigin;
use crate::syscall::linux::constants::syscalls::*;
use crate::tests::helpers::roundtrip_snapshot;
use crate::{emu_aarch64, emu32, emu64};

#[test]
fn i386_mmap_abis_and_mprotect_preserve_adjacent_pages() {
    const ARGS: u64 = 0x70000;
    const PRIVATE_ANON: u64 = 0x22;
    let mut emu = emu32();
    emu.maps
        .create_map("arguments", ARGS, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();

    // old_mmap receives a pointer to six words. mmap2 receives six registers.
    let arguments = [
        0,
        2 * PAGE_SIZE,
        Permission::READ_WRITE.bits() as u64,
        PRIVATE_ANON,
        u32::MAX as u64,
        0,
    ];
    for (i, value) in arguments.into_iter().enumerate() {
        emu.maps.write_dword(ARGS + 4 * i as u64, value as u32);
    }
    let base = syscall(&mut emu, NR32_OLD_MMAP, [ARGS]);
    assert!(base.is_multiple_of(PAGE_SIZE));
    assert!(emu.maps.write_byte(base + PAGE_SIZE, 0xab));

    assert_eq!(
        syscall(
            &mut emu,
            NR32_MPROTECT,
            [base, PAGE_SIZE, Permission::READ_EXECUTE.bits() as u64]
        ),
        0
    );
    assert!(emu.maps.can_access_range(base, 1, Permission::EXECUTE));
    assert!(!emu.maps.can_access_range(base, 1, Permission::WRITE));
    assert!(
        emu.maps
            .can_access_range(base + PAGE_SIZE, 1, Permission::WRITE)
    );

    let mapped = syscall(
        &mut emu,
        NR32_MMAP2,
        [
            base,
            1,
            Permission::READ.bits() as u64,
            PRIVATE_ANON | 0x10,
            u32::MAX as u64,
            0,
        ],
    );
    assert_eq!(mapped, base);
    assert_eq!(emu.maps.read_byte(base), Some(0));
    assert_eq!(emu.maps.read_byte(base + PAGE_SIZE), Some(0xab));

    assert_eq!(syscall(&mut emu, NR32_MUNMAP, [base, 1]), 0);
    assert!(!emu.maps.is_mapped(base));
    assert_eq!(emu.maps.read_byte(base + PAGE_SIZE), Some(0xab));
}

#[test]
fn i386_mmap2_reads_a_guest_descriptor_at_a_page_offset() {
    let mut emu = emu32();
    let mut file = vec![0x55; PAGE_SIZE as usize];
    file.extend_from_slice(b"page two");
    emu.set_linux_files(Vec::new(), file);
    let mapped = syscall(
        &mut emu,
        NR32_MMAP2,
        [0, PAGE_SIZE, Permission::READ.bits() as u64, 2, 0, 1],
    );
    let addr = mapped;
    assert_eq!(emu.maps.read_string(addr), "page two");
    assert!(!emu.maps.can_access_range(addr, 1, Permission::WRITE));
}

#[test]
fn linux_shared_file_views_follow_descriptor_io_and_private_copies() {
    const BUF: u64 = 0x60000;
    const MAP_SHARED: u64 = 1;
    const MAP_PRIVATE: u64 = 2;
    const MAP_FIXED: u64 = 0x10;
    const MS_SYNC: u64 = 4;
    let mut emu = emu64();
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps
        .create_map("syscall_buf", BUF, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_bytes(BUF, b"test\0");
    let fd = syscall(&mut emu, NR64_MEMFD_CREATE, [BUF, 0]);
    assert_eq!(syscall(&mut emu, NR64_FTRUNCATE, [fd, PAGE_SIZE + 1]), 0);
    let read = Permission::READ.bits() as u64;
    let rw = Permission::READ_WRITE.bits() as u64;
    let writer = syscall(
        &mut emu,
        NR64_MMAP,
        [0, PAGE_SIZE, rw, MAP_SHARED, fd, PAGE_SIZE],
    );
    let alias = syscall(
        &mut emu,
        NR64_MMAP,
        [0, PAGE_SIZE, read, MAP_SHARED, fd, PAGE_SIZE],
    );
    let private = syscall(
        &mut emu,
        NR64_MMAP,
        [0, PAGE_SIZE, read, MAP_PRIVATE, fd, PAGE_SIZE],
    );
    assert!(emu.maps.write_byte(writer, b'x'));
    assert_eq!(emu.maps.read_byte(alias), Some(b'x'));
    assert_eq!(emu.maps.read_byte(private), Some(0));
    // The CPU drains pending instruction-cache invalidations on its next step.
    emu.maps.drain_code_writes(&mut Vec::new());
    let mut restored = roundtrip_snapshot(&emu);
    assert_eq!(
        syscall(&mut restored, NR64_PREAD64, [fd, BUF, 1, PAGE_SIZE]),
        1
    );
    assert_eq!(restored.maps.read_byte(BUF), Some(b'x'));
    assert_eq!(
        syscall(&mut emu, NR64_MSYNC, [writer, PAGE_SIZE, MS_SYNC]),
        0
    );
    assert_eq!(syscall(&mut emu, NR64_PREAD64, [fd, BUF, 4, PAGE_SIZE]), 1);
    assert_eq!(emu.maps.read_byte(BUF), Some(b'x'));
    assert_eq!(syscall(&mut emu, NR64_LSEEK, [fd, PAGE_SIZE, 0]), PAGE_SIZE);
    emu.maps.write_byte(BUF, b'y');
    let mut cursor = emu.maps.observe_writes();
    assert_eq!(syscall(&mut emu, NR64_WRITE, [fd, BUF, 1]), 1);
    assert_eq!(emu.maps.read_byte(alias), Some(b'y'));
    let published = cursor.read().writes;
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].origin, WriteOrigin::FileSync);
    assert_eq!(
        Some(published[0].backing),
        cursor.location(&emu.maps, alias)
    );
    assert_eq!(published[0].len, 1);
    assert!(emu.maps.has_code_writes());
    let rx = Permission::READ_EXECUTE.bits() as u64;
    assert_eq!(
        syscall(
            &mut emu,
            NR64_MMAP,
            [alias, PAGE_SIZE, rx, MAP_FIXED | MAP_SHARED, fd, PAGE_SIZE]
        ),
        alias
    );
    assert!(
        emu.maps
            .get_mem_by_addr(alias)
            .is_some_and(|view| view.read_code(alias, 1).as_ref() == b"y")
    );
    emu.maps.write_string(BUF, "/proc/self/maps");
    let map_fd = syscall(&mut emu, NR64_OPEN, [BUF, 0, 0]);
    let len = syscall(&mut emu, NR64_READ, [map_fd, BUF, PAGE_SIZE]);
    assert!(len < PAGE_SIZE);
    let listing = String::from_utf8(emu.maps.read_buffer(BUF, len as usize)).unwrap();
    for (address, permissions) in [(writer, "rw-s"), (alias, "r-xs")] {
        let prefix = format!(
            "{address:08x}-{:08x} {permissions} {PAGE_SIZE:08x}",
            address + PAGE_SIZE
        );
        assert!(
            listing
                .lines()
                .any(|line| line.starts_with(&prefix) && line.ends_with("memfd:test")),
            "{listing}"
        );
    }
    assert_eq!(syscall(&mut emu, NR64_CLOSE, [map_fd]), 0);
    assert_eq!(syscall(&mut emu, NR64_CLOSE, [fd]), 0);
    assert!(emu.maps.write_byte(writer, b'z'));
    assert_eq!(emu.maps.read_byte(alias), Some(b'z'));
    assert_eq!(syscall(&mut emu, NR64_MUNMAP, [writer, PAGE_SIZE]), 0);
    assert_eq!(emu.maps.read_byte(alias), Some(b'z'));
}

#[test]
fn linux_memfd_survives_instruction_cache_flush_and_last_view_unmap() {
    const MAP_SHARED: u64 = 1;
    const MAP_PRIVATE: u64 = 2;
    const MEMORY: u64 = 0x60000;
    let mut emu = emu64();
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps
        .create_map("scratch", MEMORY, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(MEMORY, "dynamic code");
    let fd = syscall(&mut emu, NR64_MEMFD_CREATE, [MEMORY, 0]);
    assert_eq!(syscall(&mut emu, NR64_FTRUNCATE, [fd, 1]), 0);
    let writer = syscall(
        &mut emu,
        NR64_MMAP,
        [
            0,
            PAGE_SIZE,
            Permission::READ_WRITE.bits() as u64,
            MAP_SHARED,
            fd,
            0,
        ],
    );
    assert!(emu.maps.write_bytes(writer, &[0xc3, 0xcc])); // ret, then a byte in the last page past EOF
    emu.maps.drain_code_writes(&mut Vec::new());
    const MS_SYNC: u64 = 4;
    assert_eq!(
        syscall(&mut emu, NR64_MSYNC, [writer, PAGE_SIZE, MS_SYNC]),
        0
    );
    assert_eq!(syscall(&mut emu, NR64_PREAD64, [fd, MEMORY, 2, 0]), 1);
    assert_eq!(syscall(&mut emu, NR64_MUNMAP, [writer, PAGE_SIZE]), 0);
    let code = syscall(
        &mut emu,
        NR64_MMAP,
        [
            writer,
            PAGE_SIZE,
            Permission::READ_EXECUTE.bits() as u64,
            MAP_PRIVATE,
            fd,
            0,
        ],
    );
    assert_eq!(code, writer);
    assert!(
        emu.maps
            .get_mem_by_addr(code)
            .is_some_and(|map| map.read_code(code, 2).as_ref() == [0xc3, 0xcc])
    );
}

#[test]
fn program_break_backs_the_requested_pages_and_preserves_the_old_break_on_failure() {
    const RDX_SENTINEL: u64 = 0xdead_beef;

    fn brk(emu: &mut Emu, address: u64) -> u64 {
        let number = match emu.cfg.arch {
            Arch::X86 => NR32_BRK,
            Arch::X86_64 => NR64_BRK,
            Arch::Aarch64 => NRA64_BRK,
        };
        if emu.cfg.arch == Arch::X86_64 {
            let result = syscall(emu, number, [address, 0, RDX_SENTINEL]);
            assert_eq!(emu.regs().rdx, RDX_SENTINEL);
            result
        } else {
            syscall(emu, number, [address])
        }
    }
    let mut interpreter = emu64();
    interpreter.cfg.linux_real_libc = false;
    interpreter.ld_bootstrap = true;
    let mut native = emu64();
    native.cfg.linux_real_libc = true;
    for mut emu in [emu32(), emu64(), interpreter, native, emu_aarch64()] {
        let arena = 0x7100_0000;
        emu.heap_addr = arena;
        emu.maps
            .create_map("allocator arena", arena, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let base = brk(&mut emu, 0);
        assert_ne!(base, arena);
        assert_eq!(emu.heap_addr, arena);
        assert_ne!(base, 0);
        assert!(base.is_multiple_of(PAGE_SIZE));
        let top = base + PAGE_SIZE + 1;
        assert_eq!(brk(&mut emu, top), top);
        assert!(emu.maps.write_byte(top - 1, 1));
        let occupied = base + 2 * PAGE_SIZE;
        assert!(
            emu.maps
                .create_map("occupied", occupied, PAGE_SIZE, Permission::READ_WRITE)
                .is_ok()
        );
        assert_eq!(brk(&mut emu, occupied + 1), top);
        assert_eq!(brk(&mut emu, 0), top);
        assert_eq!(emu.maps.read_byte(top - 1), Some(1));
        assert_eq!(brk(&mut emu, base + 1), base + 1);
        assert!(emu.maps.is_mapped(base));
        assert!(!emu.maps.is_mapped(base + PAGE_SIZE));
        assert!(emu.maps.is_mapped(occupied));
        assert_eq!(brk(&mut emu, base - 1), base + 1);
    }
}
