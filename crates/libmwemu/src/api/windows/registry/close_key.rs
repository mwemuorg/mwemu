use super::finish;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::winapi::registry_store as store;
use crate::windows::constants::errors::*;

pub(crate) fn close_key(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let err = if store::predefined_path(hkey).is_some()
        || emu.handle_management.close_registry_key(hkey)
    {
        ERROR_SUCCESS
    } else {
        ERROR_INVALID_HANDLE
    };
    finish(emu, &format!("0x{:x}", hkey), err)
}
