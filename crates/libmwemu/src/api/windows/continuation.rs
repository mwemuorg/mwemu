//! Windows operations that resume execution on the caller's stack.

use crate::emu::Emu;
use crate::exception::handlers;
use crate::exception::seh32::unwind;
use crate::exception::types::ExceptionType;
use crate::winapi::common::{process, threads};

#[derive(Debug, PartialEq)]
pub(crate) enum Continuation {
    ExitThread(u32),
    ExitProcess(u32),
    TerminateProcess(u32),
    InvalidHandle,
    Raise {
        code: u32,
        flags: u32,
        information: Vec<u64>,
    },
    Unwind {
        target: u32,
        record: u32,
    },
    ResumeHandler(u64),
}

impl Continuation {
    pub(crate) fn resume(self, emu: &mut Emu) {
        match self {
            Self::ExitThread(code) => threads::finish_thread(emu, code),
            Self::ExitProcess(code) => threads::exit_with_code(emu, code),
            Self::TerminateProcess(code) => threads::force_exit_process(emu, code),
            Self::InvalidHandle => emu.exception(ExceptionType::InvalidHandle),
            Self::Raise {
                code,
                flags,
                information,
            } => process::deliver_exception(emu, code, flags, information),
            Self::Unwind { target, record } => unwind::start(emu, target, record),
            Self::ResumeHandler(caller) => {
                handlers::handle_return(emu, caller);
            }
        }
    }
}
