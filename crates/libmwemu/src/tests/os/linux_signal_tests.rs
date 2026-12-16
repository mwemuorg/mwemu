use super::linux_syscall::{DATA as SIGNAL_DATA, environment, syscall};
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::serialization::Serialization;
use crate::serialization::native::NativeSnapshotV5;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::{errors::*, system::*};
use crate::tests::helpers::roundtrip_snapshot;

#[test]
fn signal_and_robust_list_state_survives_a_snapshot() {
    const DATA: u64 = 0x500000;
    const OUTPUT: u64 = DATA + 64;
    const SIGUSR1: u64 = 10;
    const MASK: u64 = 1 << (SIGUSR1 - 1);
    for (arch, mask, action, set_list, get_list) in [
        (
            Arch::X86,
            NR32_RT_SIGPROCMASK,
            NR32_RT_SIGACTION,
            NR32_SET_ROBUST_LIST,
            NR32_GET_ROBUST_LIST,
        ),
        (
            Arch::X86_64,
            NR64_RT_SIGPROCMASK,
            NR64_RT_SIGACTION,
            NR64_SET_ROBUST_LIST,
            NR64_GET_ROBUST_LIST,
        ),
        (
            Arch::Aarch64,
            NRA64_RT_SIGPROCMASK,
            NRA64_RT_SIGACTION,
            NRA64_SET_ROBUST_LIST,
            NRA64_GET_ROBUST_LIST,
        ),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("thread state", DATA, 128, Permission::READ_WRITE)
            .unwrap();
        let words = if arch == Arch::X86 { 12 } else { 24 };
        let bits = MASK | (1 << (SIGKILL - 1));
        emu.maps.write_qword(DATA, bits);
        assert_eq!(
            syscall(&mut emu, mask, [SIG_SETMASK as u64, DATA, 0, SIGSET_SIZE]),
            0
        );
        emu.maps.write_dword(DATA, DATA as u32);
        emu.maps.write_qword(DATA + words, bits);
        assert_eq!(
            syscall(&mut emu, action, [SIGUSR1, DATA, 0, SIGSET_SIZE]),
            0
        );
        assert_eq!(syscall(&mut emu, set_list, [DATA, words - 1, 0]), EINVAL);
        assert_eq!(syscall(&mut emu, set_list, [DATA, words, 0]), 0);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(syscall(&mut emu, mask, [0, 0, OUTPUT, SIGSET_SIZE]), 0);
        assert_eq!(emu.maps.read_qword(OUTPUT), Some(MASK));
        assert_eq!(
            syscall(&mut emu, action, [SIGUSR1, 0, OUTPUT, SIGSET_SIZE]),
            0
        );
        assert_eq!(emu.maps.read_dword(OUTPUT), Some(DATA as u32));
        assert_eq!(emu.maps.read_qword(OUTPUT + words), Some(MASK));
        assert_eq!(syscall(&mut emu, get_list, [0, OUTPUT, OUTPUT + 8]), 0);
        assert_eq!(emu.maps.read_dword(OUTPUT), Some(DATA as u32));
        assert_eq!(emu.maps.read_dword(OUTPUT + 8), Some(words as u32));
    }
}

const SIGNAL_OUTPUT: u64 = SIGNAL_DATA + 0x100;
const SIGNAL_STACK_SIZE: u64 = 0x4000;
const SIGNAL_ABIS: [(Arch, u64, u64, u64); 3] = [
    (Arch::X86, NR32_SIGALTSTACK, NR32_CLONE, MINSIGSTKSZ),
    (Arch::X86_64, NR64_SIGALTSTACK, NR64_CLONE, MINSIGSTKSZ),
    (
        Arch::Aarch64,
        NRA64_SIGALTSTACK,
        NRA64_CLONE,
        MINSIGSTKSZ_AARCH64,
    ),
];

fn signal_stack(arch: Arch) -> u64 {
    if arch.is_64bits() {
        0x1_0009_0000
    } else {
        0x90000
    }
}

fn write_signal_stack(emu: &mut Emu, flags: u32, size: u64) {
    let base = signal_stack(emu.cfg.arch);
    if emu.cfg.arch.is_64bits() {
        assert!(emu.maps.write_qword(SIGNAL_DATA, base));
        assert!(emu.maps.write_dword(SIGNAL_DATA + 8, flags));
        assert!(emu.maps.write_qword(SIGNAL_DATA + 16, size));
    } else {
        assert!(emu.maps.write_dword(SIGNAL_DATA, base as u32));
        assert!(emu.maps.write_dword(SIGNAL_DATA + 4, flags));
        assert!(emu.maps.write_dword(SIGNAL_DATA + 8, size as u32));
    }
}

fn assert_signal_stack(emu: &Emu, pointer: u64, flags: u32, size: u64) {
    if emu.cfg.arch.is_64bits() {
        assert_eq!(emu.maps.read_qword(SIGNAL_OUTPUT), Some(pointer));
        assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 8), Some(flags));
        assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 12), Some(0), "padding");
        assert_eq!(emu.maps.read_qword(SIGNAL_OUTPUT + 16), Some(size));
    } else {
        assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT), Some(pointer as u32));
        assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 4), Some(flags));
        assert_eq!(emu.maps.read_dword(SIGNAL_OUTPUT + 8), Some(size as u32));
    }
}

