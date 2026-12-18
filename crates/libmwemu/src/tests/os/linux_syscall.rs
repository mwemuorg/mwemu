use iced_x86::{Decoder, DecoderOptions};

use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EFAULT, EINVAL, ENODEV, ENOSYS, ESRCH};
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::system::{ARCH_GET_CPUID, ARCH_GET_FS, ARCH_SET_CPUID};
use crate::syscall::linux::{GUEST_ID, syscall_aarch64, syscall32, syscall64};
use crate::tests::helpers;
use crate::{emu_aarch64, emu32, emu64};

// Set the trap registers independently of the ABI adapter under test.
pub(super) fn syscall<const N: usize>(emu: &mut Emu, number: u64, values: [u64; N]) -> u64 {
    let mut args = [0; 6];
    args[..N].copy_from_slice(&values);
    let [a, b, c, d, e, f] = args;
    match emu.cfg.arch {
        Arch::X86 => {
            let r = emu.regs_mut();
            [r.rax, r.rbx, r.rcx, r.rdx, r.rsi, r.rdi, r.rbp] = [number, a, b, c, d, e, f];
            syscall32::gateway(emu);
            let result = emu.regs().get_eax();
            const MAX_ERRNO: u64 = 4095;
            if result > u32::MAX as u64 - MAX_ERRNO {
                result | !(u32::MAX as u64)
            } else {
                result
            }
        }
        Arch::X86_64 => {
            let r = emu.regs_mut();
            [r.rax, r.rdi, r.rsi, r.rdx, r.r10, r.r8, r.r9] = [number, a, b, c, d, e, f];
            syscall64::gateway(emu);
            emu.regs().rax
        }
        Arch::Aarch64 => {
            let r = emu.regs_aarch64_mut();
            r.x[8] = number;
            r.x[..args.len()].copy_from_slice(&args);
            syscall_aarch64::gateway(emu);
            emu.regs_aarch64().x[0]
        }
    }
}

pub(super) const DATA: u64 = 0x80000;
pub(super) const AT_FDCWD: u64 = -100i64 as u64;
pub(super) const AF_INET: u64 = 2;
pub(super) const SOCK_STREAM: u64 = 1;
pub(super) const IOVEC: u64 = 0x90000;
pub(super) const ARCHITECTURES: [Arch; 3] = [Arch::X86, Arch::X86_64, Arch::Aarch64];

// Linux UAPI values are intentionally independent of the flag decoder.
pub(super) fn open_flags(arch: Arch) -> (u64, u64) {
    match arch {
        Arch::X86 | Arch::X86_64 => (0x10000, 0x410000),
        Arch::Aarch64 => (0x4000, 0x404000),
    }
}

