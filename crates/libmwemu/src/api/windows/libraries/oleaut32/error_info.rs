use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::windows::constants::errors::{E_POINTER, HRESULT_E_INVALID_ARG, S_FALSE, S_OK};

pub(crate) fn get_error_info(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let reserved = call.arg_u32(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let status = if output == 0 || !writable_pointer(emu, output) || !write_pointer(emu, output, 0)
    {
        E_POINTER
    } else if reserved != 0 {
        HRESULT_E_INVALID_ARG
    } else {
        S_FALSE
    };
    log_api!(emu, "reserved={reserved} output={output:#x} => {status:#x}");

    Ok(ApiExit::Return(status))
}

pub(crate) fn set_error_info(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let reserved = call.arg_u32(emu, 0)?;
    let error_info = call.arg(emu, 1)?;
    let status = if reserved != 0 {
        HRESULT_E_INVALID_ARG
    } else if error_info == 0 {
        S_OK
    } else {
        // Holding a guest IErrorInfo would require AddRef and Release on its vtable.
        return Ok(ApiExit::Unsupported);
    };
    log_api!(
        emu,
        "reserved={reserved} error_info={error_info:#x} => {status:#x}"
    );

    Ok(ApiExit::Return(status))
}