#[test]
fn sigaltstack_query_registration_and_disable() {
    for (arch, number, _, _) in SIGNAL_ABIS {
        let mut emu = environment(arch);
        assert!(
            emu.maps
                .write_byte(SIGNAL_OUTPUT + if arch.is_64bits() { 24 } else { 12 }, 0xa5)
        );
        assert_eq!(syscall(&mut emu, number, [0, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, 0, SS_DISABLE, 0);
        write_signal_stack(&mut emu, SS_AUTODISARM, SIGNAL_STACK_SIZE);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, 0, SS_DISABLE, 0);
        assert_eq!(syscall(&mut emu, number, [0, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, signal_stack(arch), SS_AUTODISARM, SIGNAL_STACK_SIZE);
        write_signal_stack(&mut emu, SS_DISABLE, 1);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, signal_stack(arch), SS_AUTODISARM, SIGNAL_STACK_SIZE);
        assert_eq!(syscall(&mut emu, number, [0, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, 0, SS_DISABLE, 0);
        assert_eq!(
            emu.maps
                .read_byte(SIGNAL_OUTPUT + if arch.is_64bits() { 24 } else { 12 }),
            Some(0xa5)
        );
    }
}

#[test]
fn sigaltstack_errors_preserve_state_except_failed_old_stack_copy() {
    for (arch, number, _, minimum) in SIGNAL_ABIS {
        let mut emu = environment(arch);
        for (flags, size, error) in [
            (SS_DISABLE | SS_ONSTACK, SIGNAL_STACK_SIZE, EINVAL),
            (0, minimum - 1, ENOMEM),
        ] {
            write_signal_stack(&mut emu, flags, size);
            assert_eq!(
                syscall(&mut emu, number, [SIGNAL_DATA, SIGNAL_OUTPUT]),
                error
            );
            assert_eq!(emu.current_thread().signal_stack.size, 0);
        }
        for pointer in [u64::MAX, SIGNAL_DATA + 0x1000 - 8] {
            assert_eq!(syscall(&mut emu, number, [pointer]), EFAULT);
            assert_eq!(emu.current_thread().signal_stack.size, 0);
        }
        write_signal_stack(&mut emu, 0, SIGNAL_STACK_SIZE);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA, u64::MAX]), EFAULT);
        assert_eq!(emu.current_thread().signal_stack.size, SIGNAL_STACK_SIZE);
        emu.set_sp(signal_stack(arch) + 8);
        assert_eq!(syscall(&mut emu, number, [0, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, signal_stack(arch), SS_ONSTACK, SIGNAL_STACK_SIZE);
        write_signal_stack(&mut emu, SS_DISABLE, 0);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA]), EPERM);
        assert_eq!(emu.current_thread().signal_stack.size, SIGNAL_STACK_SIZE);
    }
}

#[test]
fn sigaltstack_is_per_thread_and_clone_resets_shared_vm_stack() {
    for (arch, number, clone, minimum) in SIGNAL_ABIS {
        let mut emu = environment(arch);
        write_signal_stack(&mut emu, 0, SIGNAL_STACK_SIZE);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA]), 0);
        let parent = emu.current_thread().signal_stack;
        syscall(&mut emu, clone, [CLONE_VM]);
        assert_eq!(emu.threads[1].signal_stack.size, 0);
        assert_eq!(emu.current_thread().signal_stack, parent);
        syscall(&mut emu, clone, [CLONE_VM | CLONE_VFORK]);
        assert_eq!(emu.threads[2].signal_stack, parent);
        emu.current_thread_id = 1;
        assert_eq!(syscall(&mut emu, number, [0, SIGNAL_OUTPUT]), 0);
        assert_signal_stack(&emu, 0, SS_DISABLE, 0);
        write_signal_stack(&mut emu, SS_AUTODISARM, minimum);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA]), 0);
        assert_eq!(emu.threads[0].signal_stack, parent);
    }
}

#[test]
fn sigaltstack_survives_thread_snapshot() {
    for (arch, number, _, _) in SIGNAL_ABIS {
        let mut emu = environment(arch);
        write_signal_stack(&mut emu, SS_AUTODISARM, SIGNAL_STACK_SIZE);
        assert_eq!(syscall(&mut emu, number, [SIGNAL_DATA]), 0);
        let restored = roundtrip_snapshot(&emu);
        assert_eq!(
            restored.current_thread().signal_stack,
            emu.current_thread().signal_stack
        );
        let mut legacy = b"MWEMU\0\x05\0".to_vec();
        legacy.extend(bitcode::serialize(&NativeSnapshotV5::from(&emu)).unwrap());
        let restored = Serialization::deserialize(&legacy).expect("restore test snapshot");
        assert_eq!(restored.current_thread().signal_stack.size, 0);
    }
}
