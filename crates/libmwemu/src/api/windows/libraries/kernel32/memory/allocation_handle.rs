use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::heap::owned_size;
use crate::windows::constants::errors::ERROR_INVALID_HANDLE;

pub(crate) fn GlobalHandle(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    log_api!(emu, "heap handle for 0x{:x}", ptr);
    let handle = if owned_size(emu, 0, ptr).is_some() {
        ptr
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        0
    };
    Ok(ApiExit::Return(handle))
}
pub(crate) use GlobalHandle as LocalHandle;
