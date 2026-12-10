use std::io::Write as _;
use std::sync::atomic;

use iced_x86::Instruction;

use crate::emu::decoded_instruction::DecodedInstruction;
use crate::emu::disassemble::InstructionCache;
use crate::emu::emu_context;
use crate::err::MwemuError;
use crate::exception::handlers;
use crate::serialization::Serialization;
use crate::threading::scheduler::ThreadScheduler;
use crate::windows::peb::peb64;
// Architecture precondition guards
// ---------------------------------------------------------------------------
//
// The execution layer exposes two parallel public APIs:
//
//   * Generic compatibility wrappers (`run`, `step`, `decode_and_execute`,
//     `advance_pc`, `run_single_threaded`, `run_multi_threaded`) that
//     dispatch to the right ISA based on `cfg.arch`.
//
//   * ISA-specific public APIs (`run_x86`, `run_aarch64`, `step_x86`,
//     `step_aarch64`, `decode_and_execute_x86`, `decode_and_execute_aarch64`,
//     `advance_pc_x86`, `advance_pc_aarch64`, `run_single_threaded_x86`,
//     `run_single_threaded_aarch64`, `run_multi_threaded_x86`,
//     `run_multi_threaded_aarch64`) whose name guarantees the selected ISA.
//
// The ISA-specific methods validate their precondition via the helpers below
// and panic with a consistent message identifying the offending method and the
// configured architecture. These assertions exist so callers cannot accidentally
// drive an AArch64 program through x86-only register/cache accessors (or vice
// versa); the existing `ArchState` accessors remain the final invariant check
// inside the typed code paths.

#[inline]
pub(crate) fn assert_x86_arch(emu: &Emu, method: &'static str) {
    if !emu.cfg.arch.is_x86() {
        panic!(
            "{} called on non-x86 emulator (arch={:?}); use the AArch64 API instead",
            method, emu.cfg.arch
        );
    }
}

#[inline]
pub(crate) fn assert_aarch64_arch(emu: &Emu, method: &'static str) {
    if !emu.cfg.arch.is_aarch64() {
        panic!(
            "{} called on non-AArch64 emulator (arch={:?}); use the x86 API instead",
            method, emu.cfg.arch
        );
    }
}

mod aarch64;
mod control;
mod entropy;
mod x86;
// Re-export the ISA-neutral types that the ISA submodules use through
// `use super::{ArchState, Emu};`. Keeping the re-exports here means the
// submodules don't need a sibling crate path or an `extern crate` shortcut.
pub(crate) use crate::emu::Emu;

impl Emu {
    /// Stop emulation. Marks the process as terminated and clears the running flag.
    #[inline]
    pub fn stop(&mut self) {
        if self.cfg.arch.is_x64() && self.os.is_windows() {
            handlers::release_stopped_x64_callbacks(self);
        }
        self.process_terminated = true;
        self.is_running.store(0, atomic::Ordering::Relaxed);
    }

    #[inline]
    fn trace_file_enabled_at(&self, pos: u64) -> bool {
        self.trace_file.is_some() && pos >= self.cfg.trace_start
    }

    #[inline]
    pub(crate) fn needs_decoded_instruction_for_observers(&self) -> bool {
        self.hooks.hook_on_pre_instruction.is_some()
            || self.hooks.hook_on_post_instruction.is_some()
            || self.trace_file_enabled_at(self.pos)
            || self.cfg.verbose >= 2
    }

    #[inline]
    pub(crate) fn clear_last_decoded_instruction(&mut self) {
        self.last_decoded = None;
        self.last_decoded_addr = 0;
    }

    #[inline]
    pub(crate) fn last_decoded_x86(&mut self, addr: u64, ins: Instruction) -> DecodedInstruction {
        let decoded = DecodedInstruction::X86(ins);
        self.last_decoded = Some(decoded);
        self.last_decoded_addr = addr;
        decoded
    }

    #[inline]
    pub(crate) fn last_decoded_aarch64(
        &mut self,
        addr: u64,
        ins: yaxpeax_arm::armv8::a64::Instruction,
    ) -> DecodedInstruction {
        let decoded = DecodedInstruction::AArch64(ins);
        self.last_decoded = Some(decoded);
        self.last_decoded_addr = addr;
        decoded
    }

    /// Decode and execute one instruction at the current PC.
    /// Returns (instruction_size, emulation_ok).
    /// Dispatches to x86 or aarch64 decode/execute internally.
    #[inline]
    pub fn decode_and_execute(&mut self) -> (usize, bool) {
        if self.cfg.arch.is_aarch64() {
            self.decode_and_execute_aarch64()
        } else {
            self.decode_and_execute_x86()
        }
    }

