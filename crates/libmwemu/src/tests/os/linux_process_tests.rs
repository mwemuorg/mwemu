use super::linux_syscall::syscall;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::*;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::system::*;
use crate::syscall::linux::syscall32;
use crate::tests::helpers::{self, roundtrip_snapshot};
use crate::{emu_aarch64, emu32, emu64};
use itertools::iproduct;

#[test]
fn refused_linux_fork_retries_after_raising_the_memory_limit() {
    const CODE: u64 = 0x400000;
    const INT_80: &[u8] = &[0xcd, 0x80];
    const PREFIXED_SYSCALL: &[u8] = &[0x48, 0x0f, 0x05];
    // The i386 gateway reads EAX. A refused fork must preserve the full saved register.
    let i386_accumulator = (1_u64 << u32::BITS) | NR32_FORK;
    for (arch, accumulator, instruction) in [
        (Arch::X86, i386_accumulator, INT_80),
        (Arch::X86_64, NR64_FORK, PREFIXED_SYSCALL),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        let size = instruction.len() as u64;
        emu.maps.set_guest_memory_limit(Some(size)).unwrap();
        emu.maps
            .create_map("syscall", CODE, size, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        assert!(emu.maps.write_bytes(CODE, instruction));
        emu.set_pc(CODE);
        emu.regs_mut().rax = accumulator;
        let parent = emu.processes.pid;

        assert!(!emu.step(), "{arch:?}");
        assert!(emu.maps.guest_memory_limit_exceeded().is_some(), "{arch:?}");
        assert_eq!(emu.regs().rax, accumulator, "{arch:?}");
        assert_eq!((emu.pc(), emu.processes.pid), (CODE, parent), "{arch:?}");
        assert!(!emu.processes.in_child());

        emu.maps.set_guest_memory_limit(Some(2 * size)).unwrap();
        assert!(emu.step(), "{arch:?}");
        let child = emu.processes.pid;
        let next_pc = CODE + size;
        assert_ne!(child, parent, "{arch:?}");
        assert_eq!((emu.pc(), emu.regs().rax), (next_pc, 0), "{arch:?}");

        assert_eq!(emu.process_exit(0), Some(child), "{arch:?}");
        assert_eq!(emu.processes.pid, parent, "{arch:?}");
        assert_eq!((emu.pc(), emu.regs().rax), (next_pc, child), "{arch:?}");
    }
}

#[test]
fn amd64_fork_resumes_the_parent_and_reaps_the_child_once() {
    const CODE: u64 = 0x400000;
    const DATA: u64 = 0x500000;
    const STATUS: u64 = DATA + 4;
    const CHILD_STATUS: u64 = 7;
    const PREFIXED_SYSCALL: &[u8] = &[0x48, 0x0f, 0x05];

    helpers::setup();
    let mut emu = emu64();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("syscall", CODE, 16, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    emu.maps
        .create_map("data", DATA, 16, Permission::READ_WRITE)
        .unwrap();
    assert!(emu.maps.write_bytes(CODE, PREFIXED_SYSCALL));
    emu.set_pc(CODE);
    let parent = emu.processes.pid;
    assert_eq!(syscall(&mut emu, NR64_FORK, [0; 3]), 0);
    let child = emu.processes.pid;
    assert_eq!(emu.processes.ppid, parent);
    assert!(emu.maps.write_dword(DATA, 1));

    syscall(&mut emu, NR64_EXIT_GROUP, [CHILD_STATUS, 0, 0]);
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(emu.pc(), CODE + PREFIXED_SYSCALL.len() as u64);
    assert_eq!(emu.regs().rax, child);
    assert_eq!(emu.maps.read_dword(DATA), Some(0));

    assert_eq!(syscall(&mut emu, NR64_WAIT4, [child, u64::MAX, 0]), EFAULT);
    assert_eq!(syscall(&mut emu, NR64_WAIT4, [child, STATUS, 0]), child);
    assert_eq!(
        emu.maps.read_dword(STATUS),
        Some((CHILD_STATUS << 8) as u32)
    );
    assert_eq!(syscall(&mut emu, NR64_WAIT4, [child, STATUS, 0]), ECHILD);
}

#[test]
fn i386_parent_reaps_child_that_execs_an_amd64_image() {
    use crate::maps::writes::WriteOrigin;
    use crate::threading::process::exit_status;
    use byteorder::{LittleEndian as LE, WriteBytesExt};
    use goblin::elf::{
        header::{ELFCLASS64, ELFDATA2LSB, ELFMAG, EM_X86_64, ET_EXEC},
        program_header::{PF_R, PF_W, PF_X, PT_LOAD},
    };

    const CHILD_STATUS: u8 = 37;
    const CHILD_PATH: &str = "/bin/child64";
    const CHILD_BASE: u64 = 0x0040_0000;
    const EHDR: u16 = 64;
    const PHDR: u16 = 56;
    const PARENT_BASE: u64 = 0x0804_8000;
    const PATH: u64 = 0x0805_0000;
    const STATUS: u64 = PATH + 64;

    #[rustfmt::skip]
    const CHILD_CODE: &[u8] = &[
        0x41, 0xb8, CHILD_STATUS, 0, 0, 0,   // mov r8d, CHILD_STATUS
        0xb8, NR64_EXIT as u8, 0, 0, 0,      // mov eax, SYS_exit
        0x44, 0x89, 0xc7,                    // mov edi, r8d
        0xc6, 0x05, 2, 0, 0, 0, 1,           // mov byte ptr [rip + 2], 1
        0x0f, 0x05,                          // syscall
        0,                                   // byte written by the child
    ];
    let entry_offset = (EHDR + PHDR) as u64;
    let size = entry_offset + CHILD_CODE.len() as u64;
    let child_output = CHILD_BASE + size - 1;
    let mut image = ELFMAG.to_vec();
    image.extend_from_slice(&[ELFCLASS64, ELFDATA2LSB, 1]);
    image.resize(16, 0);
    image.write_u16::<LE>(ET_EXEC).unwrap();
    image.write_u16::<LE>(EM_X86_64).unwrap();
    image.write_u32::<LE>(1).unwrap();
    for value in [CHILD_BASE + entry_offset, EHDR as u64, 0] {
        image.write_u64::<LE>(value).unwrap();
    }
    image.write_u32::<LE>(0).unwrap();
    for value in [EHDR, PHDR, 1, 0, 0, 0] {
        image.write_u16::<LE>(value).unwrap();
    }
    image.write_u32::<LE>(PT_LOAD).unwrap();
    image.write_u32::<LE>(PF_R | PF_W | PF_X).unwrap();
    for value in [0, CHILD_BASE, CHILD_BASE, size, size, 4096] {
        image.write_u64::<LE>(value).unwrap();
    }
    image.extend_from_slice(CHILD_CODE);

    #[rustfmt::skip]
    const PARENT_CODE: &[u8] = &[
        0xb8, NR32_FORK as u8, 0, 0, 0,      // mov eax, SYS_fork
        0xcd, 0x80,                          // int 80h
        0x85, 0xc0,                          // test eax, eax
        0x75, 6,                             // jnz parent
        0xb0, NR32_EXECVE as u8,             // child: mov al, SYS_execve
        0xcd, 0x80,                          // execve(ebx=PATH, NULL, NULL)
        0x0f, 0x0b,                          // ud2: execve returned
        0x89, 0xc3,                          // parent: mov ebx, eax (child pid)
        0x89, 0xf1,                          // mov ecx, esi (status address)
        0xb8, NR32_WAITPID as u8, 0, 0, 0,   // mov eax, SYS_waitpid
        0xcd, 0x80,                          // waitpid(child, STATUS, 0)
        0x8b, 0x19,                          // mov ebx, [ecx]
        0xc1, 0xeb, 8,                       // shr ebx, 8 (child exit code)
        0xb8, NR32_EXIT as u8, 0, 0, 0,      // mov eax, SYS_exit
        0xcd, 0x80,                          // exit(child exit code)
    ];
    let mut emu = emu32();
    emu.os = OperatingSystem::Linux;
    emu.cfg.max_instructions = Some(100);
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.linux_files
        .as_mut()
        .unwrap()
        .mount_executable(CHILD_PATH, &image)
        .unwrap();
    emu.maps
        .create_map(
            "code",
            PARENT_BASE,
            PARENT_CODE.len() as u64,
            Permission::READ_EXECUTE,
        )
        .unwrap()
        .force_write_bytes(PARENT_BASE, PARENT_CODE);
    emu.maps
        .create_map("data", PATH, 4096, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(PATH, CHILD_PATH);
    let regs = emu.regs_mut();
    [regs.rbx, regs.rcx, regs.rdx, regs.rsi] = [PATH, 0, 0, STATUS];
    emu.set_pc(PARENT_BASE);
    let parent = emu.processes.pid;
    let mut cursor = emu.maps.observe_writes();

    emu.run(None).unwrap();

    let writes = cursor.read().writes;
    assert!(
        writes
            .iter()
            .any(|w| w.origin == WriteOrigin::Mapped(child_output) && w.len == 1 && w.changed)
    );
    let status = cursor.location(&emu.maps, STATUS).unwrap();
    assert!(writes.iter().any(|w| w.overlaps(status, 4)));
    assert_eq!(emu.fault_count, 0);
    assert_eq!(emu.cfg.arch, Arch::X86);
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(
        emu.maps.read_dword(STATUS),
        Some((CHILD_STATUS as u32) << 8)
    );
    assert_eq!(
        emu.processes.exit_status,
        Some(exit_status(CHILD_STATUS as u64))
    );
}

#[test]
fn i386_waitpid_resumes_a_sleeping_child_before_reaping_it() {
    const CODE: u64 = 0x400000;
    const REQUEST: u64 = 0x500000;
    const STATUS: u64 = REQUEST + 8;
    const CHILD_STATUS: u64 = 7;

    helpers::setup();
    let mut emu = emu32();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("syscalls", CODE, 4, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    assert!(emu.maps.write_bytes(CODE, &[0xcd, 0x80, 0xcd, 0x80]));
    emu.maps
        .create_map("timespec", REQUEST, 12, Permission::READ_WRITE)
        .unwrap();
    emu.set_pc(CODE);
    let parent = emu.processes.pid;
    assert_eq!(syscall(&mut emu, NR32_NANOSLEEP, [0, 0, 0]), EFAULT);
    assert!(emu.maps.write_qword(REQUEST, u32::MAX as u64));
    assert_eq!(syscall(&mut emu, NR32_NANOSLEEP, [REQUEST, 0, 0]), EINVAL);
    assert!(emu.maps.write_qword(REQUEST, 60));

    assert_eq!(syscall(&mut emu, NR32_FORK, [0; 3]), 0);
    let child = emu.processes.pid;
    assert_ne!(parent, child);
    emu.set_pc(CODE + 2);
    assert_eq!(syscall(&mut emu, NR32_NANOSLEEP, [REQUEST, 0, 0]), child);
    assert_eq!((emu.processes.pid, emu.pc()), (parent, CODE + 2));
    assert_eq!(syscall(&mut emu, NR32_WAITPID, [child, STATUS, WNOHANG]), 0);
    assert_eq!(emu.maps.read_dword(STATUS), Some(0));

    syscall(&mut emu, NR32_WAITPID, [child, STATUS, 0]);
    assert_eq!((emu.processes.pid, emu.pc()), (child, CODE + 4));
    assert_eq!(emu.regs().get_eax(), 0);
    syscall(&mut emu, NR32_EXIT, [CHILD_STATUS, 0, 0]);
    assert_eq!((emu.processes.pid, emu.pc()), (parent, CODE + 2));
    assert_eq!(emu.regs().get_eax(), NR32_WAITPID);
    syscall32::gateway(&mut emu);
    assert_eq!(emu.regs().get_eax(), child);
    assert_eq!(
        emu.maps.read_dword(STATUS),
        Some((CHILD_STATUS << 8) as u32)
    );
    assert_eq!(syscall(&mut emu, NR32_WAITPID, [child, STATUS, 0]), ECHILD);
}

#[test]
fn aarch64_clone_returns_in_both_processes_and_wait4_reaps_once() {
    const CODE: u64 = 0x400000;
    const PARENT_TID: u64 = 0x500000;
    const CHILD_TID: u64 = PARENT_TID + 4;
    const STATUS: u64 = CHILD_TID + 4;
    const SVC: [u8; 4] = [1, 0, 0, 0xd4];
    const FLAGS: u64 = CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | SIGCHLD;
    let mut emu = Emu::new(Arch::Aarch64);
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("code", CODE, 16, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    emu.maps
        .create_map("data", PARENT_TID, 16, Permission::READ_WRITE)
        .unwrap();
    for offset in [0, 4, 8] {
        assert!(emu.maps.write_bytes(CODE + offset, &SVC));
    }
    emu.set_pc(CODE);
    let parent = emu.processes.pid;
    let regs = &mut emu.regs_aarch64_mut().x;
    regs[8] = NRA64_CLONE;
    regs[..5].copy_from_slice(&[FLAGS, 0, PARENT_TID, 0, CHILD_TID]);
    assert!(emu.step());
    let child = emu.processes.pid;
    assert_ne!(child, parent);
    assert_eq!(emu.regs_aarch64().x[0], 0);
    assert_eq!(emu.maps.read_dword(PARENT_TID), Some(0));
    assert_eq!(emu.maps.read_dword(CHILD_TID), Some(child as u32));
    assert_eq!(emu.threads[0].clear_child_tid, CHILD_TID);
    emu.regs_aarch64_mut().x[8] = NRA64_EXIT;
    emu.regs_aarch64_mut().x[0] = 7;
    assert!(emu.step());
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(emu.pc(), CODE + SVC.len() as u64);
    assert_eq!(emu.regs_aarch64().x[0], child);
    assert_eq!(emu.maps.read_dword(PARENT_TID), Some(child as u32));
    assert_eq!(emu.maps.read_dword(CHILD_TID), Some(0));
    emu.regs_aarch64_mut().x[3] = 0;
    assert_eq!(syscall(&mut emu, NRA64_WAIT4, [child, STATUS, 0]), child);
    assert_eq!(emu.maps.read_dword(STATUS), Some(7 << 8));
    assert_eq!(syscall(&mut emu, NRA64_WAIT4, [child, STATUS, 0]), ECHILD);
}

#[test]
fn aarch64_clone_retries_only_after_the_guest_memory_limit_is_raised() {
    const CODE: u64 = 0x400000;
    const SVC: [u8; 4] = [1, 0, 0, 0xd4];
    let mut emu = Emu::new(Arch::Aarch64);
    emu.os = OperatingSystem::Linux;
    let size = SVC.len() as u64;
    emu.maps.set_guest_memory_limit(Some(size)).unwrap();
    emu.maps
        .create_map("svc", CODE, size, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    assert!(emu.maps.write_bytes(CODE, &SVC));
    emu.set_pc(CODE);
    emu.regs_aarch64_mut().x[8] = NRA64_CLONE;
    emu.regs_aarch64_mut().x[0] = SIGCHLD;
    let parent = emu.processes.pid;
    assert!(!emu.step());
    assert!(emu.maps.guest_memory_limit_exceeded().is_some());
    assert_eq!(emu.pc(), CODE);
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(emu.regs_aarch64().x[8], NRA64_CLONE);
    assert_eq!(emu.regs_aarch64().x[0], SIGCHLD);
    emu.maps.set_guest_memory_limit(Some(2 * size)).unwrap();
    assert!(emu.step());
    let child = emu.processes.pid;
    assert_ne!(child, parent);
    assert_eq!(emu.regs_aarch64().x[0], 0);
    assert_eq!(emu.process_exit(0), Some(child));
    assert_eq!(emu.regs_aarch64().x[0], child);
    assert_eq!(emu.pc(), CODE + size);
}

#[test]
fn fork_style_clone_and_clone3_share_pid_and_wait_semantics() {
    const CODE: u64 = 0x400000;
    const DATA: u64 = 0x500000;
    const CLONE_ARGS_SIZE: u64 = 64;
    const CHILD_STATUS: u64 = 5;
    const SIGINFO_STATUS_OFFSET: u64 = 2 * size_of::<u32>() as u64;
    const EXIT_SIGNAL: u64 = 4 * size_of::<u64>() as u64;
    for (arch, clone, clone3, exit, wait, waitid, code) in [
        (
            Arch::X86,
            NR32_CLONE,
            NR32_CLONE3,
            NR32_EXIT,
            NR32_WAITPID,
            NR32_WAITID,
            &[0xcd, 0x80][..],
        ),
        (
            Arch::X86_64,
            NR64_CLONE,
            NR64_CLONE3,
            NR64_EXIT,
            NR64_WAIT4,
            NR64_WAITID,
            &[0x0f, 0x05][..],
        ),
        (
            Arch::Aarch64,
            NRA64_CLONE,
            NRA64_CLONE3,
            NRA64_EXIT,
            NRA64_WAIT4,
            NRA64_WAITID,
            &[1, 0, 0, 0xd4][..],
        ),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("syscall", CODE, 16, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        emu.maps
            .create_map("arguments", DATA, 256, Permission::READ_WRITE)
            .unwrap();
        assert!(emu.maps.write_bytes(CODE, code));
        assert!(emu.maps.write_qword(DATA + EXIT_SIGNAL, SIGCHLD));
        let parent = emu.processes.pid;
        for (number, args) in [
            (clone, [SIGCHLD, 0, 0]),
            (clone3, [DATA, CLONE_ARGS_SIZE, 0]),
        ] {
            emu.set_pc(CODE);
            assert_eq!(syscall(&mut emu, number, args), 0, "{arch:?}");
            let child = emu.processes.pid;
            assert_ne!(child, parent);
            syscall(&mut emu, exit, [CHILD_STATUS, 0, 0]);
            assert_eq!(emu.processes.pid, parent);
            assert_eq!(emu.pc(), CODE + code.len() as u64);
            let info = DATA + CLONE_ARGS_SIZE;
            let fields = info + if arch.is_64bits() { 16 } else { 12 };
            let observe =
                |emu: &mut Emu| syscall(emu, waitid, [P_PID, child, info, WEXITED | WNOWAIT]);
            assert_eq!(observe(&mut emu), 0);
            assert_eq!(emu.maps.read_dword(fields), Some(child as u32));
            assert_eq!(
                emu.maps.read_dword(fields + SIGINFO_STATUS_OFFSET),
                Some(CHILD_STATUS as u32)
            );
            assert_eq!(syscall(&mut emu, wait, [child, DATA, 0]), child);
            assert_eq!(emu.maps.read_dword(DATA), Some((CHILD_STATUS as u32) << 8));
            assert_eq!(observe(&mut emu), ECHILD);
            assert!(emu.maps.write_qword(DATA, 0));
        }
    }
}

#[test]
fn aarch64_clone3_validates_the_frame_before_switching_processes() {
    const DATA: u64 = 0x500000;
    const SIZE: u64 = 64;
    const STACK: u64 = 0x700000;
    const STACK_SIZE: u64 = 4096;
    const TLS: u64 = 0x800000;
    let mut emu = emu_aarch64();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("arguments", DATA, 128, Permission::READ_WRITE)
        .unwrap();
    let parent = emu.processes.pid;
    for (address, size, error) in [
        (DATA, SIZE - 1, EINVAL),
        (0, SIZE, EFAULT),
        (DATA, 4097, E2BIG),
    ] {
        assert_eq!(syscall(&mut emu, NRA64_CLONE3, [address, size, 0]), error);
        assert_eq!(emu.processes.pid, parent);
    }
    const CLONE_NEWNS: u64 = 0x20000;
    emu.maps.write_qword(DATA, CLONE_NEWNS);
    assert_eq!(syscall(&mut emu, NRA64_CLONE3, [DATA, SIZE, 0]), ENOSYS);
    assert_eq!(emu.processes.pid, parent);

    let args = [CLONE_SETTLS, 0, 0, 0, SIGCHLD, STACK, STACK_SIZE, TLS];
    for (index, word) in args.into_iter().enumerate() {
        assert!(
            emu.maps
                .write_qword(DATA + index as u64 * size_of::<u64>() as u64, word)
        );
    }
    let old_sp = emu.sp();
    let old_tls = emu.regs_aarch64().tpidr_el0;
    assert_eq!(syscall(&mut emu, NRA64_CLONE3, [DATA, SIZE, 0]), 0);
    assert_eq!(emu.sp(), STACK + STACK_SIZE);
    assert_eq!(emu.regs_aarch64().tpidr_el0, TLS);
    syscall(&mut emu, NRA64_EXIT, [0; 3]);
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(emu.sp(), old_sp);
    assert_eq!(emu.regs_aarch64().tpidr_el0, old_tls);
}

#[test]
fn futex_wait_checks_the_guest_word_and_never_unlocks_it() {
    const WORD: u64 = 0x500000;
    const FUTEX_WAIT: u64 = 0;
    for (arch, number) in [
        (Arch::Aarch64, NRA64_FUTEX),
        (Arch::X86, NR32_FUTEX),
        (Arch::X86_64, NR64_FUTEX),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("futex", WORD, 4, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_dword(WORD, 7);
        assert_eq!(
            syscall(&mut emu, number, [WORD, FUTEX_WAIT, 8]),
            EAGAIN,
            "{arch:?}"
        );
        assert_eq!(syscall(&mut emu, number, [WORD + 1, FUTEX_WAIT, 7]), EINVAL);
        assert_eq!(syscall(&mut emu, number, [WORD + 4, FUTEX_WAIT, 7]), EFAULT);
        syscall(&mut emu, number, [WORD, FUTEX_WAIT, 7]);
        assert_eq!(emu.maps.read_dword(WORD), Some(7));
    }
}

#[test]
fn scheduler_reports_one_cpu_in_a_native_word() {
    const MASK: u64 = 0x600000;
    for (arch, number) in [
        (Arch::X86_64, NR64_SCHED_GETAFFINITY),
        (Arch::X86, NR32_SCHED_GETAFFINITY),
        (Arch::Aarch64, NRA64_SCHED_GETAFFINITY),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("cpu mask", MASK, 32, Permission::READ_WRITE)
            .unwrap();
        let width = if arch.is_64bits() { 8 } else { 4 };
        emu.maps.write_bytes(MASK, &[0xff; 32]);
        assert_eq!(syscall(&mut emu, number, [0, 32, MASK]), width, "{arch:?}");
        assert_eq!(emu.maps.read_dword(MASK), Some(1));
        assert_eq!(emu.maps.read_byte(MASK + width), Some(0xff));
        assert_eq!(syscall(&mut emu, number, [0, 1, MASK]), EINVAL);
        assert_eq!(syscall(&mut emu, number, [0, 32, 0]), EFAULT);
    }
}

#[test]
fn shared_clone_resumes_the_child_and_exit_wakes_its_joiner() {
    const CODE: u64 = 0x400000;
    const PARENT_TID: u64 = 0x500000;
    const CHILD_TID: u64 = PARENT_TID + 4;
    const STACK: u64 = 0x700000;
    const TLS: u64 = 0x600000;
    const USER_DESC: u64 = CHILD_TID + 4;
    const FLAGS: u64 = CLONE_VM
        | CLONE_SETTLS
        | CLONE_SIGHAND
        | CLONE_THREAD
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_SETTID
        | CLONE_CHILD_CLEARTID;
    const WAIT: u64 = 0;
    for (arch, clone, futex, exit, trap) in [
        (
            Arch::X86,
            NR32_CLONE,
            NR32_FUTEX,
            NR32_EXIT,
            &[0xcd, 0x80][..],
        ),
        (
            Arch::X86_64,
            NR64_CLONE,
            NR64_FUTEX,
            NR64_EXIT,
            &[0x48, 0x0f, 0x05],
        ),
        (
            Arch::Aarch64,
            NRA64_CLONE,
            NRA64_FUTEX,
            NRA64_EXIT,
            &[1, 0, 0, 0xd4],
        ),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("trap", CODE, 16, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        emu.maps
            .create_map("tids and user_desc", PARENT_TID, 24, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_bytes(CODE, trap);
        emu.set_pc(CODE);
        let (fourth, fifth) = match arch {
            Arch::X86 => {
                const FIRST_TLS_ENTRY: u32 = 6;
                const DESC_32BIT: u32 = 1;
                emu.maps.write_dword(USER_DESC, FIRST_TLS_ENTRY);
                emu.maps.write_dword(USER_DESC + 4, TLS as u32);
                emu.maps.write_dword(USER_DESC + 12, DESC_32BIT);
                (USER_DESC, CHILD_TID)
            }
            Arch::Aarch64 => (TLS, CHILD_TID),
            Arch::X86_64 => (CHILD_TID, TLS),
        };
        let tid = syscall(
            &mut emu,
            clone,
            [FLAGS, STACK, PARENT_TID, fourth, fifth, 0],
        );
        assert_eq!(emu.threads.len(), 2, "{arch:?}");
        assert_eq!(tid, emu.threads[1].id);
        assert_eq!(emu.maps.read_dword(PARENT_TID), Some(tid as u32));
        assert_eq!(emu.maps.read_dword(CHILD_TID), Some(tid as u32));
        assert_eq!(syscall(&mut emu, futex, [CHILD_TID, WAIT, tid]), 0);
        assert_eq!(emu.threads[0].blocked_on_cs, Some(CHILD_TID));
        emu.current_thread_id = 1;
        assert_eq!(emu.pc(), CODE + trap.len() as u64);
        assert_eq!(emu.sp(), STACK);
        let result = if arch == Arch::Aarch64 {
            emu.regs_aarch64().x[0]
        } else {
            emu.regs().rax
        };
        assert_eq!(result, 0);
        match arch {
            Arch::X86 => {
                emu.maps.write_dword(USER_DESC + 4, 0);
                assert_eq!(
                    syscall(&mut emu, NR32_GET_THREAD_AREA, [USER_DESC, 0, 0]),
                    0
                );
                assert_eq!(emu.maps.read_dword(USER_DESC + 4), Some(TLS as u32));
            }
            Arch::X86_64 => assert_eq!(emu.regs().fs, TLS),
            Arch::Aarch64 => assert_eq!(emu.regs_aarch64().tpidr_el0, TLS),
        }
        syscall(&mut emu, exit, [0; 3]);
        assert!(emu.threads[1].suspended);
        assert_eq!(emu.maps.read_dword(CHILD_TID), Some(0));
        assert_eq!(emu.threads[0].blocked_on_cs, None);
    }
}

#[test]
fn shared_memory_clone_only_shares_descriptors_with_clone_files() {
    use crate::syscall::linux::constants::errors::EBADF;
    use crate::syscall::linux::constants::system::{CLONE_FILES, CLONE_VFORK};

    const DATA: u64 = 0x500000;
    const ALIAS: u64 = 32;
    let calls = [
        (
            Arch::X86,
            NR32_PIPE2,
            NR32_CLONE,
            NR32_DUP3,
            NR32_EXIT,
            NR32_CLOSE,
            NR32_READ,
        ),
        (
            Arch::X86_64,
            NR64_PIPE2,
            NR64_CLONE,
            NR64_DUP3,
            NR64_EXIT,
            NR64_CLOSE,
            NR64_READ,
        ),
        (
            Arch::Aarch64,
            NRA64_PIPE2,
            NRA64_CLONE,
            NRA64_DUP3,
            NRA64_EXIT,
            NRA64_CLOSE,
            NRA64_READ,
        ),
    ];
    for ((arch, pipe, clone, dup, exit, close, read), files, guest_fs) in
        iproduct!(calls, [0, CLONE_FILES], [false, true])
    {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        if guest_fs {
            emu.set_linux_files(Vec::new(), Vec::new());
        }
        emu.maps
            .create_map("pipe", DATA, 32, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(syscall(&mut emu, pipe, [DATA, 0, 0]), 0);
        let reader = emu.maps.read_dword(DATA).unwrap() as u64;
        let writer = emu.maps.read_dword(DATA + 4).unwrap() as u64;
        let flags = CLONE_VM | CLONE_VFORK | SIGCHLD | files;
        syscall(&mut emu, clone, [flags, 0, 0]);
        assert_eq!(emu.threads.len(), 2);
        emu.current_thread_id = 1;
        assert_eq!(syscall(&mut emu, dup, [writer, ALIAS, 0]), ALIAS);
        if guest_fs && files == 0 {
            emu = roundtrip_snapshot(&emu);
        }
        syscall(&mut emu, exit, [0; 3]);
        emu.current_thread_id = 0;
        assert_eq!(syscall(&mut emu, close, [writer, 0, 0]), 0);
        let expected = if files == 0 { EBADF } else { 0 };
        assert_eq!(syscall(&mut emu, close, [ALIAS, 0, 0]), expected);
        // No writer may survive in a retired child's private table.
        assert_eq!(syscall(&mut emu, read, [reader, DATA + 16, 1]), 0);
    }
}

#[test]
fn raw_compat_clone_preserves_long_mode_continuations() {
    const CODE: u64 = 0x1_0040_0000;
    const STACK: u64 = CODE + 0x800;
    const INT80: [u8; 2] = [0xcd, 0x80];
    let mut emu = Emu::new(Arch::X86_64);
    emu.os = OperatingSystem::Linux;
    emu.cfg.console_enabled = false;
    emu.maps
        .create_map("compat", CODE, 4096, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    emu.maps.write_bytes(CODE, &INT80);
    emu.maps.write_bytes(CODE + 2, &INT80);
    emu.set_pc(CODE);
    emu.set_sp(STACK);
    let parent = emu.processes.pid;
    emu.regs_mut().rax = NR32_CLONE;
    emu.regs_mut().rbx = SIGCHLD;
    emu.regs_mut().rcx = 0;
    assert!(emu.step());
    let child = emu.processes.pid;
    assert_ne!(child, parent);
    assert_eq!(emu.regs().rax, 0);
    assert_eq!(emu.pc(), CODE + 2);
    assert_eq!(emu.sp(), STACK);
    emu.regs_mut().rax = NR32_EXIT;
    emu.regs_mut().rbx = 0;
    assert!(emu.step());
    assert_eq!(emu.pc(), CODE + 2);
    assert_eq!(emu.sp(), STACK);
    assert_eq!(emu.regs().rax, child);
    assert_eq!(emu.processes.pid, parent);
}
