use std::sync::{Arc, atomic};
use std::{hint, mem};

use ahash::AHashMap;

use super::Emu;
use crate::emu::emu_context::set_mem_trace;
use crate::emu::trace::InstructionTrace;
use crate::err::MwemuError;

impl Emu {
    #[inline]
    pub(super) fn callback_needs_scheduler(&self) -> bool {
        if self.call_depth == 0 || !self.os.is_windows() {
            return false;
        }
        let thread = self.current_thread();
        // RtlEnterCriticalSection queues its caller on the lock, outside the wait API.
        thread.windows.pending_wait.is_some() || thread.blocked_on_cs.is_some()
    }

    /// Run peers until the scheduler wakes the owner of the synchronous call.
    /// A peer returning to the same address must not complete the owner's call.
    pub(super) fn run_callback_peers(
        &mut self,
        schedule: impl FnOnce(&mut Self, usize) -> Result<u64, MwemuError>,
    ) -> Result<(), MwemuError> {
        let owner = self.current_thread_id;
        let sentinel = self.host_call_return.take();
        let result = schedule(self, owner);
        self.host_call_return = sentinel;
        let resumed =
            self.current_thread_id == owner && self.current_thread().is_runnable(self.tick);
        self.current_thread_id = owner;
        result?;
        if !resumed {
            return Err(MwemuError::new(
                "execution stopped while a callback was waiting",
            ));
        }
        self.reset_active_instruction_cache();
        Ok(())
    }

