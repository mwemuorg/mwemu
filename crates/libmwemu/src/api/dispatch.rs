//! A library hook owns a return convention and a body. Only a normal guest
//! return commits the result and releases callee-owned arguments.

use crate::api::abi::unix::UnixApi;
use crate::api::abi::windows::{
    ArgumentError,
    CallingConvention::{Stdcall, Thiscall},
    WindowsAbi,
    WindowsAbi::WinApi,
};
use crate::api::abi::{set_f32_return, set_f64_return, set_u64_return};
use crate::api::unix::{self, ApiError};
use crate::api::windows::{Continuation, policy};
use crate::emu::Emu;
use crate::exception::types::ExceptionType;

#[derive(Debug, PartialEq)]
pub(crate) enum ApiExit {
    Return(u64),
    Return64(u64),
    Float32(f32),
    Float(f64),
    Void,
    /// Apply the platform policy while the argument frame is still intact.
    Unsupported,
    /// The exception dispatcher, scheduler or a restored guest context owns execution.
    ControlTransferred,
    /// The caller stopped or terminated. There is no guest return to publish.
    Stopped,
    /// Complete the API frame before changing the current stack or thread.
    Resume {
        value: Option<u64>,
        next: Box<Continuation>,
    },
}

impl ApiExit {
    /// Exception delivery may enter a guest handler or stop the run.
    pub(crate) fn after_exception(emu: &Emu) -> Self {
        if emu.process_terminated || emu.execution_stopped() {
            Self::Stopped
        } else {
            Self::ControlTransferred
        }
    }

    pub(crate) fn bad_address(emu: &mut Emu) -> Self {
        emu.exception(ExceptionType::BadAddressDereferencing);
        Self::after_exception(emu)
    }

    pub(crate) fn resume(value: Option<u64>, next: Continuation) -> Self {
        Self::Resume {
            value,
            next: Box::new(next),
        }
    }
}

#[must_use = "register the handler or invoke it on the guest frame"]
pub(crate) struct Handler<A, F> {
    abi: A,
    x86_words: usize,
    body: F,
}

pub(crate) type ApiResult = Result<ApiExit, ArgumentError>;

pub(crate) trait HookAbi: Copy {
    type Error;

    fn fault(emu: &mut Emu, error: Self::Error);
    fn store(self, emu: &mut Emu, value: u64);
    fn unsupported(self, emu: &mut Emu, x86_words: usize);
    fn callee_pops(self) -> bool;

    #[cfg(any(test, debug_assertions))]
    fn frame_start(self, emu: &mut Emu) -> u64 {
        emu.sp()
    }

    #[cfg(any(test, debug_assertions))]
    fn expected_words(self, _emu: &Emu) -> Option<usize> {
        None
    }
}

impl HookAbi for WindowsAbi {
    type Error = ArgumentError;

    fn fault(emu: &mut Emu, error: ArgumentError) {
        policy::argument_fault(emu, error);
    }

    fn store(self, emu: &mut Emu, value: u64) {
        self.set_return(emu, value);
    }

    fn unsupported(self, emu: &mut Emu, x86_words: usize) {
        policy::unsupported_current(emu, self, x86_words);
    }

    fn callee_pops(self) -> bool {
        matches!(self, WinApi(Stdcall | Thiscall))
    }

    #[cfg(any(test, debug_assertions))]
    fn frame_start(self, emu: &mut Emu) -> u64 {
        if matches!(self, WinApi(_))
            && let Some(sp) = emu.api_policy.pending_frame.take()
        {
            return sp;
        }
        emu.sp()
    }

    #[cfg(any(test, debug_assertions))]
    fn expected_words(self, emu: &Emu) -> Option<usize> {
        if self == WinApi(Stdcall) {
            policy::expected_stack_words(emu)
        } else {
            None
        }
    }
}

impl HookAbi for UnixApi {
    type Error = ApiError;

    fn fault(emu: &mut Emu, error: ApiError) {
        unix::fault(emu, error);
    }

    fn store(self, emu: &mut Emu, value: u64) {
        self.set_return(emu, value);
    }

