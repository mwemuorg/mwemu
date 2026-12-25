//! Windows startup and termination for managed executables.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::clr;
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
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

fn dll_entry(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [module, reason, reserved] = call.args(emu)?;
    log_api!(
        emu,
        "module={module:#x} reason={reason:#x} reserved={reserved:#x}"
    );
    // Pure IL libraries have no native initializer. Their runtime owns managed initialization.
    if !clr::is_il_library(emu, module) {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(1))
}

windows_exports! {
    Mscoree, EXPORTS, {
        _CorDllMain => dll_entry(),
    }
}
