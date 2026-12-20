use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::errors::*;

pub fn LsaNtStatusToWinError(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let status = u64::from(call.arg_u32(emu, 0)?);
    let value = match status {
        STATUS_SUCCESS => ERROR_SUCCESS,
        STATUS_INVALID_PARAMETER => ERROR_INVALID_PARAMETER,
        STATUS_ACCESS_DENIED => ERROR_ACCESS_DENIED,
        STATUS_OBJECT_NAME_NOT_FOUND => ERROR_FILE_NOT_FOUND,
        STATUS_NO_MEMORY => ERROR_NOT_ENOUGH_MEMORY,
        STATUS_INVALID_HANDLE => ERROR_INVALID_HANDLE,
        STATUS_BUFFER_TOO_SMALL => ERROR_INSUFFICIENT_BUFFER,
        STATUS_NOT_IMPLEMENTED => ERROR_INVALID_FUNCTION,
        _ => {
            return Ok(ApiExit::Unsupported);
        }
    };
    log_api!(emu, "status={status:#x} error={value}");
    Ok(ApiExit::Return(value))
}
