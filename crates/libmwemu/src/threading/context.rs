use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

use crate::winapi::common::wait::{PendingWait, UserApc};

use crate::syscall::linux::thread::LinuxThreadState;
use crate::syscall::linux::tls32::Tls32;
use crate::{
    arch::Arch, eflags::Eflags, flags::Flags, fpu::FPU, regs_aarch64::RegsAarch64, regs64::Regs64,
};

/// x86 trace snapshot: pre/post register and flag copies for `--trace-regs`.
/// Stored as `Box<T>` so the variant can stay zero-sized in the common
/// no-trace case (an `Option<Box<T>>` is the size of one pointer).
#[derive(Clone)]
pub struct X86TraceSnapshot {
    pub pre_regs: Regs64,
    pub post_regs: Regs64,
    pub pre_flags: Flags,
    pub post_flags: Flags,
}

impl Default for X86TraceSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl X86TraceSnapshot {
    pub fn new() -> Self {
        Self {
            pre_regs: Regs64::new(),
            post_regs: Regs64::new(),
            pre_flags: Flags::new(),
            post_flags: Flags::new(),
        }
    }
}

/// AArch64 trace snapshot: pre/post register copies for `--trace-regs`.
#[derive(Clone)]
pub struct AArch64TraceSnapshot {
    pub pre_regs: RegsAarch64,
    pub post_regs: RegsAarch64,
}

impl Default for AArch64TraceSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl AArch64TraceSnapshot {
    pub fn new() -> Self {
        Self {
            pre_regs: RegsAarch64::new(),
            post_regs: RegsAarch64::new(),
        }
    }
}

/// Architecture-specific per-thread register and exception state.
///
/// Trace pre/post snapshots (`x86_trace` / `aarch64_trace`) are
/// `Option<Box<…>>` so a run without `--trace-regs` skips the per-thread
/// buffer allocation entirely.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ArchThreadState {
    X86 {
        regs: Regs64,
        flags: Flags,
        eflags: Eflags,
        fpu: FPU,
        seh: u64,
        veh: Vec<u64>,
        eh_ctx: u64,
        tls32: Vec<u32>,
        tls64: Vec<u64>,
        fs: BTreeMap<u64, u64>,
        call_stack: Vec<(u64, u64)>,
        /// Lazily-allocated trace snapshot. `None` until first capture.
        x86_trace: Option<Box<X86TraceSnapshot>>,
    },
    AArch64 {
        regs: RegsAarch64,
        /// Lazily-allocated trace snapshot. `None` until first capture.
        aarch64_trace: Option<Box<AArch64TraceSnapshot>>,
    },
}

