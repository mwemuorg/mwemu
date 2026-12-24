//! Windows startup and termination for managed executables.

use crate::clr;
use crate::emu::Emu;
use crate::winapi::common::threads;
use crate::winapi::policy;

pub(crate) fn entry(emu: &mut Emu) {
    match clr::run_entry(emu) {
        Ok((exit, steps)) => {
            log_api!(emu, "IL steps={steps} exit={exit}");
            threads::exit_with_code(emu, exit);
        }
        Err(reason) => {
            log_api!(emu, "managed entry stopped: {reason}");
            policy::unsupported(emu, "mscoree", "_CorExeMain", emu.pc());
        }
    }
}
