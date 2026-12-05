//! Linux x64 syscall semantics the Go runtime depends on, exercised with
//! hand-assembled snippets (nasm source in the comments, bytes inline) so
//! nothing needs a sample bundle: mmap/munmap page semantics and reservations,
//! clone + futex + per-thread exit, vfork + execve + wait4, and the netpoll
//! fds (epoll, eventfd, pipe) plus clock_gettime.

use std::cell::RefCell;
use std::rc::Rc;

use crate::arch::OperatingSystem;
use crate::maps::mem64::Permission;
use crate::serialization::Serialization;
use crate::serialization::native::NativeSnapshotV5;
use crate::syscall::linux::constants::errors::{EBADF, EFAULT, EINVAL, ENOMEM, ENOSYS, EPERM};
use crate::syscall::linux::constants::io::F_GETFD;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::system::{
    MINSIGSTKSZ, SS_AUTODISARM, SS_DISABLE, SS_ONSTACK,
};
use crate::syscall::linux::syscall64;
use crate::tests::helpers;
use crate::*;

/// Run raw x64 code as a Linux process until exit_group; returns the emu.
fn run_linux(code: &[u8]) -> emu::Emu {
    helpers::setup();
    let mut emu = emu64();
    emu.os = OperatingSystem::Linux;
    emu.max_pos = Some(100_000);
    emu.load_code_bytes(code);
    let _ = emu.run(None);
    assert!(
        emu.pos < 100_000,
        "snippet did not reach exit_group (pos {})",
        emu.pos
    );
    emu
}

fn code_base(emu: &emu::Emu) -> u64 {
    emu.cfg.code_base_addr
}

const MMAP_PAGES: &[u8] = // bits 64
    // ; A = mmap(0, 0x10c10, RW, PRIVATE|ANON, -1, 0): len is rounded to 0x11000
    // mov eax, 9
    // xor edi, edi
    // mov esi, 0x10c10
    // mov edx, 3
    // mov r10d, 0x22
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // mov rbx, rax
    // ; B = mmap(A + 0x10c10 unaligned hint, 0x100000, ...): hint ignored, result page aligned
    // mov eax, 9
    // lea rdi, [rbx + 0x10c10]
    // mov esi, 0x100000
    // mov edx, 3
    // mov r10d, 0x22
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // mov r12, rax
    // ; C = mmap(0, 512 MiB, PROT_NONE, ...): a reservation; D = mmap(0, 0x1000, RW) must not land inside it
    // mov eax, 9
    // xor edi, edi
    // mov esi, 0x20000000
    // xor edx, edx
    // mov r10d, 0x22
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // mov r13, rax
    // mov eax, 9
    // xor edi, edi
    // mov esi, 0x1000
    // mov edx, 3
    // mov r10d, 0x22
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // mov r14, rax
    // ; munmap(A + 0x1000, 0x1000) then MAP_FIXED back into the hole: E == A + 0x1000
    // mov eax, 11
    // lea rdi, [rbx + 0x1000]
    // mov esi, 0x1000
    // syscall
    // mov eax, 9
    // lea rdi, [rbx + 0x1000]
    // mov esi, 0x1000
    // mov edx, 3
    // mov r10d, 0x32
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // mov r15, rax
    // mov dword [r15], 0xcafe
    // mov eax, 231
    // xor edi, edi
    // syscall
    &[
        0xb8, 0x09, 0x00, 0x00, 0x00, 0x31, 0xff, 0xbe, 0x10, 0x0c, 0x01, 0x00, 0xba, 0x03, 0x00,
        0x00, 0x00, 0x41, 0xba, 0x22, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff,
        0x45, 0x31, 0xc9, 0x0f, 0x05, 0x48, 0x89, 0xc3, 0xb8, 0x09, 0x00, 0x00, 0x00, 0x48, 0x8d,
        0xbb, 0x10, 0x0c, 0x01, 0x00, 0xbe, 0x00, 0x00, 0x10, 0x00, 0xba, 0x03, 0x00, 0x00, 0x00,
        0x41, 0xba, 0x22, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, 0x45, 0x31,
        0xc9, 0x0f, 0x05, 0x49, 0x89, 0xc4, 0xb8, 0x09, 0x00, 0x00, 0x00, 0x31, 0xff, 0xbe, 0x00,
        0x00, 0x00, 0x20, 0x31, 0xd2, 0x41, 0xba, 0x22, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff,
        0xff, 0xff, 0xff, 0x45, 0x31, 0xc9, 0x0f, 0x05, 0x49, 0x89, 0xc5, 0xb8, 0x09, 0x00, 0x00,
        0x00, 0x31, 0xff, 0xbe, 0x00, 0x10, 0x00, 0x00, 0xba, 0x03, 0x00, 0x00, 0x00, 0x41, 0xba,
        0x22, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, 0x45, 0x31, 0xc9, 0x0f,
        0x05, 0x49, 0x89, 0xc6, 0xb8, 0x0b, 0x00, 0x00, 0x00, 0x48, 0x8d, 0xbb, 0x00, 0x10, 0x00,
        0x00, 0xbe, 0x00, 0x10, 0x00, 0x00, 0x0f, 0x05, 0xb8, 0x09, 0x00, 0x00, 0x00, 0x48, 0x8d,
        0xbb, 0x00, 0x10, 0x00, 0x00, 0xbe, 0x00, 0x10, 0x00, 0x00, 0xba, 0x03, 0x00, 0x00, 0x00,
        0x41, 0xba, 0x32, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, 0x45, 0x31,
        0xc9, 0x0f, 0x05, 0x49, 0x89, 0xc7, 0x41, 0xc7, 0x07, 0xfe, 0xca, 0x00, 0x00, 0xb8, 0xe7,
        0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05,
    ];

