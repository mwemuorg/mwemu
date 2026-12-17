use std::mem;

use crate::{console::Console, emu::Emu};

pub(super) enum BreakpointAction {
    Execute,
    Pause,
    Refetch,
}

impl Emu {
    pub(crate) fn clear_breakpoints(&mut self) {
        self.bp.clear_bp();
        self.cfg.console2 = false;
        self.break_on_next_cmp = false;
        self.break_on_next_return = false;
        self.exp = u64::MAX;
        self.stopped_breakpoint = None;
        self.memory_breakpoint_hit = false;
    }

    pub(super) fn on_memory_breakpoint(&mut self) {
        if self.running_script {
            // Pause only after the accessing instruction has committed its result and PC.
            self.memory_breakpoint_hit = true;
        } else {
            Console::spawn_console(self);
        }
    }

    pub(super) fn has_execution_breakpoints(&self) -> bool {
        self.exp != u64::MAX
            || self.cfg.console2
            || !self.bp.addr.is_empty()
            || !self.bp.instruction.is_empty()
    }

    fn execution_breakpoint_at(&self, pc: u64, position: u64) -> bool {
        (self.exp != u64::MAX && self.exp == position)
            || self.bp.is_bp_instruction(position)
            || self.bp.is_bp(pc)
            || (self.cfg.console2 && self.cfg.console_addr == pc)
    }

    pub(super) fn check_execution_breakpoint(&mut self, pc: u64) -> BreakpointAction {
        let stop = (self.current_thread_id, pc, self.pos);
        let next = self.pos.saturating_add(1);
        if self.stopped_breakpoint.take() == Some(stop) || !self.execution_breakpoint_at(pc, next) {
            return BreakpointAction::Execute;
        }
        if self.running_script {
            self.stopped_breakpoint = Some(stop);
            return BreakpointAction::Pause;
        }
        self.cfg.console2 = false;
        if self.cfg.verbose >= 2 {
            log::trace!("breakpoint before instruction {next} at {pc:#x}");
        }
        let pos = self.pos;
        Console::spawn_before_instruction(self);
        if self.process_terminated {
            BreakpointAction::Pause
        } else if mem::take(&mut self.force_break) || self.pc() != pc || self.pos != pos {
            BreakpointAction::Refetch
        } else {
            BreakpointAction::Execute
        }
    }

    /// Do enable the Control + C handling, for spawning console.
    pub fn enable_ctrlc(&mut self) {
        self.enabled_ctrlc = true;
    }

    /// Do disable the Control + C handling, it will not be handled and will interrupt the program.
    pub fn disable_ctrlc(&mut self) {
        self.enabled_ctrlc = false;
    }

    /// Disable the console mode, it will not be spawned automatically.
    pub fn disable_console(&mut self) {
        self.cfg.console_enabled = false;
    }

    /// Enable the console mode, it will spawned automatically in some situations.
    pub fn enable_console(&mut self) {
        self.cfg.console_enabled = true;
    }

    /// Do spawn a console, for user interaction with the current emulation state.
    /// Command h for help.
    pub fn spawn_console(&mut self) {
        Console::spawn_console(self);
    }

    /// Stop before the specified one-based instruction number.
    pub fn spawn_console_at(&mut self, exp: u64) {
        self.exp = exp;
    }

    /// Spawn a console the first time the specified address is reached.
    pub fn spawn_console_at_addr(&mut self, addr: u64) {
        self.cfg.console2 = true;
        self.cfg.console_addr = addr;
        self.cfg.console_enabled = true;
    }
}
