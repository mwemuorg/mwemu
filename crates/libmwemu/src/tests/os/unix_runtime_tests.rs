use itertools::iproduct;

use super::linux_syscall::{Operation, syscall};
use crate::api::{linux, macos};
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::tests::helpers::{self, roundtrip_snapshot};
use crate::threading::context::ThreadContext;
use crate::threading::scheduler::ThreadScheduler;
use crate::{emu_aarch64, emu32, emu64};

fn errno_pointer(emu: &mut Emu) -> u64 {
    if emu.os == OperatingSystem::MacOS {
        macos::gateway(emu.pc(), "libSystem.B.dylib", "___error", emu);
    } else {
        linux::gateway(emu.pc(), "libc.so.6", "__errno_location", emu);
    }
    if emu.cfg.arch.is_aarch64() {
        emu.regs_aarch64().x[0]
    } else {
        emu.regs().rax
    }
}

#[test]
fn errno_storage_is_stable_per_thread_and_survives_snapshots() {
    helpers::setup();
    for (os, arm) in iproduct!(
        [OperatingSystem::Linux, OperatingSystem::MacOS],
        [false, true]
    ) {
        let mut emu = if arm { emu_aarch64() } else { emu64() };
        emu.os = os;
        let parent = errno_pointer(&mut emu);
        assert_ne!(parent, 0);
        assert_eq!(emu.maps.read_dword(parent), Some(0));
        assert!(emu.maps.write_dword(parent, 17));
        let maps = emu.maps.maps.len();
        assert_eq!(errno_pointer(&mut emu), parent);
        assert_eq!(emu.maps.maps.len(), maps);
        assert_eq!(emu.maps.read_dword(parent), Some(17));
        emu.threads.push(ThreadContext::new(2, emu.cfg.arch));
        assert!(ThreadScheduler::switch_to_thread(&mut emu, 1));
        let child = errno_pointer(&mut emu);
        assert_ne!(parent, child);
        assert_eq!(emu.maps.read_dword(child), Some(0));
        assert!(emu.maps.write_dword(child, 34));
        emu = roundtrip_snapshot(&emu);
        for (thread, address, value) in [(0, parent, 17), (1, child, 34)] {
            assert!(ThreadScheduler::switch_to_thread(&mut emu, thread));
            assert_eq!(errno_pointer(&mut emu), address);
            assert_eq!(emu.maps.read_dword(address), Some(value));
        }
        let mut separate = if arm { emu_aarch64() } else { emu64() };
        separate.os = os;
        let address = errno_pointer(&mut separate);
        assert_eq!(separate.maps.read_dword(address), Some(0));
    }
}

fn linux_identity(emu: &mut Emu, operation: Operation, address: u64) -> u64 {
    syscall(emu, operation.number(emu.cfg.arch), [address])
}

fn unix_export(emu: &mut Emu, name: &str) -> u64 {
    if emu.os == OperatingSystem::MacOS {
        macos::gateway(emu.pc(), "libSystem.B.dylib", &format!("_{name}"), emu);
    } else {
        linux::gateway(emu.pc(), "libc.so.6", name, emu);
    }
    if emu.cfg.arch.is_aarch64() {
        emu.regs_aarch64().x[0]
    } else {
        emu.regs().rax
    }
}

#[test]
fn unix_process_identity_tracks_fork_and_parent_restoration() {
    helpers::setup();
    for (os, arm) in iproduct!(
        [OperatingSystem::Linux, OperatingSystem::MacOS],
        [false, true]
    ) {
        let mut emu = if arm { emu_aarch64() } else { emu64() };
        emu.os = os;
        let parent = emu.processes.pid;
        let grandparent = emu.processes.ppid;
        assert_eq!(unix_export(&mut emu, "getpid"), parent);
        assert_eq!(unix_export(&mut emu, "getppid"), grandparent);
        let child = emu.fork_begin().unwrap();
        assert_ne!(child, parent);
        assert_eq!(unix_export(&mut emu, "getpid"), child);
        assert_eq!(unix_export(&mut emu, "getppid"), parent);
        assert_eq!(emu.process_exit(0), Some(child));
        assert_eq!(unix_export(&mut emu, "getpid"), parent);
        assert_eq!(unix_export(&mut emu, "getppid"), grandparent);
    }
}

#[test]
fn linux_identity_matches_process_threads_and_clear_tid_registration() {
    helpers::setup();
    const SECONDARY_TID: u64 = 0x1001;
    const TID_ADDRESS: u64 = 0x80000;
    for arch in [Arch::X86, Arch::X86_64, Arch::Aarch64] {
        let mut emu = match arch {
            Arch::X86 => emu32(),
            Arch::X86_64 => emu64(),
            Arch::Aarch64 => emu_aarch64(),
        };
        emu.os = OperatingSystem::Linux;
        let pid = emu.processes.pid;
        let ppid = emu.processes.ppid;
        emu.maps
            .create_map("identity", TID_ADDRESS, 4, Permission::READ_WRITE)
            .unwrap();
        assert!(emu.maps.write_dword(TID_ADDRESS, 0xfeed_beef));
        emu.threads.push(ThreadContext::new(SECONDARY_TID, arch));
        for (thread, tid) in [(0, pid), (1, SECONDARY_TID)] {
            assert!(ThreadScheduler::switch_to_thread(&mut emu, thread));
            for (operation, expected) in [
                (Operation::GetPid, pid),
                (Operation::GetPpid, ppid),
                (Operation::GetTid, tid),
            ] {
                assert_eq!(
                    linux_identity(&mut emu, operation, 0),
                    expected,
                    "{arch:?}: {operation:?}"
                );
            }
            if arch != Arch::X86 {
                assert_eq!(unix_export(&mut emu, "getpid"), pid);
                assert_eq!(unix_export(&mut emu, "gettid"), tid);
            }
            for address in [TID_ADDRESS, 0, TID_ADDRESS + 4] {
                assert_eq!(
                    linux_identity(&mut emu, Operation::SetTidAddress, address),
                    tid
                );
                assert_eq!(emu.threads[thread].clear_child_tid, address);
                assert_eq!(emu.maps.read_dword(TID_ADDRESS), Some(0xfeed_beef));
            }
        }
        let child = emu.fork_begin().unwrap();
        assert_eq!(linux_identity(&mut emu, Operation::GetPid, 0), child);
        assert_eq!(linux_identity(&mut emu, Operation::GetTid, 0), child);
        assert_eq!(linux_identity(&mut emu, Operation::GetPpid, 0), pid);
        assert_eq!(emu.process_exit(0), Some(child));
        assert_eq!(
            linux_identity(&mut emu, Operation::GetTid, 0),
            SECONDARY_TID
        );
    }
}