#[test]
fn mmap_page_semantics_reservations_and_fixed_remap() {
    let emu = run_linux(MMAP_PAGES);
    let (a, b, c, d, e) = (
        emu.regs().rbx,
        emu.regs().r12,
        emu.regs().r13,
        emu.regs().r14,
        emu.regs().r15,
    );
    assert_eq!(a & 0xfff, 0, "mmap result is page aligned");
    assert!(
        emu.maps.is_mapped(a + 0x10fff),
        "length rounded up to 0x11000"
    );
    assert_ne!(b, a + 0x10c10, "unaligned hint ignored");
    assert_eq!(b & 0xfff, 0, "result page aligned despite the hint");
    assert!(emu.maps.is_mapped(b) && emu.maps.is_mapped(b + 0xfffff));
    assert_eq!(c & 0xfff, 0);
    assert!(
        d < c || d >= c + 0x2000_0000,
        "a later mapping (0x{d:x}) must not land inside the 512 MiB reservation at 0x{c:x}"
    );
    assert_eq!(
        e,
        a + 0x1000,
        "MAP_FIXED into the munmap'ed hole lands exactly there"
    );
    assert_eq!(emu.maps.read_dword(e), Some(0xcafe));
    assert!(
        emu.maps.is_mapped(a) && emu.maps.is_mapped(a + 0x2000),
        "neighbours kept"
    );
}

#[test]
fn i386_mmap_abis_and_mprotect_preserve_adjacent_pages() {
    use crate::maps::virtual_memory::PAGE_SIZE;
    use crate::syscall::linux::syscall32;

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
    emu.regs_mut().rax = NR32_OLD_MMAP;
    emu.regs_mut().rbx = ARGS;
    syscall32::gateway(&mut emu);
    let base = emu.regs().get_eax();
    assert!(base.is_multiple_of(PAGE_SIZE));
    assert!(emu.maps.write_byte(base + PAGE_SIZE, 0xab));

    let regs = emu.regs_mut();
    regs.rax = NR32_MPROTECT;
    [regs.rbx, regs.rcx, regs.rdx] = [base, PAGE_SIZE, Permission::READ_EXECUTE.bits() as u64];
    syscall32::gateway(&mut emu);
    assert_eq!(emu.regs().get_eax(), 0);
    assert!(emu.maps.can_access_range(base, 1, Permission::EXECUTE));
    assert!(!emu.maps.can_access_range(base, 1, Permission::WRITE));
    assert!(
        emu.maps
            .can_access_range(base + PAGE_SIZE, 1, Permission::WRITE)
    );

    let regs = emu.regs_mut();
    regs.rax = NR32_MMAP2;
    [regs.rbx, regs.rcx, regs.rdx, regs.rsi, regs.rdi, regs.rbp] = [
        base,
        1,
        Permission::READ.bits() as u64,
        PRIVATE_ANON | 0x10,
        u32::MAX as u64,
        0,
    ];
    syscall32::gateway(&mut emu);
    assert_eq!(emu.regs().get_eax(), base);
    assert_eq!(emu.maps.read_byte(base), Some(0));
    assert_eq!(emu.maps.read_byte(base + PAGE_SIZE), Some(0xab));

    let regs = emu.regs_mut();
    regs.rax = NR32_MUNMAP;
    [regs.rbx, regs.rcx] = [base, 1];
    syscall32::gateway(&mut emu);
    assert_eq!(emu.regs().get_eax(), 0);
    assert!(!emu.maps.is_mapped(base));
    assert_eq!(emu.maps.read_byte(base + PAGE_SIZE), Some(0xab));
}

#[test]
fn i386_mmap2_reads_a_guest_descriptor_at_a_page_offset() {
    use crate::maps::virtual_memory::PAGE_SIZE;
    use crate::syscall::linux::syscall32;

    let mut emu = emu32();
    let mut file = vec![0x55; PAGE_SIZE as usize];
    file.extend_from_slice(b"page two");
    emu.set_linux_files(Vec::new(), file);
    let regs = emu.regs_mut();
    regs.rax = NR32_MMAP2;
    [regs.rbx, regs.rcx, regs.rdx, regs.rsi, regs.rdi, regs.rbp] =
        [0, PAGE_SIZE, Permission::READ.bits() as u64, 2, 0, 1];
    syscall32::gateway(&mut emu);
    let addr = emu.regs().get_eax();
    assert_eq!(emu.maps.read_string(addr), "page two");
    assert!(!emu.maps.can_access_range(addr, 1, Permission::WRITE));
}

