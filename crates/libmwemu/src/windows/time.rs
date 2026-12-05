use std::time::Duration;

use crate::emu::Emu;
use crate::windows::constants::time::{NANOSECONDS_PER_FILETIME_TICK, UNIX_EPOCH_AS_FILETIME};

pub(crate) fn guest_file_time(emu: &Emu) -> u64 {
    UNIX_EPOCH_AS_FILETIME.saturating_add(filetime_ticks(emu.guest_unix_time()))
}

pub(crate) fn filetime_ticks(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos() / NANOSECONDS_PER_FILETIME_TICK as u128).unwrap_or(u64::MAX)
}

pub(crate) fn performance_count(emu: &Emu) -> u64 {
    filetime_ticks(emu.guest_elapsed())
}