    fn unsupported(self, emu: &mut Emu, _x86_words: usize) {
        unix::unsupported(emu);
    }

    fn callee_pops(self) -> bool {
        false
    }
}

// The hook has already consumed the return address. RET adjusts ESP without
// touching discarded arguments. The implicit thiscall receiver lives in ECX.
fn release(emu: &mut Emu, abi: impl HookAbi, words: usize) {
    if abi.callee_pops() && !emu.cfg.arch.is_64bits() {
        let bytes = (words as u32).wrapping_mul(size_of::<u32>() as u32);
        emu.set_sp((emu.sp() as u32).wrapping_add(bytes) as u64);
    }
}

impl<F> Handler<WindowsAbi, F>
where
    F: FnOnce(&mut Emu, WindowsAbi) -> ApiResult,
{
    #[cfg(test)]
    pub(crate) const fn stdcall(x86_words: usize, body: F) -> Self {
        Self::windows(WinApi(Stdcall), x86_words, body)
    }

    /// A shared NT implementation can also receive a live syscall frame.
    pub(crate) const fn windows(abi: WindowsAbi, x86_words: usize, body: F) -> Self {
        Self {
            abi,
            x86_words,
            body,
        }
    }
}

impl<F> Handler<UnixApi, F>
where
    F: FnOnce(&mut Emu, UnixApi) -> Result<ApiExit, ApiError>,
{
    pub(crate) const fn unix(body: F) -> Self {
        Self {
            abi: UnixApi,
            x86_words: 0,
            body,
        }
    }
}

impl<A: HookAbi, F> Handler<A, F>
where
    F: FnOnce(&mut Emu, A) -> Result<ApiExit, A::Error>,
{
    pub(crate) fn invoke(self, emu: &mut Emu) {
        if emu.api_stopped() {
            return;
        }
        let Self {
            abi,
            x86_words,
            body,
        } = self;
        #[cfg(any(test, debug_assertions))]
        let (thread, sp) = (emu.current_thread_id, abi.frame_start(emu));
        let exit = match body(emu, abi) {
            Ok(exit) => exit,
            Err(error) => return A::fault(emu, error),
        };
        if emu.api_stopped() {
            return;
        }
        let mut continuation = None;
        match exit {
            ApiExit::Return(value) => abi.store(emu, value),
            ApiExit::Return64(value) => set_u64_return(emu, value),
            ApiExit::Float32(value) => set_f32_return(emu, value),
            ApiExit::Float(value) => set_f64_return(emu, value),
            ApiExit::Void => {}
            ApiExit::Unsupported => return abi.unsupported(emu, x86_words),
            ApiExit::ControlTransferred | ApiExit::Stopped => return,
            ApiExit::Resume { value, next } => {
                if let Some(result) = value {
                    abi.store(emu, result);
                }
                continuation = Some(next);
            }
        }
        release(emu, abi, x86_words);
        #[cfg(any(test, debug_assertions))]
        if thread == emu.current_thread_id {
            check_frame(emu, abi, sp, x86_words);
        }
        if let Some(next) = continuation {
            next.resume(emu);
        }
    }
}

// SDK counts are independent of the body and still catch bad registrations
// when the test happens to exercise a 64-bit guest.
#[cfg(any(test, debug_assertions))]
fn check_frame(emu: &Emu, abi: impl HookAbi, sp: u64, declared: usize) {
    let words = abi.expected_words(emu).unwrap_or(declared);
    let expected = if abi.callee_pops() && !emu.cfg.arch.is_64bits() {
        (sp as u32).wrapping_add((words * size_of::<u32>()) as u32) as u64
    } else {
        sp
    };
    if words != declared || emu.sp() != expected {
        let (library, symbol) = emu
            .api_policy
            .entry
            .as_ref()
            .map(|entry| (entry.library.as_str(), entry.name.as_str()))
            .unwrap_or(("direct", "handler"));
        policy::frame_error(format!(
            "{library}!{symbol}: expected {words} x86 words, registered {declared}, SP {sp:#x} -> {:#x}, expected {expected:#x}",
            emu.sp()
        ));
    }
}