#[test]
fn i386_gettimeofday_writes_two_guest_words() {
    use crate::syscall::linux::syscall32;

    const TIMEVAL: u64 = 0x70000;
    const CANARY: u32 = 0x01234567;
    let mut emu = emu32();
    emu.maps
        .create_map("timeval", TIMEVAL, 12, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_dword(TIMEVAL + 8, CANARY);
    let regs = emu.regs_mut();
    regs.rax = NR32_GETTIMEOFDAY;
    regs.rbx = TIMEVAL;
    regs.rcx = 0;
    syscall32::gateway(&mut emu);
    assert_eq!(emu.regs().get_eax(), 0);
    assert!(emu.maps.read_dword(TIMEVAL).unwrap() > 0);
    assert!(emu.maps.read_dword(TIMEVAL + 4).unwrap() < 1_000_000);
    assert_eq!(emu.maps.read_dword(TIMEVAL + 8), Some(CANARY));
}

#[test]
fn linux_shared_file_views_follow_descriptor_io_and_private_copies() {
    use crate::maps::virtual_memory::PAGE_SIZE;
    use crate::maps::writes::WriteOrigin;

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
    let fd = syscall(&mut emu, NR64_MEMFD_CREATE, &[BUF, 0]);
    assert_eq!(syscall(&mut emu, NR64_FTRUNCATE, &[fd, PAGE_SIZE + 1]), 0);
    let read = Permission::READ.bits() as u64;
    let rw = Permission::READ_WRITE.bits() as u64;
    let writer = syscall(
        &mut emu,
        NR64_MMAP,
        &[0, PAGE_SIZE, rw, MAP_SHARED, fd, PAGE_SIZE],
    );
    let alias = syscall(
        &mut emu,
        NR64_MMAP,
        &[0, PAGE_SIZE, read, MAP_SHARED, fd, PAGE_SIZE],
    );
    let private = syscall(
        &mut emu,
        NR64_MMAP,
        &[0, PAGE_SIZE, read, MAP_PRIVATE, fd, PAGE_SIZE],
    );
    assert!(emu.maps.write_byte(writer, b'x'));
    assert_eq!(emu.maps.read_byte(alias), Some(b'x'));
    assert_eq!(emu.maps.read_byte(private), Some(0));
    // The CPU drains pending instruction-cache invalidations on its next step.
    emu.maps.drain_code_writes(&mut Vec::new());
    let mut restored = Serialization::deserialize(&Serialization::serialize(&emu));
    assert_eq!(
        syscall(&mut restored, NR64_PREAD64, &[fd, BUF, 1, PAGE_SIZE]),
        1
    );
    assert_eq!(restored.maps.read_byte(BUF), Some(b'x'));
    assert_eq!(
        syscall(&mut emu, NR64_MSYNC, &[writer, PAGE_SIZE, MS_SYNC]),
        0
    );
    assert_eq!(syscall(&mut emu, NR64_PREAD64, &[fd, BUF, 4, PAGE_SIZE]), 1);
    assert_eq!(emu.maps.read_byte(BUF), Some(b'x'));
    assert_eq!(
        syscall(&mut emu, NR64_LSEEK, &[fd, PAGE_SIZE, 0]),
        PAGE_SIZE
    );
    emu.maps.write_byte(BUF, b'y');
    let mut cursor = emu.maps.observe_writes();
    assert_eq!(syscall(&mut emu, NR64_WRITE, &[fd, BUF, 1]), 1);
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
            &[alias, PAGE_SIZE, rx, MAP_FIXED | MAP_SHARED, fd, PAGE_SIZE]
        ),
        alias
    );
    assert!(
        emu.maps
            .get_mem_by_addr(alias)
            .is_some_and(|view| view.read_code(alias, 1).as_ref() == b"y")
    );
    emu.maps.write_string(BUF, "/proc/self/maps");
    let map_fd = syscall(&mut emu, NR64_OPEN, &[BUF, 0, 0]);
    let len = syscall(&mut emu, NR64_READ, &[map_fd, BUF, PAGE_SIZE]);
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
    assert_eq!(syscall(&mut emu, NR64_CLOSE, &[map_fd]), 0);
    assert_eq!(syscall(&mut emu, NR64_CLOSE, &[fd]), 0);
    assert!(emu.maps.write_byte(writer, b'z'));
    assert_eq!(emu.maps.read_byte(alias), Some(b'z'));
    assert_eq!(syscall(&mut emu, NR64_MUNMAP, &[writer, PAGE_SIZE]), 0);
    assert_eq!(emu.maps.read_byte(alias), Some(b'z'));
}

