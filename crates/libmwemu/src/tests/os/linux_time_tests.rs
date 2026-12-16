use std::time::Duration;

use super::linux_syscall::{DATA, environment, syscall};
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EFAULT, EINVAL};
use crate::syscall::linux::constants::syscalls::*;
use crate::tests::helpers;
use crate::{emu_aarch64, emu32, emu64};

#[test]
fn nanosleep_advances_linux_realtime_and_monotonic_clocks_by_the_same_interval() {
    const DATA: u64 = 0x500000;
    const STAMP: u64 = DATA + 32;
    const NANOS: u64 = 987_654;
    for (mut emu, sleep, clock) in [
        (emu32(), NR32_NANOSLEEP, NR32_CLOCK_GETTIME64),
        (emu64(), NR64_NANOSLEEP, NR64_CLOCK_GETTIME),
        (emu_aarch64(), NRA64_NANOSLEEP, NRA64_CLOCK_GETTIME),
    ] {
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("timespec", DATA, 4096, Permission::READ_WRITE)
            .unwrap();
        let clock_pair = |emu: &mut Emu, id| {
            assert_eq!(syscall(emu, clock, [id, STAMP, 0]), 0);
            (
                emu.maps.read_qword(STAMP).unwrap(),
                emu.maps.read_qword(STAMP + 8).unwrap(),
            )
        };
        let (epoch, fraction) = clock_pair(&mut emu, 0);
        assert_eq!(fraction, 0);
        assert_eq!(clock_pair(&mut emu, 1), (0, 0));
        assert_eq!(syscall(&mut emu, sleep, [0, 0, 0]), EFAULT);
        let write_interval = |emu: &mut Emu, nanos: u64| {
            if emu.cfg.arch == Arch::X86 {
                emu.maps.write_dword(DATA, 2);
                emu.maps.write_dword(DATA + 4, nanos as u32);
            } else {
                emu.maps.write_qword(DATA, 2);
                emu.maps.write_qword(DATA + 8, nanos);
            }
        };
        write_interval(&mut emu, 1_000_000_000);
        assert_eq!(syscall(&mut emu, sleep, [DATA, 0, 0]), EINVAL);
        write_interval(&mut emu, NANOS);
        assert_eq!(syscall(&mut emu, sleep, [DATA, 0, 0]), 0);
        assert_eq!(clock_pair(&mut emu, 1), (2, NANOS));
        assert_eq!(clock_pair(&mut emu, 0), (epoch + 2, NANOS));
    }
}

#[test]
fn raw_linux_clocks_validate_the_full_timespec_on_each_abi() {
    const DATA: u64 = 0x500000;
    const SIZE: u64 = 4096;
    helpers::setup();
    for (arch, number, width) in [
        (Arch::X86, NR32_CLOCK_GETTIME, 8),
        (Arch::X86, NR32_CLOCK_GETTIME64, 16),
        (Arch::X86_64, NR64_CLOCK_GETTIME, 16),
        (Arch::Aarch64, NRA64_CLOCK_GETTIME, 16),
    ] {
        let mut emu = match arch {
            Arch::X86 => emu32(),
            Arch::X86_64 => emu64(),
            Arch::Aarch64 => emu_aarch64(),
        };
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("clock.test", DATA, SIZE, Permission::READ_WRITE)
            .unwrap();
        for (id, ptr, status) in [
            (1, DATA, 0),
            (u32::MAX as u64, DATA, EINVAL),
            (1, DATA + SIZE - 4, EFAULT),
            (1, 0, EFAULT),
        ] {
            emu.maps.fill_range(DATA, 0xcc, SIZE as usize);
            let result = syscall(&mut emu, number, [id, ptr, 0]);
            assert_eq!(result, status, "{arch:?} {number}");
            if status == 0 {
                let nanos = if width == 8 {
                    emu.maps.read_dword(DATA + 4).map(u64::from)
                } else {
                    emu.maps.read_qword(DATA + 8)
                };
                assert!(nanos.is_some_and(|n| n < 1_000_000_000));
                assert_eq!(emu.maps.read_byte(DATA + width), Some(0xcc));
            } else {
                assert_eq!(emu.maps.read_dword(DATA), Some(0xcccc_cccc));
                assert_eq!(emu.maps.read_dword(DATA + SIZE - 4), Some(0xcccc_cccc));
            }
        }
    }
}

#[test]
fn i386_gettimeofday_writes_two_guest_words() {
    const TIMEVAL: u64 = 0x70000;
    const CANARY: u32 = 0x01234567;
    let mut emu = emu32();
    emu.maps
        .create_map("timeval", TIMEVAL, 12, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_dword(TIMEVAL + 8, CANARY);
    assert_eq!(syscall(&mut emu, NR32_GETTIMEOFDAY, [TIMEVAL, 0]), 0);
    assert!(emu.maps.read_dword(TIMEVAL).unwrap() > 0);
    assert!(emu.maps.read_dword(TIMEVAL + 4).unwrap() < 1_000_000);
    assert_eq!(emu.maps.read_dword(TIMEVAL + 8), Some(CANARY));
}

#[test]
fn clock_nanosleep_handles_absolute_and_relative_deadlines() {
    const REALTIME: u64 = 0;
    const MONOTONIC: u64 = 1;
    const TIMER_ABSTIME: u64 = 1;
    const REQUEST: u64 = DATA;
    const REMAINING: u64 = REQUEST + 32;
    for (arch, number, width) in [
        (Arch::X86, NR32_CLOCK_NANOSLEEP, 4),
        (Arch::X86, NR32_CLOCK_NANOSLEEP_TIME64, 8),
        (Arch::X86_64, NR64_CLOCK_NANOSLEEP, 8),
        (Arch::Aarch64, NRA64_CLOCK_NANOSLEEP, 8),
    ] {
        let mut emu = environment(arch);
        let epoch = emu.guest_unix_time();
        let write = |emu: &mut Emu, seconds: u64, nanos: u32| {
            emu.maps.write_qword(REQUEST, seconds);
            emu.maps.write_dword(REQUEST + width, nanos);
        };
        let sleep =
            |emu: &mut Emu, clock, flags| syscall(emu, number, [clock, flags, REQUEST, REMAINING]);
        emu.maps.write_qword(REMAINING, u64::MAX);
        write(&mut emu, 1, 1_000_000_000);
        assert_eq!(sleep(&mut emu, MONOTONIC, 0), EINVAL);
        write(&mut emu, 1, 123);
        assert_eq!(sleep(&mut emu, u32::MAX as u64, 0), EINVAL);
        assert_eq!(
            syscall(&mut emu, number, [MONOTONIC, 0, REQUEST + 4096 - width, 0]),
            EFAULT
        );
        assert_eq!(emu.guest_elapsed(), Duration::ZERO);
        assert_eq!(sleep(&mut emu, MONOTONIC, 0), 0);
        assert_eq!(emu.guest_elapsed(), Duration::new(1, 123));
        write(&mut emu, 3, 0);
        assert_eq!(sleep(&mut emu, MONOTONIC, TIMER_ABSTIME), 0);
        assert_eq!(emu.guest_elapsed(), Duration::from_secs(3));
        for offset in [2, 5] {
            write(&mut emu, epoch.as_secs() + offset, 0);
            assert_eq!(sleep(&mut emu, REALTIME, TIMER_ABSTIME), 0);
            assert_eq!(emu.guest_elapsed(), Duration::from_secs(offset.max(3)));
        }
        assert_eq!(emu.maps.read_qword(REMAINING), Some(u64::MAX));
    }
}
