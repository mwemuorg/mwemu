use crate::emu::Emu;
use crate::regs_aarch64::RegsAarch64;
use crate::regs64::Regs64;
use crate::threading::context::{AArch64TraceSnapshot, ArchThreadState, X86TraceSnapshot};

impl Emu {
    /// x86/x64 register file of the current thread.
    pub fn regs(&self) -> &Regs64 {
        self.current_thread().regs_x86()
    }

    /// Mutable x86/x64 register file of the current thread.
    pub fn regs_mut(&mut self) -> &mut Regs64 {
        self.current_thread_mut().regs_x86_mut()
    }

    /// AArch64 register file of the current thread.
    pub fn regs_aarch64(&self) -> &RegsAarch64 {
        self.current_thread().regs_aarch64()
    }

    /// Mutable AArch64 register file of the current thread.
    pub fn regs_aarch64_mut(&mut self) -> &mut RegsAarch64 {
        self.current_thread_mut().regs_aarch64_mut()
    }

    /// Current program counter (rip on x86, pc on AArch64).
    pub fn pc(&self) -> u64 {
        match &self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { regs, .. } => regs.rip,
            ArchThreadState::AArch64 { regs, .. } => regs.pc,
        }
    }

    /// Set the program counter.
    pub fn set_pc(&mut self, addr: u64) {
        match &mut self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { regs, .. } => regs.rip = addr,
            ArchThreadState::AArch64 { regs, .. } => regs.pc = addr,
        }
    }

    /// Current stack pointer (rsp on x86, sp on AArch64).
    pub fn sp(&self) -> u64 {
        match &self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { regs, .. } => regs.rsp,
            ArchThreadState::AArch64 { regs, .. } => regs.sp,
        }
    }

    /// Set the stack pointer.
    pub fn set_sp(&mut self, addr: u64) {
        match &mut self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { regs, .. } => regs.rsp = addr,
            ArchThreadState::AArch64 { regs, .. } => regs.sp = addr,
        }
    }

    pub fn set_pre_op_regs(&mut self, new_regs: Regs64) {
        self.trace_mut_x86().pre_regs = new_regs;
    }

    pub fn set_post_op_regs(&mut self, new_regs: Regs64) {
        self.trace_mut_x86().post_regs = new_regs;
    }

    pub fn pre_op_regs(&self) -> &Regs64 {
        &self.trace_ref_x86().pre_regs
    }

    pub fn pre_op_regs_mut(&mut self) -> &mut Regs64 {
        &mut self.trace_mut_x86().pre_regs
    }

    pub fn post_op_regs(&self) -> &Regs64 {
        &self.trace_ref_x86().post_regs
    }

    pub fn post_op_regs_mut(&mut self) -> &mut Regs64 {
        &mut self.trace_mut_x86().post_regs
    }

    pub fn pre_op_regs_aarch64(&self) -> &RegsAarch64 {
        &self.trace_ref_aarch64().pre_regs
    }

    pub fn pre_op_regs_aarch64_mut(&mut self) -> &mut RegsAarch64 {
        &mut self.trace_mut_aarch64().pre_regs
    }

    pub fn post_op_regs_aarch64_mut(&mut self) -> &mut RegsAarch64 {
        &mut self.trace_mut_aarch64().post_regs
    }

    pub fn post_op_regs_aarch64(&self) -> &RegsAarch64 {
        &self.trace_ref_aarch64().post_regs
    }

    #[inline(always)]
    fn trace_ref_x86(&self) -> &X86TraceSnapshot {
        self.current_thread().arch.x86_trace_ref()
    }

    fn trace_mut_x86(&mut self) -> &mut X86TraceSnapshot {
        self.current_thread_mut().arch.x86_trace_mut()
    }

    #[inline(always)]
    fn trace_mut_aarch64(&mut self) -> &mut AArch64TraceSnapshot {
        self.current_thread_mut().arch.aarch64_trace_mut()
    }

    #[inline(always)]
    fn trace_ref_aarch64(&self) -> &AArch64TraceSnapshot {
        self.current_thread().arch.aarch64_trace_ref()
    }
}