#[test]
fn linux_memfd_survives_instruction_cache_flush_and_last_view_unmap() {
    use crate::maps::virtual_memory::PAGE_SIZE;
    const MAP_SHARED: u64 = 1;
    const MAP_PRIVATE: u64 = 2;
    const MEMORY: u64 = 0x60000;
    let mut emu = emu64();
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps
        .create_map("scratch", MEMORY, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(MEMORY, "dynamic code");
    let fd = syscall(&mut emu, NR64_MEMFD_CREATE, &[MEMORY, 0]);
    assert_eq!(syscall(&mut emu, NR64_FTRUNCATE, &[fd, 1]), 0);
    let writer = syscall(
        &mut emu,
        NR64_MMAP,
        &[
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
        syscall(&mut emu, NR64_MSYNC, &[writer, PAGE_SIZE, MS_SYNC]),
        0
    );
    assert_eq!(syscall(&mut emu, NR64_PREAD64, &[fd, MEMORY, 2, 0]), 1);
    assert_eq!(syscall(&mut emu, NR64_MUNMAP, &[writer, PAGE_SIZE]), 0);
    let code = syscall(
        &mut emu,
        NR64_MMAP,
        &[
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
    use crate::maps::mem64::Permission;
    use crate::maps::virtual_memory::PAGE_SIZE;
    use crate::syscall::linux::{syscall_aarch64, syscall32};

    fn brk(emu: &mut emu::Emu, address: u64) -> u64 {
        if emu.cfg.arch.is_aarch64() {
            let regs = emu.regs_aarch64_mut();
            regs.x[8] = NRA64_BRK;
            regs.x[0] = address;
            syscall_aarch64::gateway(emu);
            emu.regs_aarch64().x[0]
        } else if emu.cfg.is_x64() {
            let regs = emu.regs_mut();
            regs.rax = NR64_BRK;
            regs.rdi = address;
            syscall64::gateway(emu);
            emu.regs().rax
        } else {
            let regs = emu.regs_mut();
            regs.rax = NR32_BRK;
            regs.rbx = address;
            syscall32::gateway(emu);
            emu.regs().get_eax()
        }
    }
    let mut interpreter = emu64();
    interpreter.cfg.linux_real_libc = false;
    interpreter.ld_bootstrap = true;
    for mut emu in [emu32(), interpreter, emu_aarch64()] {
        let base = brk(&mut emu, 0);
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

const CLONE_FUTEX: &[u8] = // bits 64
    // ; stack for the child
    // mov eax, 9
    // xor edi, edi
    // mov esi, 0x10000
    // mov edx, 3
    // mov r10d, 0x22
    // mov r8, -1
    // xor r9d, r9d
    // syscall
    // lea rsi, [rax + 0x10000]           ; child stack top
    // ; futex_wait(flag, 1) with flag == 0 must fail with EAGAIN (-11) up front
    // lea rdi, [rel flag]
    // mov eax, 202
    // push rsi
    // xor esi, esi                       ; FUTEX_WAIT
    // mov edx, 1
    // xor r10d, r10d
    // syscall
    // pop rsi
    // mov r13, rax
    // ; clone(CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD|CLONE_CHILD_SETTID|CLONE_CHILD_CLEARTID,
    // ;       stack, 0, &ctid, 0)
    // mov eax, 56
    // mov edi, 0x1250f00
    // xor edx, edx
    // lea r10, [rel ctid]
    // xor r8d, r8d
    // syscall
    // test rax, rax
    // jz child
    // mov rbx, rax                       ; parent: child tid
    // wait_loop:
    // cmp dword [rel flag], 1
    // je done
    // mov eax, 202                       ; futex_wait(flag, 0): blocks until the child wakes us
    // lea rdi, [rel flag]
    // xor esi, esi
    // xor edx, edx
    // xor r10d, r10d
    // syscall
    // jmp wait_loop
    // done:
    // mov r12d, dword [rel value]        ; what the child wrote
    // mov r14d, dword [rel ctid]         ; tid the kernel stored via CLONE_CHILD_SETTID
    // join:                              ; pthread_join: wait until the kernel clears ctid at the child's exit
    // mov edx, dword [rel ctid]
    // test edx, edx
    // jz joined
    // mov eax, 202                       ; futex_wait(ctid, tid)
    // lea rdi, [rel ctid]
    // xor esi, esi
    // xor r10d, r10d
    // syscall
    // jmp join
    // joined:
    // mov eax, 231
    // xor edi, edi
    // syscall
    // child:
    // mov dword [rel value], 0x1234
    // mov dword [rel flag], 1
    // mov eax, 202                       ; futex_wake(flag, 1)
    // lea rdi, [rel flag]
    // mov esi, 1
    // mov edx, 1
    // syscall
    // mov eax, 60                        ; exit(0): only this thread
    // xor edi, edi
    // syscall
    // flag: dd 0
    // value: dd 0
    // ctid: dd 0
    &[
        0xb8, 0x09, 0x00, 0x00, 0x00, 0x31, 0xff, 0xbe, 0x00, 0x00, 0x01, 0x00, 0xba, 0x03, 0x00,
        0x00, 0x00, 0x41, 0xba, 0x22, 0x00, 0x00, 0x00, 0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff,
        0x45, 0x31, 0xc9, 0x0f, 0x05, 0x48, 0x8d, 0xb0, 0x00, 0x00, 0x01, 0x00, 0x48, 0x8d, 0x3d,
        0xc1, 0x00, 0x00, 0x00, 0xb8, 0xca, 0x00, 0x00, 0x00, 0x56, 0x31, 0xf6, 0xba, 0x01, 0x00,
        0x00, 0x00, 0x45, 0x31, 0xd2, 0x0f, 0x05, 0x5e, 0x49, 0x89, 0xc5, 0xb8, 0x38, 0x00, 0x00,
        0x00, 0xbf, 0x00, 0x0f, 0x25, 0x01, 0x31, 0xd2, 0x4c, 0x8d, 0x15, 0xa0, 0x00, 0x00, 0x00,
        0x45, 0x31, 0xc0, 0x0f, 0x05, 0x48, 0x85, 0xc0, 0x74, 0x59, 0x48, 0x89, 0xc3, 0x83, 0x3d,
        0x84, 0x00, 0x00, 0x00, 0x01, 0x74, 0x17, 0xb8, 0xca, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x3d,
        0x76, 0x00, 0x00, 0x00, 0x31, 0xf6, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0x0f, 0x05, 0xeb, 0xe0,
        0x44, 0x8b, 0x25, 0x68, 0x00, 0x00, 0x00, 0x44, 0x8b, 0x35, 0x65, 0x00, 0x00, 0x00, 0x8b,
        0x15, 0x5f, 0x00, 0x00, 0x00, 0x85, 0xd2, 0x74, 0x15, 0xb8, 0xca, 0x00, 0x00, 0x00, 0x48,
        0x8d, 0x3d, 0x4f, 0x00, 0x00, 0x00, 0x31, 0xf6, 0x45, 0x31, 0xd2, 0x0f, 0x05, 0xeb, 0xe1,
        0xb8, 0xe7, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0xc7, 0x05, 0x2f, 0x00, 0x00, 0x00,
        0x34, 0x12, 0x00, 0x00, 0xc7, 0x05, 0x21, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb8,
        0xca, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x3d, 0x15, 0x00, 0x00, 0x00, 0xbe, 0x01, 0x00, 0x00,
        0x00, 0xba, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xb8, 0x3c, 0x00, 0x00, 0x00, 0x31, 0xff,
        0x0f, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

#[test]
fn clone_creates_thread_futex_blocks_and_wakes_exit_ends_only_child() {
    let emu = run_linux(CLONE_FUTEX);
    let base = code_base(&emu);
    assert_eq!(
        emu.regs().r13 as i64,
        -11,
        "futex_wait on a changed word is EAGAIN"
    );
    assert_eq!(emu.threads.len(), 2, "clone added one thread");
    let child_tid = emu.threads[1].id;
    assert_eq!(emu.regs().rbx, child_tid, "parent got the child's tid");
    assert_eq!(emu.regs().r14, child_tid, "CLONE_CHILD_SETTID stored it");
    assert_eq!(
        emu.regs().r12,
        0x1234,
        "parent saw the child's write after the futex wake"
    );
    assert!(emu.threads[1].suspended, "exit() retired the child only");
    assert_eq!(
        emu.maps.read_dword(base + 0xfa),
        Some(0),
        "CLONE_CHILD_CLEARTID zeroed ctid at exit, which is what released the join"
    );
    assert!(!emu.threads[0].suspended, "the parent reached exit_group");
    assert_eq!(emu.regs().rdi, 0, "exit_group(0)");
}

const VFORK_EXEC: &[u8] = // bits 64
    // ; clone(CLONE_VM|CLONE_VFORK|SIGCHLD, 0, 0, 0, 0): vfork
    // mov eax, 56
    // mov edi, 0x4111
    // xor esi, esi
    // xor edx, edx
    // xor r10d, r10d
    // xor r8d, r8d
    // syscall
    // test rax, rax
    // jz child
    // mov rbx, rax                       ; child pid
    // ; wait4(pid, &status, 0, 0)
    // mov eax, 61
    // mov rdi, rbx
    // lea rsi, [rel status]
    // xor edx, edx
    // xor r10d, r10d
    // syscall
    // mov r12, rax
    // mov r13d, dword [rel status]
    // mov eax, 231
    // xor edi, edi
    // syscall
    // child:
    // lea rax, [rel path]                ; argv = [path, arg1, NULL], built with runtime addresses
    // mov [rel argv], rax
    // lea rax, [rel arg1]
    // mov [rel argv + 8], rax
    // lea rdi, [rel path]
    // lea rsi, [rel argv]
    // xor edx, edx
    // mov eax, 59                        ; execve("/bin/true", ["/bin/true", "-x"], NULL)
    // syscall
    // mov eax, 231                       ; exit_group(7) if execve returns an error
    // mov edi, 7
    // syscall
    // path: db "/bin/true", 0
    // arg1: db "-x", 0
    // align 8
    // argv: dq 0, 0, 0
    // status: dd 0
    &[
        0xb8, 0x38, 0x00, 0x00, 0x00, 0xbf, 0x11, 0x41, 0x00, 0x00, 0x31, 0xf6, 0x31, 0xd2, 0x45,
        0x31, 0xd2, 0x45, 0x31, 0xc0, 0x0f, 0x05, 0x48, 0x85, 0xc0, 0x74, 0x2c, 0x48, 0x89, 0xc3,
        0xb8, 0x3d, 0x00, 0x00, 0x00, 0x48, 0x89, 0xdf, 0x48, 0x8d, 0x35, 0x83, 0x00, 0x00, 0x00,
        0x31, 0xd2, 0x45, 0x31, 0xd2, 0x0f, 0x05, 0x49, 0x89, 0xc4, 0x44, 0x8b, 0x2d, 0x72, 0x00,
        0x00, 0x00, 0xb8, 0xe7, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0x48, 0x8d, 0x05, 0x38,
        0x00, 0x00, 0x00, 0x48, 0x89, 0x05, 0x43, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x05, 0x34, 0x00,
        0x00, 0x00, 0x48, 0x89, 0x05, 0x3d, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x3d, 0x1c, 0x00, 0x00,
        0x00, 0x48, 0x8d, 0x35, 0x27, 0x00, 0x00, 0x00, 0x31, 0xd2, 0xb8, 0x3b, 0x00, 0x00, 0x00,
        0x0f, 0x05, 0xb8, 0xe7, 0x00, 0x00, 0x00, 0xbf, 0x07, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x2f,
        0x62, 0x69, 0x6e, 0x2f, 0x74, 0x72, 0x75, 0x65, 0x00, 0x2d, 0x78, 0x00, 0x90, 0x90, 0x90,
        0x90, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

#[test]
fn vfork_execve_is_logged_child_retired_parent_waits() {
    helpers::setup();
    let mut emu = emu64();
    emu.os = OperatingSystem::Linux;
    emu.max_pos = Some(100_000);
    emu.load_code_bytes(VFORK_EXEC);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    emu.hooks.on_syscall(move |emu, nr| {
        if nr == 59 {
            sink.borrow_mut().push(emu.maps.read_string(emu.regs().rdi));
        }
        true
    });
    let _ = emu.run(None);
    assert!(emu.pos < 100_000, "snippet did not reach exit_group");
    assert_eq!(
        *seen.borrow(),
        vec!["/bin/true".to_string()],
        "execve reached the gateway once"
    );
    assert_eq!(emu.threads.len(), 2);
    let child = emu.threads[1].id;
    assert_eq!(
        emu.regs().rbx,
        child,
        "vfork returned the child pid to the parent"
    );
    assert_eq!(emu.regs().r12, child, "wait4 returned the child pid");
    assert_eq!(emu.regs().r13, 0, "wait4 status: exited 0");
    assert!(
        emu.threads[1].suspended,
        "the child was retired at execve, not at its exit(7)"
    );
    assert_eq!(emu.regs().rdi, 0, "parent's exit_group(0)");
}

#[test]
fn vfork_guest_exec_preserves_parent_and_reports_the_child_status() {
    use goblin::elf::Elf;
    use goblin::elf::program_header::{PT_INTERP, PT_LOAD, PT_NULL};

    const EXECUTED: u8 = 23;
    const EXEC_FAILED: u8 = 7; // VFORK_EXEC exits with this status if execve returns.
    let template = include_bytes!("../fixtures/elf64_x86_64_linux_hello.bin");
    let elf = Elf::parse(template).unwrap();
    let mut image = template.to_vec();
    let interp_index = elf
        .program_headers
        .iter()
        .position(|p| p.p_type == PT_INTERP)
        .unwrap();
    let interp_offset =
        elf.header.e_phoff as usize + interp_index * elf.header.e_phentsize as usize;
    image[interp_offset..interp_offset + 4].copy_from_slice(&PT_NULL.to_le_bytes());
    let code = elf
        .program_headers
        .iter()
        .find(|p| p.p_type == PT_LOAD && (p.p_vaddr..p.p_vaddr + p.p_filesz).contains(&elf.entry))
        .unwrap();
    let offset = (code.p_offset + elf.entry - code.p_vaddr) as usize;
    // mov edi, EXECUTED; mov eax, SYS_exit_group; syscall.
    let exit = [
        0xbf,
        EXECUTED,
        0,
        0,
        0,
        0xb8,
        NR64_EXIT_GROUP as u8,
        0,
        0,
        0,
        0x0f,
        0x05,
    ];
    image[offset..offset + exit.len()].copy_from_slice(&exit);

    for (has_executable, expected) in [(true, EXECUTED), (false, EXEC_FAILED)] {
        let mut emu = emu64();
        emu.os = OperatingSystem::Linux;
        emu.cfg.exe_name = "/parent".into();
        emu.set_linux_files(Vec::new(), Vec::new());
        if has_executable {
            emu.linux_files
                .as_mut()
                .unwrap()
                .mount_executable("/bin/true", &image)
                .unwrap();
        }
        emu.max_pos = Some(1000);
        emu.load_code_bytes(VFORK_EXEC);
        emu.run(None).unwrap();
        assert_eq!(emu.processes.exit_status, Some(0));
        assert_eq!(emu.regs().r12, emu.regs().rbx, "wait4 returned child pid");
        assert_eq!(emu.regs().r13, (expected as u64) << 8, "child wait status");
        assert_eq!(emu.threads.len(), 2);
        assert!(emu.threads[1].suspended);
    }
}

const POLL_TIME: &[u8] = // bits 64
    // mov eax, 291                       ; epoll_create1(0)
    // xor edi, edi
    // syscall
    // mov rbx, rax
    // mov eax, 290                       ; eventfd2(0, 0)
    // xor edi, edi
    // xor esi, esi
    // syscall
    // mov r12, rax
    // mov eax, 233                       ; epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev)
    // mov rdi, rbx
    // mov esi, 1
    // mov rdx, r12
    // lea r10, [rel ev]
    // syscall
    // mov r13, rax
    // mov eax, 281                       ; epoll_pwait(ep, events, 8, 0, NULL) -> 0 ready
    // mov rdi, rbx
    // lea rsi, [rel events]
    // mov edx, 8
    // xor r10d, r10d
    // xor r8d, r8d
    // syscall
    // mov r14, rax
    // mov eax, 293                       ; pipe2(fds, 0)
    // lea rdi, [rel fds]
    // xor esi, esi
    // syscall
    // mov r15, rax
    // mov eax, 1                         ; write(fds[1], ev, 4) -> 4
    // mov edi, [rel fds1]
    // lea rsi, [rel ev]
    // mov edx, 4
    // syscall
    // mov [rel wr], rax
    // xor eax, eax                       ; read(fds[0], events, 4) -> 4 (queued data)
    // mov edi, [rel fds]
    // lea rsi, [rel events]
    // mov edx, 4
    // syscall
    // mov [rel rd], rax
    // mov eax, 228                       ; clock_gettime(CLOCK_MONOTONIC, ts0)
    // mov edi, 1
    // lea rsi, [rel ts0]
    // syscall
    // mov [rel cg], rax
    // mov eax, 228                       ; clock_gettime(CLOCK_REALTIME, ts1)
    // xor edi, edi
    // lea rsi, [rel ts1]
    // syscall
    // mov eax, 3                         ; close(ep)
    // mov rdi, rbx
    // syscall
    // mov [rel clo], rax
    // mov eax, 231
    // xor edi, edi
    // syscall
    // ev: dd 1, 0, 0, 0
    // events: times 16 dq 0
    // fds: dd 0
    // fds1: dd 0
    // wr: dq 0
    // rd: dq 0
    // cg: dq 0
    // clo: dq 0
    // ts0: dq 0, 0
    // ts1: dq 0, 0
    &[
        0xb8, 0x23, 0x01, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0x48, 0x89, 0xc3, 0xb8, 0x22, 0x01,
        0x00, 0x00, 0x31, 0xff, 0x31, 0xf6, 0x0f, 0x05, 0x49, 0x89, 0xc4, 0xb8, 0xe9, 0x00, 0x00,
        0x00, 0x48, 0x89, 0xdf, 0xbe, 0x01, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe2, 0x4c, 0x8d, 0x15,
        0xb8, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x49, 0x89, 0xc5, 0xb8, 0x19, 0x01, 0x00, 0x00, 0x48,
        0x89, 0xdf, 0x48, 0x8d, 0x35, 0xb4, 0x00, 0x00, 0x00, 0xba, 0x08, 0x00, 0x00, 0x00, 0x45,
        0x31, 0xd2, 0x45, 0x31, 0xc0, 0x0f, 0x05, 0x49, 0x89, 0xc6, 0xb8, 0x25, 0x01, 0x00, 0x00,
        0x48, 0x8d, 0x3d, 0x18, 0x01, 0x00, 0x00, 0x31, 0xf6, 0x0f, 0x05, 0x49, 0x89, 0xc7, 0xb8,
        0x01, 0x00, 0x00, 0x00, 0x8b, 0x3d, 0x0a, 0x01, 0x00, 0x00, 0x48, 0x8d, 0x35, 0x6f, 0x00,
        0x00, 0x00, 0xba, 0x04, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x48, 0x89, 0x05, 0xf9, 0x00, 0x00,
        0x00, 0x31, 0xc0, 0x8b, 0x3d, 0xe9, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x35, 0x62, 0x00, 0x00,
        0x00, 0xba, 0x04, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x48, 0x89, 0x05, 0xe4, 0x00, 0x00, 0x00,
        0xb8, 0xe4, 0x00, 0x00, 0x00, 0xbf, 0x01, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x35, 0xeb, 0x00,
        0x00, 0x00, 0x0f, 0x05, 0x48, 0x89, 0x05, 0xd2, 0x00, 0x00, 0x00, 0xb8, 0xe4, 0x00, 0x00,
        0x00, 0x31, 0xff, 0x48, 0x8d, 0x35, 0xe4, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xb8, 0x03, 0x00,
        0x00, 0x00, 0x48, 0x89, 0xdf, 0x0f, 0x05, 0x48, 0x89, 0x05, 0xb9, 0x00, 0x00, 0x00, 0xb8,
        0xe7, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

#[test]
fn epoll_eventfd_pipe_pseudo_fds_and_clock_gettime() {
    let emu = run_linux(POLL_TIME);
    let base = code_base(&emu);
    let (ep, efd) = (emu.regs().rbx, emu.regs().r12);
    assert!(
        ep >= 3 && efd >= 3 && ep != efd,
        "epoll and eventfd got distinct fds"
    );
    assert_eq!(emu.regs().r13, 0, "epoll_ctl ADD");
    assert_eq!(emu.regs().r14, 0, "epoll_pwait reports no events");
    assert_eq!(emu.regs().r15, 0, "pipe2");
    let (r, w) = (
        emu.maps.read_dword(base + 0x179).unwrap(),
        emu.maps.read_dword(base + 0x17d).unwrap(),
    );
    assert!(r >= 3 && w >= 3 && r != w, "pipe ends are distinct fds");
    assert_eq!(
        emu.maps.read_qword(base + 0x181),
        Some(4),
        "write queues the pipe data"
    );
    assert_eq!(
        emu.maps.read_qword(base + 0x189),
        Some(4),
        "read receives the queued pipe data"
    );
    assert_eq!(
        emu.maps.read_qword(base + 0x191),
        Some(0),
        "clock_gettime ok"
    );
    assert_eq!(
        emu.maps.read_qword(base + 0x199),
        Some(0),
        "close(epoll fd) ok"
    );
    let mono_ns = emu.maps.read_qword(base + 0x1a1 + 8).unwrap();
    let real_s = emu.maps.read_qword(base + 0x1b1).unwrap();
    assert!(mono_ns < 1_000_000_000, "tv_nsec in range");
    assert!(
        real_s > 1_600_000_000,
        "CLOCK_REALTIME is the host wall clock"
    );
}

#[test]
fn socket_operation_on_eventfd_returns_enotsock() {
    const LINUX_ENOTSOCK: i64 = 88;
    helpers::setup();
    let mut emu = emu64();
    emu.os = arch::OperatingSystem::Linux;
    emu.regs_mut().rax = NR64_EVENTFD2;
    emu.regs_mut().rdi = 0;
    emu.regs_mut().rsi = 0;
    syscall64::gateway(&mut emu);
    let fd = emu.regs().rax;

    emu.regs_mut().rax = NR64_LISTEN;
    emu.regs_mut().rdi = fd;
    emu.regs_mut().rsi = 1;
    syscall64::gateway(&mut emu);
    let result = emu.regs().rax as i64;

    emu.regs_mut().rax = NR64_CLOSE;
    emu.regs_mut().rdi = fd;
    syscall64::gateway(&mut emu);
    assert_eq!(result, -LINUX_ENOTSOCK);
}

fn syscall(emu: &mut emu::Emu, number: u64, args: &[u64]) -> u64 {
    let mut registers = [0; 6];
    registers[..args.len()].copy_from_slice(args);
    let regs = emu.regs_mut();
    regs.rax = number;
    [regs.rdi, regs.rsi, regs.rdx, regs.r10, regs.r8, regs.r9] = registers;
    syscall64::gateway(emu);
    emu.regs().rax
}

#[test]
fn fcntl_distinguishes_owned_unsupported_and_closed_descriptors() {
    helpers::setup();
    let mut emu = emu64();
    let fd = syscall(&mut emu, NR64_EPOLL_CREATE1, &[]);
    assert_eq!(syscall(&mut emu, NR64_FCNTL, &[fd, F_GETFD as u64]), ENOSYS);
    assert_eq!(syscall(&mut emu, NR64_CLOSE, &[fd]), 0);
    assert_eq!(syscall(&mut emu, NR64_FCNTL, &[fd, F_GETFD as u64]), EBADF);
}

const SIGNAL_DATA: u64 = 0x80000;
const SIGNAL_OUTPUT: u64 = SIGNAL_DATA + 0x100;
const SIGNAL_STACK: u64 = 0x90000;
const SIGNAL_STACK_SIZE: u64 = 0x4000;

fn signal_emu() -> emu::Emu {
    helpers::setup();
    let mut emu = emu64();
    emu.maps
        .create_map(
            "signal data",
            SIGNAL_DATA,
            0x1000,
            Permission::READ | Permission::WRITE,
        )
        .unwrap();
    emu
}

fn write_signal_stack(emu: &mut emu::Emu, flags: u32, size: u64) {
    assert!(emu.maps.write_qword(SIGNAL_DATA, SIGNAL_STACK));
    assert!(emu.maps.write_dword(SIGNAL_DATA + 8, flags));
    assert!(emu.maps.write_qword(SIGNAL_DATA + 16, size));
}

fn assert_signal_stack(emu: &emu::Emu, pointer: u64, flags: u32, size: u64) {
    assert_eq!(emu.maps.read_qword(SIGNAL_OUTPUT), Some(pointer));
    assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 8), Some(flags));
    assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 12), Some(0), "padding");
    assert_eq!(emu.maps.read_qword(SIGNAL_OUTPUT + 16), Some(size));
}

#[test]
fn sigaltstack_query_registration_and_disable() {
    let mut emu = signal_emu();
    assert!(emu.maps.write_byte(SIGNAL_OUTPUT + 24, 0xa5));
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[0, SIGNAL_OUTPUT]), 0);
    assert_signal_stack(&emu, 0, SS_DISABLE, 0);
    write_signal_stack(&mut emu, SS_AUTODISARM, SIGNAL_STACK_SIZE);
    assert_eq!(
        syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA, SIGNAL_OUTPUT]),
        0
    );
    assert_signal_stack(&emu, 0, SS_DISABLE, 0);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[0, SIGNAL_OUTPUT]), 0);
    assert_signal_stack(&emu, SIGNAL_STACK, SS_AUTODISARM, SIGNAL_STACK_SIZE);
    write_signal_stack(&mut emu, SS_DISABLE, 1);
    assert_eq!(
        syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA, SIGNAL_OUTPUT]),
        0
    );
    assert_signal_stack(&emu, SIGNAL_STACK, SS_AUTODISARM, SIGNAL_STACK_SIZE);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[0, SIGNAL_OUTPUT]), 0);
    assert_signal_stack(&emu, 0, SS_DISABLE, 0);
    assert_eq!(emu.maps.read_byte(SIGNAL_OUTPUT + 24), Some(0xa5));
}

