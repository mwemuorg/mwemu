use super::assert_aarch64_arch;
use ahash::AHashMap;
use std::hint::cold_path;
use std::sync::atomic;

use crate::debug::console::Console;
use crate::emu::Emu;
use crate::emu::console::BreakpointAction;
use crate::err::MwemuError;

impl Emu {
    /// AArch64 multi-threaded scheduler loop. Uses `pc()` (which reads the
    /// AArch64 PC) and `regs_aarch64()` rather than the x86 register accessors,
    /// fixing the prior failure that called `regs().rip` on AArch64 threads.
    /// Retains the same scheduler, breakpoint, limit, console, `run_until_ret`,
    /// and termination behavior as the x86 path. Panics if the configured
    /// architecture is not AArch64.
    pub fn run_multi_threaded_aarch64(&mut self, end_addr: Option<u64>) -> Result<u64, MwemuError> {
        self.run_multi_threaded_aarch64_with_visits(end_addr, AHashMap::new())
    }

    pub(super) fn run_multi_threaded_aarch64_with_visits(
        &mut self,
        end_addr: Option<u64>,
        mut looped: AHashMap<u64, u64>,
    ) -> Result<u64, MwemuError> {
        self.run_scheduled_aarch64(end_addr, &mut looped, None)
    }

    #[allow(deprecated)]
    pub(super) fn run_scheduled_aarch64(
        &mut self,
        end_addr: Option<u64>,
        looped: &mut AHashMap<u64, u64>,
        resume_thread: Option<usize>,
    ) -> Result<u64, MwemuError> {
        assert_aarch64_arch(self, "run_multi_threaded_aarch64");

        self.check_execution_stop()?;
        if self.process_terminated {
            return Err(MwemuError::new("process terminated (NtTerminateProcess)"));
        }

        self.is_running.store(1, atomic::Ordering::Relaxed);
        self.install_ctrlc_handler_if_enabled();

        let mut prev_addr: u64 = 0;
        let mut repeat_counter: u32 = 0;

        loop {
            while self.is_running.load(atomic::Ordering::Relaxed) == 1 {
                if !self.select_runnable_thread() {
                    self.check_execution_stop()?;
                    return Err(MwemuError::new("all emulated threads blocked or suspended"));
                }
                if resume_thread == Some(self.current_thread_id) {
                    return Ok(self.pc());
                }
                if self.deliver_macos_alarm() {
                    continue;
                }
                let pc = self.regs_aarch64().pc;

                if self.maps.get_mem_by_addr(pc).is_none() {
                    log::trace!("redirecting code flow to non mapped address 0x{:x}", pc);
                    Console::spawn_console(self);
                    return Err(MwemuError::new("cannot read program counter"));
                }

                if let Some(limit_pc) = self.reached_outer_run_limit(pc, end_addr) {
                    cold_path();
                    return Ok(limit_pc);
                }

                match self.check_execution_breakpoint(pc) {
                    BreakpointAction::Execute => {}
                    BreakpointAction::Pause => return Ok(self.pc()),
                    BreakpointAction::Refetch => continue,
                }

                let loop_hit = self.observe_loop_progress(
                    pc,
                    &mut prev_addr,
                    &mut repeat_counter,
                    looped,
                    "infinite loop found",
                )?;
                if loop_hit {
                    return Ok(self.pc());
                }

                let step_ok = self.traced_step(Self::step_scheduled_thread);
                self.check_execution_stop()?;

                self.instruction_count = self.instruction_count.saturating_add(1);

                if let Some(limit_pc) = self.check_runtime_limits(self.regs_aarch64().pc) {
                    return Ok(limit_pc);
                }

                self.update_verbose_at();
                self.update_verbose_range();

                if self.is_running.load(atomic::Ordering::Relaxed) == 0 {
                    return Ok(self.regs_aarch64().pc);
                }

                if self.cfg.entropy && self.instruction_count.is_multiple_of(10000) {
                    self.update_entropy();
                }

                if self.cfg.inspect {
                    self.trace_memory_inspection();
                }

                if !step_ok {
                    if self.cfg.exit_position != 0 && self.pos == self.cfg.exit_position {
                        return Ok(self.regs_aarch64().pc);
                    }
                    let any_runnable = self.threads.iter().any(|t| t.is_runnable(self.tick));
                    if !any_runnable {
                        return Err(MwemuError::new("all emulated threads blocked or suspended"));
                    }
                    if self.cfg.console_enabled {
                        Console::spawn_console(self);
                    } else if self.running_script {
                        return Ok(self.regs_aarch64().pc);
                    } else {
                        return Err(MwemuError::new(&format!(
                            "emulation error at pos = {} pc = 0x{:x}",
                            self.pos,
                            self.regs_aarch64().pc
                        )));
                    }
                }

                if self.run_until_ret
                    && self
                        .last_decoded
                        .map(|decoded| decoded.is_return())
                        .unwrap_or(false)
                {
                    return Ok(self.pc());
                }

                if self.force_break {
                    self.force_break = false;
                    break;
                }

                if self.is_api_run && self.is_break_on_api {
                    self.is_api_run = false;
                    break;
                }
            }

            self.check_execution_stop()?;
            if self.is_break_on_api {
                return Ok(0);
            }

            if self.process_terminated {
                return Ok(self.pc());
            }
            self.is_running.store(1, atomic::Ordering::Relaxed);
            Console::spawn_console(self);
        }
    }
}
