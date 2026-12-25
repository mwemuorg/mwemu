use std::time::Duration;

use super::Emu;
use crate::windows::kuser_shared::update_shared_time;

// All guest platforms start at 2024-01-01 00:00:00 UTC.
const BOOT_TIME: Duration = Duration::from_secs(1_704_067_200);
const NANOS_PER_MILLI: u32 = 1_000_000;

impl Emu {
    pub(crate) const GUEST_COUNTER_HZ: u64 = 1_000_000_000;

    pub(crate) fn guest_counter(&self) -> u64 {
        // The modeled hardware counter wraps at 64 bits.
        self.guest_elapsed().as_nanos() as u64
    }

    /// Monotonic time elapsed in the guest, including emulated work and waits.
    pub fn guest_elapsed(&self) -> Duration {
        Duration::from_millis(self.tick as u64) + Duration::from_nanos(self.submillis_ns as u64)
    }

    pub(crate) fn guest_unix_time(&self) -> Duration {
        BOOT_TIME + self.guest_elapsed()
    }

    #[inline]
    pub(crate) fn advance_guest_time(&mut self, duration: Duration) {
        let previous_tick = self.tick;
        let nanos = self.submillis_ns + duration.subsec_nanos() % NANOS_PER_MILLI;
        let millis = duration.as_millis() + u128::from(nanos / NANOS_PER_MILLI);
        if millis <= (usize::MAX - self.tick) as u128 {
            self.tick += millis as usize;
            self.submillis_ns = nanos % NANOS_PER_MILLI;
        } else {
            self.tick = usize::MAX;
            self.submillis_ns = NANOS_PER_MILLI - 1;
        }
        if self.tick != previous_tick && self.os.is_windows() {
            update_shared_time(self);
        }
    }

    pub(crate) fn advance_to_guest_tick(&mut self, deadline: usize) {
        if deadline > self.tick {
            self.advance_guest_time(Duration::from_millis(deadline as u64) - self.guest_elapsed());
        }
    }

    // One virtual microsecond per instruction or REP iteration, independent of host speed.
    #[inline]
    pub(crate) fn instruction_duration(count: u64) -> Duration {
        Duration::from_micros(count)
    }

    #[inline]
    pub(crate) fn account_guest_instructions(&mut self, count: u64) {
        self.advance_guest_time(Self::instruction_duration(count));
    }

    pub(crate) fn sleep_guest_thread(&mut self, duration: Duration) {
        if self.cfg.enable_threading && self.threads.len() > 1 {
            let deadline = self.guest_elapsed().saturating_add(duration);
            let millis = deadline.as_nanos().div_ceil(NANOS_PER_MILLI as u128);
            self.current_thread_mut().wake_tick = usize::try_from(millis).unwrap_or(usize::MAX);
        } else {
            self.advance_guest_time(duration);
        }
    }
}