#[test]
fn sigaltstack_errors_preserve_state_except_failed_old_stack_copy() {
    let mut emu = signal_emu();
    for (flags, size, error) in [
        (SS_DISABLE | SS_ONSTACK, SIGNAL_STACK_SIZE, EINVAL),
        (0, MINSIGSTKSZ - 1, ENOMEM),
    ] {
        write_signal_stack(&mut emu, flags, size);
        assert_eq!(
            syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA, SIGNAL_OUTPUT]),
            error
        );
        assert_eq!(emu.current_thread().signal_stack.size, 0);
    }
    for pointer in [u64::MAX, SIGNAL_DATA + 0x1000 - 8] {
        assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[pointer]), EFAULT);
        assert_eq!(emu.current_thread().signal_stack.size, 0);
    }
    write_signal_stack(&mut emu, 0, SIGNAL_STACK_SIZE);
    assert_eq!(
        syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA, u64::MAX]),
        EFAULT
    );
    assert_eq!(emu.current_thread().signal_stack.size, SIGNAL_STACK_SIZE);
    emu.regs_mut().rsp = SIGNAL_STACK + 8;
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[0, SIGNAL_OUTPUT]), 0);
    assert_signal_stack(&emu, SIGNAL_STACK, SS_ONSTACK, SIGNAL_STACK_SIZE);
    write_signal_stack(&mut emu, SS_DISABLE, 0);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA]), EPERM);
    assert_eq!(emu.current_thread().signal_stack.size, SIGNAL_STACK_SIZE);
}