#[test]
fn integer_conversions_preserve_range_end_pointer_and_thread_errno() {
    helpers::setup();
    for (os, arm) in iproduct!(
        [OperatingSystem::Linux, OperatingSystem::MacOS],
        [false, true]
    ) {
        let mut emu = if arm { emu_aarch64() } else { emu64() };
        emu.os = os;
        let input = emu.maps.alloc(512).unwrap();
        emu.maps
            .create_map("conversion", input, 512, Permission::READ_WRITE)
            .unwrap();
        let end = input + 256;
        let errno = errno_pointer(&mut emu);
        let marker = 17;
        for (symbol, text, base, result, consumed, expected_errno) in [
            ("strtol", "  -0x1Fz", 0, (-31_i64) as u64, Some(7), marker),
            ("strtoul", "0755", 0, 0o755, Some(4), marker),
            ("strtoll", "0xz", 16, 0, Some(1), marker),
            (
                "strtoll",
                "-9223372036854775808",
                10,
                i64::MIN as u64,
                Some(20),
                marker,
            ),
            (
                "strtol",
                "-9223372036854775809x",
                10,
                i64::MIN as u64,
                Some(20),
                34,
            ),
            (
                "strtoimax",
                "9223372036854775808!",
                10,
                i64::MAX as u64,
                Some(19),
                34,
            ),
            (
                "strtoumax",
                "18446744073709551615",
                10,
                u64::MAX,
                Some(20),
                marker,
            ),
            (
                "strtoull",
                "-18446744073709551616",
                10,
                u64::MAX,
                Some(21),
                34,
            ),
            ("strtoul", "-2", 10, u64::MAX - 1, Some(2), marker),
            (
                "strtol",
                "bad",
                10,
                0,
                Some(0),
                if os == OperatingSystem::MacOS {
                    22
                } else {
                    marker
                },
            ),
            (
                "strtol",
                "42",
                1,
                0,
                if os == OperatingSystem::MacOS {
                    Some(0)
                } else {
                    None
                },
                22,
            ),
            ("atoi", "42xyz", 10, 42, None, marker),
        ] {
            emu.maps.write_string(input, text);
            emu.maps.write_qword(end, u64::MAX);
            emu.maps.write_dword(errno, marker);
            if arm {
                emu.regs_aarch64_mut().x[..3].copy_from_slice(&[input, end, base]);
            } else {
                let regs = emu.regs_mut();
                regs.rdi = input;
                regs.rsi = end;
                regs.rdx = base;
            }
            assert_eq!(
                unix_export(&mut emu, symbol),
                result,
                "{os:?} {symbol}({text})"
            );
            assert_eq!(
                emu.maps.read_qword(end),
                Some(consumed.map_or(u64::MAX, |n| input + n))
            );
            assert_eq!(emu.maps.read_dword(errno), Some(expected_errno));
        }
    }
}

#[test]
fn libc_page_queries_and_unknown_names_use_the_guest_profile() {
    helpers::setup();
    for (os, arm) in iproduct!(
        [OperatingSystem::Linux, OperatingSystem::MacOS],
        [false, true]
    ) {
        let mut emu = if arm { emu_aarch64() } else { emu64() };
        emu.os = os;
        let errno = errno_pointer(&mut emu);
        assert_eq!(unix_export(&mut emu, "getpagesize"), PAGE_SIZE);
        for (query, value, error) in [
            (if os.is_linux() { 30 } else { 29 }, PAGE_SIZE, 7),
            (u64::MAX, u64::MAX, 22),
        ] {
            assert!(emu.maps.write_dword(errno, 7));
            if arm {
                emu.regs_aarch64_mut().x[0] = query;
            } else {
                emu.regs_mut().rdi = query;
            }
            assert_eq!(unix_export(&mut emu, "sysconf"), value);
            assert_eq!(emu.maps.read_dword(errno), Some(error));
        }
    }
}

#[test]
fn errno_allocation_failure_stops_the_call_instead_of_returning_null() {
    helpers::setup();
    for os in [OperatingSystem::Linux, OperatingSystem::MacOS] {
        let mut emu = emu64();
        emu.os = os;
        let used = emu.maps.backing_bytes_used();
        emu.maps.set_guest_memory_limit(Some(used + 1)).unwrap();
        emu.regs_mut().rax = 42;
        let result = errno_pointer(&mut emu);
        assert!(emu.unix_api.stopped(), "{os:?}");
        assert_eq!(result, 42);
        assert_eq!(emu.maps.backing_bytes_used(), used);
    }
}