    /// Advance the program counter by `sz` bytes.
    /// Respects force_reload (branch already set PC).
    /// Dispatches to the ISA-specific `advance_pc_*` helper.
    #[inline]
    pub fn advance_pc(&mut self, sz: usize) {
        if self.cfg.arch.is_aarch64() {
            self.advance_pc_aarch64(sz);
        } else {
            self.advance_pc_x86(sz);
        }
    }

    /// Emulate a single step from the current point.
    /// Works for both x86 and aarch64. Handles hooks, threading, exit_position.
    #[inline]
    pub fn step(&mut self) -> bool {
        emu_context::set_mem_trace(self.cfg.trace_mem);
        if self.cfg.arch.is_aarch64() {
            self.step_aarch64()
        } else {
            self.step_x86()
        }
    }

    /// Generic single-thread run dispatcher. The ISA-specific loops live in
    /// `run_single_threaded_x86` / `run_single_threaded_aarch64`; this
    /// wrapper just picks one based on the configured architecture.
    #[deprecated(
        since = "0.1.0",
        note = "Use run() instead, which automatically handles threading and ISA selection"
    )]
    pub fn run_single_threaded(&mut self, end_addr: Option<u64>) -> Result<u64, MwemuError> {
        if self.cfg.arch.is_aarch64() {
            self.run_single_threaded_aarch64(end_addr)
        } else {
            self.run_single_threaded_x86(end_addr)
        }
    }

    /// Generic multi-thread run dispatcher. The ISA-specific loops live in
    /// `run_multi_threaded_x86` / `run_multi_threaded_aarch64`; this
    /// wrapper just picks one based on the configured architecture.
    #[deprecated(
        since = "0.1.0",
        note = "Use run() instead, which automatically handles threading and ISA selection"
    )]
    pub fn run_multi_threaded(&mut self, end_addr: Option<u64>) -> Result<u64, MwemuError> {
        if self.cfg.arch.is_aarch64() {
            self.run_multi_threaded_aarch64(end_addr)
        } else {
            self.run_multi_threaded_x86(end_addr)
        }
    }

    /// Start emulation until a ret instruction is found.
    /// It will return the address or MwemuError.
    #[inline]
    pub fn run_until_ret(&mut self) -> Result<u64, MwemuError> {
        self.run_until_ret = true;
        let result = self.run(None);
        self.run_until_ret = false;
        result
    }

    /// Generic multi-thread step dispatcher used by the threaded scheduler.
    /// The ISA-specific loops live in
    /// `run_multi_threaded_x86` / `run_multi_threaded_aarch64`; this wrapper
    /// delegates via the scheduler which itself calls the arch-dispatched
    /// `decode_and_execute` / `advance_pc` on `Emu`.
    pub fn step_multi_threaded(&mut self) -> bool {
        !self.execution_stopped()
            && self.select_runnable_thread()
            && self.traced_step(Self::step_scheduled_thread)
            && !self.execution_stopped()
    }

    fn select_runnable_thread(&mut self) -> bool {
        // A debugger stop did not consume this thread's turn.
        if self.running_script
            && self
                .stopped_breakpoint
                .is_some_and(|(thread, _, pos)| thread == self.current_thread_id && pos == self.pos)
            && self.threads[self.current_thread_id].is_runnable(self.tick)
        {
            return true;
        }
        ThreadScheduler::schedule_next_thread(self);
        self.threads[self.current_thread_id].is_runnable(self.tick)
    }

    fn traced_step(&mut self, step: impl FnOnce(&mut Self) -> bool) -> bool {
        let address = self.pc();
        let size = if self.cfg.arch.is_aarch64() {
            4
        } else {
            x86::MAX_X86_INSTRUCTION_LEN
        };
        let trace = self.trace_pre_step_state(self.pos.saturating_add(1), address, size);
        if trace.is_some() {
            // A step can stop before decoding, including on an exit-position limit.
            self.clear_last_decoded_instruction();
        }
        let result = step(self);
        if trace.is_some() && self.last_decoded_addr == address && self.last_decoded.is_some() {
            self.trace_post_step_state(trace, self.last_decoded);
        }
        result
    }

    fn step_scheduled_thread(&mut self) -> bool {
        self.pos += 1;

        // exit
        if self.cfg.exit_position != 0 && self.pos == self.cfg.exit_position {
            log::trace!("exit position reached");

            if self.cfg.dump_on_exit
                && let Some(ref fname) = self.cfg.dump_filename
                && let Err(e) = Serialization::dump(self, fname)
            {
                log::error!("dump failed: {e}");
            }

            if let Some(ref mut tf) = self.trace_file {
                let _ = tf.flush();
            }

            return false;
        }

        ThreadScheduler::execute_thread_instruction(self, self.current_thread_id)
    }

    /// Run from the current position until `end_pos` is reached (inclusive).
    pub fn run_to(&mut self, end_pos: u64) -> Result<u64, MwemuError> {
        self.max_pos = Some(end_pos);
        let r = self.run(None);
        self.max_pos = None;
        r
    }

    /// Start or continue emulation.
    /// For emulating forever: run(None)
    /// For emulating until an address: run(Some(0x11223344))
    /// self.pos is not set to zero, can be used to continue emulation.
    /// Automatically dispatches to single or multi-threaded execution based on cfg.enable_threading.
    #[inline]
    pub fn run(&mut self, end_addr: Option<u64>) -> Result<u64, MwemuError> {
        emu_context::set_mem_trace(self.cfg.trace_mem);
        let result = if self.cfg.arch.is_aarch64() {
            self.run_aarch64(end_addr)
        } else {
            self.run_x86(end_addr)
        };
        self.check_guest_memory_limit()?;
        result
    }

    /// Reset the instruction cache for the currently-configured architecture.
    /// Used by the ISA-specific `run_*` entry points.
    pub(crate) fn reset_active_instruction_cache(&mut self) {
        self.instruction_state.instruction_cache = InstructionCache::default();
    }

    /// Shared PEB setup that runs before dispatching to the cached loop, for
    /// both x86 and AArch64 entry points. Caller must have already validated
    /// the architecture.
    pub(crate) fn run_preflight(&mut self) -> Result<(), MwemuError> {
        self.check_execution_stop()?;
        self.apply_cfg_seed();
        if self.cfg.emulate_winapi {
            self.invalidate_shim_table();
        }
        if !self.os.is_linux()
            && self.cfg.arch.is_64bits()
            && self.cfg.ssdt_use_ldr_initialize_thunk
            && self.maps.get_map_by_name("peb").is_some()
        {
            peb64::ensure_peb_system_dependent_07(self);
        }
        self.check_guest_memory_limit()
    }

    /// Shared ISA-agnostic step body: preflight, threading dispatch, exit
    /// position, decode-and-execute, and PC advance. The decode/advance calls
    /// already dispatch through `decode_and_execute` / `advance_pc` which
    /// respect the configured architecture at runtime.
    #[allow(deprecated)]
    pub(crate) fn step_isa(&mut self) -> bool {
        if self.process_terminated || self.execution_stopped() {
            return false;
        }

        if !self.os.is_linux()
            && self.cfg.arch.is_64bits()
            && self.cfg.ssdt_use_ldr_initialize_thunk
        {
            peb64::ensure_peb_system_dependent_07(self);
        }

        // Multi-threaded dispatch (uses scheduler which calls decode_and_execute internally)
        if self.cfg.enable_threading && self.threads.len() > 1 {
            return self.step_multi_threaded();
        }

        self.traced_step(Self::step_current_thread)
    }

    fn step_current_thread(&mut self) -> bool {
        self.pos += 1;

        // exit position check
        if self.cfg.exit_position != 0 && self.pos == self.cfg.exit_position {
            log::trace!("exit position reached");
            if self.cfg.dump_on_exit
                && let Some(ref fname) = self.cfg.dump_filename
                && let Err(e) = Serialization::dump(self, fname)
            {
                log::error!("dump failed: {e}");
            }
            if let Some(ref mut tf) = self.trace_file {
                let _ = tf.flush();
            }
            return false;
        }
        // Honor the engine's per-run runtime limits (max_instructions /
        // timeout_secs / max_faults). `run()` already gates on this via
        // `check_runtime_limits`; `step()` previously did not, so a caller
        // looping `while emu.step() {}` could blow past any configured
        // budget. Reusing the same helper keeps the contract identical.
        //
        // The cached single-thread loops also increment `instruction_count`
        // themselves — we count here too so `step()`-only callers (tests,
        // hooks) actually trip `max_instructions` without going through
        // the cached path.
        self.instruction_count += 1;
        if let Some(limit_pc) = self.check_runtime_limits(self.pc()) {
            log::info!("runtime limit hit at pc=0x{limit_pc:x} via step()");
            return false;
        }

        // Decode and execute (arch-dispatched)
        let (sz, result_ok) = self.decode_and_execute();
        if self.execution_stopped() {
            return false;
        }
        // Advance PC
        if result_ok || self.force_reload {
            self.advance_pc(sz);
        }

        result_ok
    }

    /// Returns true when the active instruction cache (per `cfg.arch`) can
    /// still emit another instruction from its decoded block. Used by both
    /// ISA-specific single-thread loops.
    pub(crate) fn instruction_cache_can_decode(&self) -> bool {
        self.instruction_state.instruction_cache.can_decode()
    }
}