#[test]
fn sigaltstack_is_per_thread_and_clone_resets_shared_vm_stack() {
    const CLONE_VM: u64 = 0x100;
    const CLONE_VFORK: u64 = 0x4000;
    let mut emu = signal_emu();
    write_signal_stack(&mut emu, 0, SIGNAL_STACK_SIZE);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA]), 0);
    let parent = emu.current_thread().signal_stack;
    syscall(&mut emu, NR64_CLONE, &[CLONE_VM]);
    assert_eq!(emu.threads[1].signal_stack.size, 0);
    assert_eq!(emu.current_thread().signal_stack, parent);
    syscall(&mut emu, NR64_CLONE, &[CLONE_VM | CLONE_VFORK]);
    assert_eq!(emu.threads[2].signal_stack, parent);
    emu.current_thread_id = 1;
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[0, SIGNAL_OUTPUT]), 0);
    assert_signal_stack(&emu, 0, SS_DISABLE, 0);
    write_signal_stack(&mut emu, SS_AUTODISARM, MINSIGSTKSZ);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA]), 0);
    assert_eq!(emu.threads[0].signal_stack, parent);
}

#[test]
fn sigaltstack_survives_thread_snapshot() {
    let mut emu = signal_emu();
    write_signal_stack(&mut emu, SS_AUTODISARM, SIGNAL_STACK_SIZE);
    assert_eq!(syscall(&mut emu, NR64_SIGALTSTACK, &[SIGNAL_DATA]), 0);
    let restored = Serialization::deserialize(&Serialization::serialize(&emu));
    assert_eq!(
        restored.current_thread().signal_stack,
        emu.current_thread().signal_stack
    );
    let mut legacy = b"MWEMU\0\x05\0".to_vec();
    legacy.extend(bitcode::serialize(&NativeSnapshotV5::from(&emu)).unwrap());
    let restored = Serialization::deserialize(&legacy);
    assert_eq!(restored.current_thread().signal_stack.size, 0);
}

