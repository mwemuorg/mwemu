use std::time::Duration;

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EFAULT, EINVAL, EOPNOTSUPP, EOVERFLOW};
use crate::syscall::linux::process;

const CLOCK_REALTIME: u32 = 0;
const CLOCK_MONOTONIC: u32 = 1;
const CLOCK_PROCESS_CPUTIME_ID: u32 = 2;
const CLOCK_THREAD_CPUTIME_ID: u32 = 3;
const CLOCK_MONOTONIC_RAW: u32 = 4;
const CLOCK_REALTIME_COARSE: u32 = 5;
const CLOCK_MONOTONIC_COARSE: u32 = 6;
const CLOCK_BOOTTIME: u32 = 7;

pub(super) enum Timespec {
    Time32,
    Time64,
}

impl Timespec {
    pub(super) fn native(arch: Arch) -> Self {
        if arch == Arch::X86 {
            Self::Time32
        } else {
            Self::Time64
        }
    }

    fn read(self, emu: &Emu, call: LinuxSyscall, request: u64) -> Result<Duration, u64> {
        let size = match self {
            Self::Time32 => 8,
            Self::Time64 => 16,
        };
        if !call.accessible(emu, request, size, Permission::READ) {
            return Err(EFAULT);
        }
        let (seconds, nanos) = match self {
            Self::Time32 => (
                emu.maps.read_dword(request).ok_or(EFAULT)? as i32 as i64,
                emu.maps.read_dword(request + 4).ok_or(EFAULT)? as i32 as i64,
            ),
            Self::Time64 => (
                emu.maps.read_qword(request).ok_or(EFAULT)? as i64,
                emu.maps.read_qword(request + 8).ok_or(EFAULT)? as i64,
            ),
        };
        if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
            return Err(EINVAL);
        }
        Ok(Duration::new(seconds as u64, nanos as u32))
    }
}

pub(super) fn nanosleep(emu: &mut Emu, call: LinuxSyscall) {
    let [request, ..] = call.args(emu);
    let duration = Timespec::native(call.arch).read(emu, call, request);
    sleep(emu, call, duration);
}

pub(super) fn clock_nanosleep(emu: &mut Emu, call: LinuxSyscall, layout: Timespec) {
    const TIMER_ABSTIME: u32 = 1;
    let [clock, flags, request, ..] = call.args(emu);
    let clock = clock as u32;
    let duration = layout.read(emu, call, request).and_then(|value| {
        match clock {
            CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_BOOTTIME => {}
            CLOCK_PROCESS_CPUTIME_ID
            | CLOCK_MONOTONIC_RAW
            | CLOCK_REALTIME_COARSE
            | CLOCK_MONOTONIC_COARSE => return Err(EOPNOTSUPP),
            _ => return Err(EINVAL),
        }
        if flags as u32 & TIMER_ABSTIME != 0 {
            Ok(value.saturating_sub(stamp(emu, clock)?))
        } else {
            Ok(value)
        }
    });
    sleep(emu, call, duration);
}

fn sleep(emu: &mut Emu, call: LinuxSyscall, request: Result<Duration, u64>) {
    let duration = match request {
        Ok(d) => d,
        Err(errno) => {
            call.set_return(emu, errno);
            return;
        }
    };
    if !duration.is_zero() && emu.processes.in_child() {
        let Some(next_pc) = process::next_instruction(emu) else {
            call.set_return(emu, EFAULT);
            return;
        };
        emu.set_pc(next_pc);
    }
    call.set_return(emu, 0);
    if !duration.is_zero() {
        emu.sleep_linux_process(duration);
    }
}

fn stamp(emu: &Emu, id: u32) -> Result<Duration, u64> {
    match id {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => Ok(emu.guest_unix_time()),
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_COARSE | CLOCK_MONOTONIC_RAW | CLOCK_BOOTTIME => {
            Ok(emu.guest_elapsed())
        }
        CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => Err(EOPNOTSUPP),
        _ => Err(EINVAL),
    }
}

fn write_pair(
    emu: &mut Emu,
    addr: u64,
    seconds: u64,
    fraction: u32,
    layout: Timespec,
) -> Result<(), u64> {
    let written = match layout {
        Timespec::Time32 => {
            let seconds = i32::try_from(seconds).map_err(|_| EOVERFLOW)?;
            let mut data = [0; 8];
            data[..4].copy_from_slice(&seconds.to_le_bytes());
            data[4..].copy_from_slice(&fraction.to_le_bytes());
            emu.maps.validate_write_range(addr, 8) && emu.maps.write_bytes(addr, &data)
        }
        Timespec::Time64 => {
            let mut data = [0; 16];
            data[..8].copy_from_slice(&seconds.to_le_bytes());
            data[8..].copy_from_slice(&u64::from(fraction).to_le_bytes());
            emu.maps.validate_write_range(addr, 16) && emu.maps.write_bytes(addr, &data)
        }
    };
    if written { Ok(()) } else { Err(EFAULT) }
}

pub(super) fn clock_gettime(emu: &mut Emu, call: LinuxSyscall, layout: Timespec) {
    let [id, address, ..] = call.args(emu);
    let result = stamp(emu, id as u32)
        .and_then(|t| write_pair(emu, address, t.as_secs(), t.subsec_nanos(), layout));
    log::trace!(
        "{} syscall clock_gettime({id}, {address:#x}): {result:?}",
        emu.pos
    );
    call.set_status(emu, result);
}

pub(super) fn gettimeofday(emu: &mut Emu, call: LinuxSyscall, layout: Timespec) {
    let [tv, tz, ..] = call.args(emu);
    let t = emu.guest_unix_time();
    let mut value = if tv == 0 {
        Ok(())
    } else {
        write_pair(emu, tv, t.as_secs(), t.subsec_micros(), layout)
    };
    if value.is_ok()
        && tz != 0
        && !(emu.maps.validate_write_range(tz, 8) && emu.maps.write_qword(tz, 0))
    {
        value = Err(EFAULT);
    }
    log::trace!(
        "{} syscall gettimeofday({tv:#x}, {tz:#x}): {value:?}",
        emu.pos
    );
    call.set_status(emu, value);
}

pub(super) fn clock_getres(emu: &mut Emu, call: LinuxSyscall, layout: Timespec) {
    let [id, address, ..] = call.args(emu);
    let result = stamp(emu, id as u32).and_then(|_| {
        if address == 0 {
            return Ok(());
        }
        let resolution = match id as u32 {
            CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => 1_000_000,
            _ => 1,
        };
        write_pair(emu, address, 0, resolution, layout)
    });
    call.set_status(emu, result);
}

pub(super) fn time(emu: &mut Emu, call: LinuxSyscall) {
    let [ptr, ..] = call.args(emu);
    let seconds = emu.guest_unix_time().as_secs();
    let result = if call.arch == Arch::X86 && seconds > i32::MAX as u64 {
        EOVERFLOW
    } else if ptr == 0 || call.write_word(emu, ptr, seconds) {
        seconds
    } else {
        EFAULT
    };
    call.set_return(emu, result);
}