#[expect(
    clippy::unreachable,
    reason = "Trace accessors require a thread of the named ISA"
)]
impl ArchThreadState {
    /// Return a mutable reference to the lazily-allocated x86 trace
    /// snapshot. Always `Some` at runtime; panics on aarch64.
    #[inline]
    #[allow(
        clippy::expect_used,
        reason = "Each thread constructor installs the trace snapshot for its ISA"
    )]
    pub fn x86_trace_mut(&mut self) -> &mut X86TraceSnapshot {
        let ArchThreadState::X86 { x86_trace, .. } = self else {
            unreachable!("x86_trace_mut called on aarch64 thread");
        };
        x86_trace
            .as_mut()
            .expect("x86 trace snapshot was set at construction")
    }

    /// Return an immutable reference to the x86 trace snapshot.
    /// Always `Some` at runtime; panics on aarch64.
    #[inline]
    #[allow(
        clippy::expect_used,
        reason = "Each thread constructor installs the trace snapshot for its ISA"
    )]
    pub fn x86_trace_ref(&self) -> &X86TraceSnapshot {
        let ArchThreadState::X86 { x86_trace, .. } = self else {
            unreachable!("x86_trace_ref called on aarch64 thread");
        };
        x86_trace
            .as_ref()
            .expect("x86 trace snapshot was set at construction")
    }

    /// Return a mutable reference to the aarch64 trace snapshot.
    #[inline]
    #[allow(
        clippy::expect_used,
        reason = "Each thread constructor installs the trace snapshot for its ISA"
    )]
    pub fn aarch64_trace_mut(&mut self) -> &mut AArch64TraceSnapshot {
        let ArchThreadState::AArch64 { aarch64_trace, .. } = self else {
            unreachable!("aarch64_trace_mut called on x86 thread");
        };
        aarch64_trace
            .as_mut()
            .expect("aarch64 trace snapshot was set at construction")
    }

    /// Return an immutable reference to the aarch64 trace snapshot.
    #[inline]
    #[allow(
        clippy::expect_used,
        reason = "Each thread constructor installs the trace snapshot for its ISA"
    )]
    pub fn aarch64_trace_ref(&self) -> &AArch64TraceSnapshot {
        let ArchThreadState::AArch64 { aarch64_trace, .. } = self else {
            unreachable!("aarch64_trace_ref called on x86 thread");
        };
        aarch64_trace
            .as_ref()
            .expect("aarch64 trace snapshot was set at construction")
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalStack {
    pub pointer: u64,
    pub flags: u32,
    pub size: u64,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct CrtThreadState {
    pub errno_address: u64,
    pub random_seed: Option<u32>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct WindowsThreadState {
    pub(crate) pending_wait: Option<Box<PendingWait>>,
    pub(crate) apcs: VecDeque<UserApc>,
    pub(crate) deliver_apcs: bool,
    pub msvcrt: CrtThreadState,
    pub(crate) fls: Vec<u64>,
    pub ucrt: CrtThreadState,
    pub(crate) stack_guarantee: u32,
    pub(crate) execution_requirements: u32,
    pub(crate) description: Vec<u8>,
    pub suspend_count: u32,
    pub last_error: u32,
    /// Initial x86 EXE return slot and the mapped system thunk it names.
    pub(crate) entry_return: Option<(u64, u64)>,
    /// The primary thread holds the process-wide top-level exception filter.
    pub(crate) top_level_filter: u64,
    pub teb: u64,
}

#[derive(Clone)]
pub struct ThreadContext {
    pub id: u64, // Thread ID (e.g., 0x1000, 0x1001, etc.)
    pub windows: WindowsThreadState,
    pub error_mode: u32,
    pub windows_start_address: Option<u64>,
    pub suspended: bool,            // Whether thread is suspended
    pub wake_tick: usize,           // Global tick when thread can next run (0 = runnable)
    pub blocked_on_cs: Option<u64>, // Pointer to critical section (or futex word) if blocked
    pub clear_child_tid: u64,       // Linux: word zeroed + futex-woken when the thread exits
    pub signal_stack: SignalStack,
    pub(crate) linux: LinuxThreadState,
    pub(crate) linux_tls32: Tls32,
    pub handle: u64,
    pub arch: ArchThreadState,
    pub exit_value: Option<u64>, // Some(retval) once the thread has finished (pthread_exit / return)
    pub joining: Option<(u64, u64)>, // (target thread id, retval ptr) while blocked in pthread_join
    pub blocked_on_lock: Option<u64>, // guest mutex / unfair lock address while waiting to own it
    pub cond_wait: Option<(u64, u64)>, // (cond, mutex) while blocked in pthread_cond_wait
    pub exclusive: Option<Reservation>, // LDXR/LDXP reservation, checked by STXR/STXP
}

/// What an exclusive load saw: STXR succeeds only if memory still holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub addr: u64,
    pub bytes: u64,
    pub values: (u64, u64), // second value only used by the pair forms
}

impl ThreadContext {
    pub fn new(id: u64, arch: Arch) -> Self {
        let arch_state = if arch.is_aarch64() {
            ArchThreadState::AArch64 {
                regs: RegsAarch64::new(),
                aarch64_trace: Some(Box::new(AArch64TraceSnapshot::new())),
            }
        } else {
            ArchThreadState::X86 {
                regs: Regs64::new(),
                flags: Flags::new(),
                eflags: Eflags::new(),
                fpu: FPU::new(),
                seh: 0,
                veh: Vec::new(),
                eh_ctx: 0,
                tls32: Vec::new(),
                tls64: Vec::new(),
                fs: BTreeMap::new(),
                call_stack: Vec::with_capacity(10000),
                x86_trace: Some(Box::new(X86TraceSnapshot::new())),
            }
        };

        ThreadContext {
            id,
            windows: WindowsThreadState::default(),
            error_mode: 0,
            windows_start_address: None,
            suspended: false,
            wake_tick: 0, // 0 means runnable
            blocked_on_cs: None,
            clear_child_tid: 0,
            signal_stack: SignalStack::default(),
            linux: Default::default(),
            linux_tls32: Tls32::default(),
            handle: 0,
            arch: arch_state,
            exit_value: None,
            joining: None,
            blocked_on_lock: None,
            cond_wait: None,
            exclusive: None,
        }
    }

    /// True while parked in pthread_join, a lock or a condition wait.
    #[inline]
    pub fn is_waiting_on_sync(&self) -> bool {
        self.joining.is_some() || self.blocked_on_lock.is_some() || self.cond_wait.is_some()
    }

    /// True when the scheduler may give this thread a timeslice at `tick`.
    #[inline]
    pub fn is_runnable(&self, tick: usize) -> bool {
        !self.suspended
            && self.wake_tick <= tick
            && self.blocked_on_cs.is_none()
            && self.exit_value.is_none()
            && self.joining.is_none()
            && self.blocked_on_lock.is_none()
            && self.cond_wait.is_none()
            && self
                .windows
                .pending_wait
                .as_ref()
                .is_none_or(|wait| wait.ready_to_resume())
    }
}

// Convenience accessors on ThreadContext for x86 fields
#[expect(
    clippy::unreachable,
    reason = "Typed register access requires a thread of the named ISA"
)]
impl ThreadContext {
    #[inline]
    pub fn x86(&self) -> (&Regs64, &Flags, &Eflags, &FPU) {
        match &self.arch {
            ArchThreadState::X86 {
                regs,
                flags,
                eflags,
                fpu,
                ..
            } => (regs, flags, eflags, fpu),
            _ => unreachable!("x86() called on aarch64 thread"),
        }
    }

    #[inline]
    pub fn regs_x86(&self) -> &Regs64 {
        match &self.arch {
            ArchThreadState::X86 { regs, .. } => regs,
            _ => unreachable!("regs_x86 called on aarch64 thread"),
        }
    }

    #[inline]
    pub fn regs_x86_mut(&mut self) -> &mut Regs64 {
        match &mut self.arch {
            ArchThreadState::X86 { regs, .. } => regs,
            _ => unreachable!("regs_x86_mut called on aarch64 thread"),
        }
    }

    #[inline]
    pub fn regs_aarch64(&self) -> &RegsAarch64 {
        match &self.arch {
            ArchThreadState::AArch64 { regs, .. } => regs,
            _ => unreachable!("regs_aarch64 called on x86 thread"),
        }
    }

    #[inline]
    pub fn regs_aarch64_mut(&mut self) -> &mut RegsAarch64 {
        match &mut self.arch {
            ArchThreadState::AArch64 { regs, .. } => regs,
            _ => unreachable!("regs_aarch64_mut called on x86 thread"),
        }
    }
}