#[test]
fn i386_thread_area_uses_the_selected_descriptor_for_sized_tls_access() {
    use crate::arch::OperatingSystem;
    use crate::emu32;
    use crate::maps::mem64::Permission;
    use crate::syscall::linux::constants::errors::{EFAULT, EINVAL, ESRCH};
    use crate::syscall::linux::constants::syscalls::{NR32_GET_THREAD_AREA, NR32_SET_THREAD_AREA};
    use crate::syscall::linux::syscall32;
    use iced_x86::{Decoder, DecoderOptions};

    const DATA: u64 = 0x80000;
    const TLS: u64 = DATA + 0x100;
    let mut emu = emu32();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("thread descriptor", DATA, 0x1000, Permission::READ_WRITE)
        .unwrap();
    let invoke = |emu: &mut crate::emu::Emu, nr, address| {
        emu.regs_mut().rax = nr;
        emu.regs_mut().rbx = address;
        syscall32::gateway(emu);
        emu.regs().get_eax() as u32
    };
    let instruction = |bytes: &[u8]| Decoder::new(32, bytes, DecoderOptions::NONE).decode();
    assert_eq!(invoke(&mut emu, NR32_SET_THREAD_AREA, 0), EFAULT as u32);
    emu.maps.write_dword(DATA, u32::MAX);
    emu.maps.write_dword(DATA + 4, TLS as u32);
    emu.maps.write_dword(DATA + 8, 0xfffff);
    emu.maps.write_dword(DATA + 12, 0x51);
    assert_eq!(invoke(&mut emu, NR32_SET_THREAD_AREA, DATA), 0);
    let entry = emu.maps.read_dword(DATA).unwrap();
    let selector = ((entry << 3) | 3) as u64;
    let load_gs = instruction(&[0x8e, 0xe8]); // mov gs, ax
    let store = instruction(&[0x65, 0x88, 0x43, 2]); // mov gs:[ebx+2], al
    let load = instruction(&[0x65, 0x0f, 0xb6, 0x43, 2]); // movzx eax, byte ptr gs:[ebx+2]
    assert!(emu.set_operand_value(&load_gs, 0, selector));
    emu.regs_mut().rbx = 3;
    emu.maps.write_dword(TLS + 5, 0xaabb_ccdd);
    assert!(emu.set_operand_value(&store, 0, 0x11));
    assert_eq!(emu.get_operand_value(&load, 1, true), Some(0x11));
    assert_eq!(emu.maps.read_dword(TLS + 5), Some(0xaabb_cc11));
    assert_eq!(emu.get_operand_value(&load, 1, false), Some(TLS + 5));
    let lea = instruction(&[0x65, 0x8d, 0x43, 2]); // lea eax, gs:[ebx+2]
    assert_eq!(emu.get_operand_value(&lea, 1, false), Some(5));
    let xmm = instruction(&[0x65, 0xf3, 0x0f, 0x6f, 0x43, 2]); // movdqu xmm0, gs:[ebx+2]
    assert_eq!(
        emu.get_operand_xmm_value_128(&xmm, 1, true),
        Some(0xaabb_cc11)
    );
    for _ in 0..2 {
        emu.maps.write_dword(DATA, u32::MAX);
        assert_eq!(invoke(&mut emu, NR32_SET_THREAD_AREA, DATA), 0);
    }
    emu.maps.write_dword(DATA, u32::MAX);
    assert_eq!(invoke(&mut emu, NR32_SET_THREAD_AREA, DATA), ESRCH as u32);
    assert_eq!(invoke(&mut emu, NR32_GET_THREAD_AREA, DATA), EINVAL as u32);
    emu.maps.write_dword(DATA, entry);
    emu.maps.write_dword(DATA + 4, 0);
    assert_eq!(invoke(&mut emu, NR32_GET_THREAD_AREA, DATA), 0);
    assert_eq!(emu.maps.read_dword(DATA + 4), Some(TLS as u32));
}
