use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt::{self, Runtime};
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::policy;
use crate::windows::constants::crt::*;
use crate::windows::constants::errors::STATUS_ACCESS_VIOLATION;
use crate::windows::constants::exceptions::{
    EXCEPTION_CONTINUE_EXECUTION32, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_EXECUTE_HANDLER,
};

fn state(emu: &mut Emu, create: bool) -> Option<u64> {
    let name = format!("ucrt_signal_state_{:x}", emu.current_thread().id);
    if let Some(map) = emu.maps.get_map_by_name(&name) {
        return Some(map.get_base());
    }
    if !create {
        return None;
    }
    let width = pointer_size(emu);
    emu.maps
        .alloc_rw_pages(&name, 2 * width)
        .map(|map| map.get_base())
}

fn exception_pointers(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let address = state(emu, true)
        .map(|base| base + pointer_size(emu))
        .unwrap_or(0);
    Ok(ApiExit::Return(address))
}

fn set_signal_handler(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [signal, action] = call.args(emu)?;
    log_api!(emu, "signal={signal} action={action:#x}");
    if signal as u32 != SIGSEGV {
        return Ok(ApiExit::Unsupported);
    }
    let failure = if pointer_size(emu) == 4 {
        u32::MAX as u64
    } else {
        u64::MAX
    };
    if matches!(action, SIG_SGE | SIG_ACK) {
        if crt::record_errno(emu, Runtime::Ucrt, EINVAL) {
            return Ok(ApiExit::Return(failure));
        }
        return Ok(ApiExit::after_exception(emu));
    }
    let Some(base) = state(emu, true) else {
        if crt::record_errno(emu, Runtime::Ucrt, ENOMEM) {
            return Ok(ApiExit::Return(failure));
        }
        return Ok(ApiExit::after_exception(emu));
    };
    let Some(previous) = read(emu, base) else {
        return Ok(ApiExit::after_exception(emu));
    };
    if action != SIG_GET && !write(emu, base, action) {
        return Ok(ApiExit::after_exception(emu));
    }
    Ok(ApiExit::Return(previous))
}

fn read(emu: &mut Emu, addr: u64) -> Option<u64> {
    let value = read_pointer(emu, addr);
    if value.is_none() {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            addr,
            pointer_size(emu) as usize,
            MemoryAccess::Read,
        );
    }
    value
}

fn write(emu: &mut Emu, addr: u64, value: u64) -> bool {
    if write_pointer(emu, addr, value) {
        return true;
    }
    emu.memory_exception(
        ExceptionType::BadAddressDereferencing,
        addr,
        pointer_size(emu) as usize,
        MemoryAccess::Write,
    );
    false
}

fn filter_signal(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const API: &str = "_seh_filter_exe";
    let [code, pointers] = call.args(emu)?;
    log_api!(
        emu,
        "exception_code={code:#x} exception_pointers={pointers:#x}"
    );
    // Only SIGSEGV has a configurable action in this model. Other signals
    // retain SIG_DFL, and unmapped exceptions also continue the SEH search.
    if u64::from(code as u32) != STATUS_ACCESS_VIOLATION {
        return Ok(ApiExit::Return(u64::from(EXCEPTION_CONTINUE_SEARCH)));
    }
    // UCRT continues searching when it cannot obtain per-thread exception state.
    let Some(base) = state(emu, false) else {
        return Ok(ApiExit::Return(u64::from(EXCEPTION_CONTINUE_SEARCH)));
    };
    let Some(action) = read(emu, base) else {
        return Ok(ApiExit::after_exception(emu));
    };
    if action == SIG_DFL {
        return Ok(ApiExit::Return(u64::from(EXCEPTION_CONTINUE_SEARCH)));
    }
    if action != SIG_IGN {
        if !write(emu, base, SIG_DFL) {
            return Ok(ApiExit::after_exception(emu));
        }
        if action == SIG_DIE {
            return Ok(ApiExit::Return(u64::from(EXCEPTION_EXECUTE_HANDLER)));
        }
        let slot = base + pointer_size(emu);
        let Some(previous) = read(emu, slot) else {
            return Ok(ApiExit::after_exception(emu));
        };
        if !write(emu, slot, pointers) {
            return Ok(ApiExit::after_exception(emu));
        }
        if policy::invoke_callback(emu, "ucrtbase", API, action, [u64::from(SIGSEGV)]).is_none() {
            return Ok(ApiExit::Stopped);
        }
        if !write(emu, slot, previous) {
            return Ok(ApiExit::after_exception(emu));
        }
    }
    Ok(ApiExit::Return(u64::from(EXCEPTION_CONTINUE_EXECUTION32)))
}

windows_exports! {
    Msvcrt, EXPORTS, {
        signal => set_signal_handler(),
        _seh_filter_exe => filter_signal(),
        __pxcptinfoptrs => exception_pointers(),
    }
}