pub(super) fn stat_mode_offset(arch: Arch) -> u64 {
    match arch {
        Arch::X86 => 8,
        Arch::X86_64 => 24,
        Arch::Aarch64 => 16,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Operation {
    GetPid,
    GetPpid,
    GetTid,
    SetTidAddress,
    ChmodAt,
    ChmodAt2,
    Read,
    Write,
    Writev,
    Fcntl,
    Pipe2,
    Eventfd2,
    OpenAt,
    GetDents64,
    SymlinkAt,
    AccessAt,
    UnlinkAt,
    ReadlinkAt,
    Exec,
    ExecAt,
    DupTo,
    Memfd,
    Seek,
    Fstat,
    Ioctl,
    Dup,
    Socket,
    Epoll,
    EpollCtl,
    Close,
}

impl Operation {
    pub(super) fn number(self, arch: Arch) -> u64 {
        let numbers = match self {
            Self::GetPid => [NR32_GETPID, NR64_GETPID, NRA64_GETPID],
            Self::GetPpid => [NR32_GETPPID, NR64_GETPPID, NRA64_GETPPID],
            Self::GetTid => [NR32_GETTID, NR64_GETTID, NRA64_GETTID],
            Self::SetTidAddress => [
                NR32_SET_TID_ADDRESS,
                NR64_SET_TID_ADDRESS,
                NRA64_SET_TID_ADDRESS,
            ],
            Self::ChmodAt => [NR32_FCHMODAT, NR64_FCHMODAT, NRA64_FCHMODAT],
            Self::ChmodAt2 => [NR32_FCHMODAT2, NR64_FCHMODAT2, NRA64_FCHMODAT2],
            Self::Read => [NR32_READ, NR64_READ, NRA64_READ],
            Self::Write => [NR32_WRITE, NR64_WRITE, NRA64_WRITE],
            Self::Writev => [NR32_WRITEV, NR64_WRITEV, NRA64_WRITEV],
            Self::Fcntl => [NR32_FCNTL, NR64_FCNTL, NRA64_FCNTL],
            Self::Pipe2 => [NR32_PIPE2, NR64_PIPE2, NRA64_PIPE2],
            Self::Eventfd2 => [NR32_EVENTFD2, NR64_EVENTFD2, NRA64_EVENTFD2],
            Self::GetDents64 => [NR32_GETDENTS64, NR64_GETDENTS64, NRA64_GETDENTS64],
            Self::SymlinkAt => [NR32_SYMLINKAT, NR64_SYMLINKAT, NRA64_SYMLINKAT],
            Self::OpenAt => [NR32_OPENAT, NR64_OPENAT, NRA64_OPENAT],
            Self::AccessAt => [NR32_FACCESSAT, NR64_FACCESSAT, NRA64_FACCESSAT],
            Self::UnlinkAt => [NR32_UNLINKAT, NR64_UNLINKAT, NRA64_UNLINKAT],
            Self::ReadlinkAt => [NR32_READLINKAT, NR64_READLINKAT, NRA64_READLINKAT],
            Self::Exec => [NR32_EXECVE, NR64_EXECVE, NRA64_EXECVE],
            Self::ExecAt => [NR32_EXECVEAT, NR64_EXECVEAT, NRA64_EXECVEAT],
            Self::DupTo => [NR32_DUP2, NR64_DUP2, NRA64_DUP3],
            Self::Memfd => [NR32_MEMFD_CREATE, NR64_MEMFD_CREATE, NRA64_MEMFD_CREATE],
            Self::Fstat => [NR32_FSTAT, NR64_FSTAT, NRA64_FSTAT],
            Self::Ioctl => [NR32_IOCTL, NR64_IOCTL, NRA64_IOCTL],
            Self::Seek => [NR32_LSEEK, NR64_LSEEK, NRA64_LSEEK],
            Self::Dup => [NR32_DUP, NR64_DUP, NRA64_DUP],
            Self::Socket => [NR32_SOCKET, NR64_SOCKET, NRA64_SOCKET],
            Self::Epoll => [NR32_EPOLL_CREATE1, NR64_EPOLL_CREATE1, NRA64_EPOLL_CREATE1],
            Self::EpollCtl => [NR32_EPOLL_CTL, NR64_EPOLL_CTL, NRA64_EPOLL_CTL],
            Self::Close => [NR32_CLOSE, NR64_CLOSE, NRA64_CLOSE],
        };
        numbers[match arch {
            Arch::X86 => 0,
            Arch::X86_64 => 1,
            Arch::Aarch64 => 2,
        }]
    }
}

pub(super) fn environment(arch: Arch) -> Emu {
    helpers::setup();
    let mut emu = match arch {
        Arch::X86 => emu32(),
        Arch::X86_64 => emu64(),
        Arch::Aarch64 => emu_aarch64(),
    };
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("io data", DATA, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("io vectors", IOVEC, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu
}

pub(super) fn invoke<const N: usize>(emu: &mut Emu, operation: Operation, args: [u64; N]) -> i64 {
    syscall(emu, operation.number(emu.cfg.arch), args) as i64
}

pub(super) fn vectors(emu: &mut Emu, entries: &[(u64, u64)]) {
    let mut bytes = Vec::new();
    for &(address, length) in entries {
        for word in [address, length] {
            if emu.cfg.arch.is_64bits() {
                bytes.extend_from_slice(&word.to_le_bytes());
            } else {
                bytes.extend_from_slice(&(word as u32).to_le_bytes());
            }
        }
    }
    assert!(emu.maps.write_bytes(IOVEC, &bytes));
}

#[test]
fn syscall_names_follow_the_sparse_abi_tables() {
    for (number, name) in [
        (221, Some("fcntl64")),
        (222, None),
        (223, None),
        (224, Some("gettid")),
        (386, Some("rseq")),
        (392, None),
        (393, Some("semget")),
        (448, Some("process_mrelease")),
        (u32::MAX as u64, None),
    ] {
        assert_eq!(i386_syscall_name(number), name, "i386 syscall {number}");
    }

    for (number, name) in [
        (334, Some("rseq")),
        (400, None),
        (423, None),
        (424, Some("pidfd_send_signal")),
        (448, Some("process_mrelease")),
        (u64::MAX, None),
    ] {
        assert_eq!(x86_64_syscall_name(number), name, "x86_64 syscall {number}");
    }
    for (number, name) in [
        (0, Some("io_setup")),
        (53, Some("fchmodat")),
        (244, None),
        (259, None),
        (260, Some("wait4")),
        (403, None),
        (424, Some("pidfd_send_signal")),
        (452, Some("fchmodat2")),
        (u64::MAX, None),
    ] {
        assert_eq!(
            aarch64_syscall_name(number),
            name,
            "AArch64 syscall {number}"
        );
    }
}

#[test]
fn linux_system_calls_write_only_the_requested_guest_buffer() {
    const BASE: u64 = 0x400000;
    const FIELD_SIZE: usize = 65;
    const SIZE: usize = 6 * FIELD_SIZE;
    for (mut emu, uname, random, machine) in [
        (emu32(), NR32_UNAME, NR32_GETRANDOM, "i686"),
        (emu64(), NR64_UNAME, NR64_GETRANDOM, "x86_64"),
        (emu_aarch64(), NRA64_UNAME, NRA64_GETRANDOM, "aarch64"),
    ] {
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("utsname", BASE, SIZE as u64 + 1, Permission::READ_WRITE)
            .unwrap();
        emu.maps.fill_range(BASE, 0xcc, SIZE + 1);
        for invalid in [0, BASE + 2] {
            assert_eq!(syscall(&mut emu, uname, [invalid, 0, 0]), EFAULT);
        }
        assert_eq!(emu.maps.read_byte(BASE + 2), Some(0xcc));
        assert_eq!(syscall(&mut emu, uname, [BASE, 0, 0]), 0);
        assert_eq!(emu.maps.read_string(BASE), "Linux");
        assert_eq!(emu.maps.read_string(BASE + 4 * FIELD_SIZE as u64), machine);
        assert_eq!(emu.maps.read_byte(BASE + SIZE as u64), Some(0xcc));
        for (addr, size, flags, expected) in [
            (0, 0, 0, 0),
            (0, 1, 0, EFAULT),
            (BASE, 9, 6, EINVAL),
            (BASE, 9, 1, 9),
        ] {
            assert_eq!(syscall(&mut emu, random, [addr, size, flags]), expected);
        }
        assert_ne!(emu.maps.read_qword(BASE), Some(0));
        assert_eq!(emu.maps.read_byte(BASE + 9), Some(0));
    }
}

#[test]
fn linux_credential_queries_use_the_guest_id_and_native_element_width() {
    const DATA: u64 = 0x500000;
    for (mut emu, uid, groups, res, width) in [
        (emu32(), NR32_GETUID, NR32_GETGROUPS, NR32_GETRESUID, 2usize),
        (
            emu32(),
            NR32_GETUID32,
            NR32_GETGROUPS32,
            NR32_GETRESGID32,
            4,
        ),
        (emu64(), NR64_GETUID, NR64_GETGROUPS, NR64_GETRESUID, 4),
        (
            emu_aarch64(),
            NRA64_GETEGID,
            NRA64_GETGROUPS,
            NRA64_GETRESGID,
            4,
        ),
    ] {
        emu.maps
            .create_map("ids", DATA, 0x1000, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(syscall(&mut emu, uid, [0; 3]), u64::from(GUEST_ID));
        assert_eq!(
            syscall(&mut emu, groups, [u64::MAX, 0, 0]) as i32,
            EINVAL as i32
        );
        assert_eq!(syscall(&mut emu, groups, [0, 0, 0]), 1);
        assert_eq!(
            syscall(&mut emu, res, [0, DATA, DATA]) as i32,
            EFAULT as i32
        );
        emu.maps.write_bytes(DATA, &[0xa5; 16]);
        assert_eq!(syscall(&mut emu, res, [DATA, DATA + 4, DATA + 8]), 0);
        for offset in [0, 4, 8] {
            assert_eq!(emu.maps.read_word(DATA + offset), Some(GUEST_ID as u16));
        }
        assert_eq!(emu.maps.read_byte(DATA + 8 + width as u64), Some(0xa5));
    }
}

#[test]
fn long_mode_int80_uses_i386_numbers_arguments_and_buffer_layout() {
    const CODE: u64 = 0x1_0040_0000;
    const BUFFER: u64 = 0x500000;
    const HIGH_BITS: u64 = 0xabcd_1234_0000_0000;
    const UNKNOWN_SYSCALL: u64 = u32::MAX as u64;
    const SOCKET_ARGS: u64 = BUFFER + 16;
    let mut emu = Emu::new(Arch::X86_64);
    emu.os = OperatingSystem::Linux;
    emu.cfg.console_enabled = false;
    emu.running_script = true;
    emu.disable_ctrlc();
    for (name, base) in [("int80.code", CODE), ("int80.data", BUFFER)] {
        emu.maps
            .create_map(name, base, 0x1000, Permission::READ_WRITE_EXECUTE)
            .unwrap();
    }
    assert!(emu.maps.write_bytes(CODE, &[0xcd, 0x80]));
    assert!(emu.maps.write_dword(BUFFER, (BUFFER + 8) as u32));
    assert!(emu.maps.write_dword(BUFFER + 4, 2));
    assert!(emu.maps.write_bytes(BUFFER + 8, b"ok"));
    assert!(emu.maps.write_dword(SOCKET_ARGS, 2));
    assert!(emu.maps.write_dword(SOCKET_ARGS + 4, 1));
    let regs = emu.regs_mut();
    regs.rbx = HIGH_BITS | 1;
    regs.rcx = HIGH_BITS | BUFFER;
    regs.rdx = HIGH_BITS | 1;
    regs.rsi = HIGH_BITS;
    regs.rsp = CODE + 0x800;
    for (number, arg, expected) in [
        (NR32_WRITEV, BUFFER, 2),
        (NR32_SOCKETCALL, SOCKET_ARGS, 3),
        (UNKNOWN_SYSCALL, BUFFER, ENOSYS),
    ] {
        emu.regs_mut().rcx = HIGH_BITS | arg;
        emu.set_pc(CODE);
        emu.regs_mut().rax = HIGH_BITS | number;
        assert!(emu.step());
        assert_eq!(emu.regs().rax, expected);
        assert_eq!(emu.pc(), CODE + 2);
        assert_eq!(emu.sp(), CODE + 0x800);
        assert_eq!(emu.regs().rbx, HIGH_BITS | 1);
        assert_eq!(emu.regs().rcx, HIGH_BITS | arg);
        assert_eq!(emu.regs().rsi, HIGH_BITS);
    }
    assert_eq!(emu.emulated_stdout, b"ok");
}

#[test]
fn raw_x86_arch_prctl_respects_the_trap_abi() {
    for (arch, number) in [
        (Arch::X86, NR32_ARCH_PRCTL),
        (Arch::X86_64, NR64_ARCH_PRCTL),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        assert_eq!(syscall(&mut emu, number, [ARCH_GET_CPUID, 0, 0]), 1);
        assert_eq!(syscall(&mut emu, number, [ARCH_SET_CPUID, 0]), ENODEV);
        let expected = if arch == Arch::X86 { EINVAL } else { EFAULT };
        assert_eq!(syscall(&mut emu, number, [ARCH_GET_FS, 0, 0]), expected);
    }
}

#[test]
fn i386_thread_area_uses_the_selected_descriptor_for_sized_tls_access() {
    const DATA: u64 = 0x80000;
    const TLS: u64 = DATA + 0x100;
    let mut emu = emu32();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("thread descriptor", DATA, 0x1000, Permission::READ_WRITE)
        .unwrap();
    let invoke = |emu: &mut Emu, nr, address| syscall(emu, nr, [address]) as u32;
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