    /// Bound host recursion from callbacks and loader entry points.
    pub(crate) fn check_host_call(&self) -> Result<(), MwemuError> {
        const MAX_CALL_DEPTH: u32 = 32;
        self.check_execution_stop()?;
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(MwemuError::new("call depth limit reached"));
        }
        Ok(())
    }

    /// Keep a nested run independent of the caller's pending branch. A limit or
    /// stop inside the callee must not turn its result register into a return value.
    pub(crate) fn run_host_call(&mut self, ret_addr: u64) -> Result<(), MwemuError> {
        let force_reload = mem::take(&mut self.force_reload);
        let force_break = mem::take(&mut self.force_break);
        let previous_return = self.host_call_return.replace(ret_addr);
        self.call_depth += 1;
        let result = self.run(Some(ret_addr));
        self.call_depth -= 1;
        self.force_reload = force_reload;
        self.force_break = force_break;
        self.host_call_return = previous_return;

        let pc = result?;
        self.check_execution_stop()?;
        if self.process_terminated
            || self.is_running.load(atomic::Ordering::Relaxed) == 0
            || pc != ret_addr
            || self.pc() != ret_addr
        {
            return Err(MwemuError::new(&format!(
                "host call stopped at 0x{pc:x} before completing return to 0x{ret_addr:x}"
            )));
        }
        Ok(())
    }

    /// Report a guest backing allocation refused during the current operation.
    pub fn check_guest_memory_limit(&self) -> Result<(), MwemuError> {
        match self.maps.guest_memory_limit_exceeded() {
            Some(stop) => Err(stop.into()),
            None => Ok(()),
        }
    }

    pub(crate) fn check_execution_stop(&self) -> Result<(), MwemuError> {
        self.check_guest_memory_limit()?;
        self.check_api_stop()
    }

    pub(crate) fn execution_stopped(&self) -> bool {
        self.maps.guest_memory_limit_exceeded().is_some() || self.api_stopped()
    }

    pub(crate) fn ensure_run_start_pc_mapped(&self, pc: u64) -> Result<(), MwemuError> {
        if self.maps.get_mem_by_addr(pc).is_some() {
            return Ok(());
        }

        log::trace!("Cannot start emulation, pc pointing to unmapped area");
        Err(MwemuError::new(
            "program counter pointing to unmapped memory",
        ))
    }

    pub(crate) fn install_ctrlc_handler_if_enabled(&self) {
        if !self.enabled_ctrlc {
            return;
        }

        // With `--handle` + console mode, Ctrl-C should drop into the
        // interactive console at the next clean instruction boundary (the run
        // loop polls `ctrlc_console`), not stop the emulation. Without console
        // mode it just stops the run.
        let console_mode = self.cfg.console_enabled;
        let is_running = Arc::clone(&self.is_running);
        let ctrlc_console = Arc::clone(&self.ctrlc_console);
        let _ = ctrlc::set_handler(move || {
            if console_mode {
                ctrlc_console.store(1, atomic::Ordering::Relaxed);
            } else {
                is_running.store(0, atomic::Ordering::Relaxed);
            }
        });
    }

    #[inline(always)]
    pub(crate) fn reached_outer_run_limit(&self, pc: u64, end_addr: Option<u64>) -> Option<u64> {
        // run_to must still stop after a guest syscall switches to the thread scheduler.
        if self.max_pos.is_some_and(|limit| self.pos >= limit) {
            return Some(pc);
        }
        hint::select_unpredictable(
            end_addr.is_some_and(|end_addr| pc == end_addr),
            end_addr,
            None,
        )
    }

    pub(crate) fn observe_loop_progress(
        &self,
        addr: u64,
        prev_addr: &mut u64,
        repeat_counter: &mut u32,
        looped: &mut AHashMap<u64, u64>,
        infinite_loop_error: &'static str,
    ) -> Result<bool, MwemuError> {
        if addr == *prev_addr {
            *repeat_counter = repeat_counter.saturating_add(1);
        } else {
            *repeat_counter = 0;
        }
        *prev_addr = addr;

        if self.cfg.loop_limit == 0 && *repeat_counter == 100 {
            log::trace!("infinite loop at 0x{:x}", addr);
            return Err(MwemuError::new(infinite_loop_error));
        }

        if self.cfg.loops || self.cfg.loop_limit > 0 {
            let count = looped.entry(addr).or_default();
            *count = count.saturating_add(1);
            if self.cfg.loop_limit > 0 && *count > self.cfg.loop_limit {
                log::info!(
                    "loop limit reached at {addr:#x} after {} visits",
                    self.cfg.loop_limit
                );
                return Ok(true);
            }
            if self.cfg.loops && *count > 2 {
                log::trace!("    loop: {} iterations", count);
            }
        }

        Ok(false)
    }

    pub(super) fn trace_pre_step_state(
        &mut self,
        pos: u64,
        address: u64,
        size: usize,
    ) -> Option<InstructionTrace> {
        let trace = self.trace_file_enabled_at(pos).then(|| {
            self.capture_pre_op();
            InstructionTrace::capture(self, pos, address, size)
        });

        if self.cfg.trace_reg {
            for reg in &self.cfg.reg_names {
                self.trace_specific_register(reg);
            }
        }

        if self.cfg.trace_flags {
            self.flags().print_trace(pos);
        }

        if self.cfg.trace_string {
            self.trace_string();
        }
        trace
    }

    pub(crate) fn check_runtime_limits(&mut self, pc: u64) -> Option<u64> {
        if let Some(max) = self.cfg.max_instructions
            && self.instruction_count >= max
        {
            log::info!("max_instructions limit reached ({})", max);
            return Some(pc);
        }

        if let Some(timeout) = self.cfg.timeout_secs
            && self.instruction_count.is_multiple_of(10000)
        {
            let elapsed = self.now.elapsed().as_secs_f64();
            if elapsed >= timeout {
                log::info!("timeout reached ({:.1}s >= {:.1}s)", elapsed, timeout);
                return Some(pc);
            }
        }

        if let Some(max) = self.cfg.max_faults
            && self.fault_count >= max
        {
            log::info!("max_faults limit reached ({})", max);
            return Some(pc);
        }

        None
    }

    pub(crate) fn update_verbose_at(&mut self) {
        if let Some(vpos) = self.cfg.verbose_at
            && vpos == self.pos
        {
            self.cfg.verbose = 3;
            self.cfg.trace_mem = true;
            self.cfg.trace_regs = true;
            set_mem_trace(true);
        }
    }

    pub(crate) fn update_verbose_range(&mut self) {
        if self.cfg.verbose_start != 0 {
            let in_range = self.pos >= self.cfg.verbose_start
                && (self.cfg.verbose_end == 0 || self.pos <= self.cfg.verbose_end);
            if in_range {
                if self.cfg.verbose_range_saved.is_none() {
                    self.cfg.verbose_range_saved = Some(self.cfg.verbose);
                }
                self.cfg.verbose = 3;
            } else if let Some(orig) = self.cfg.verbose_range_saved.take() {
                self.cfg.verbose = orig;
            }
        }
    }
}
