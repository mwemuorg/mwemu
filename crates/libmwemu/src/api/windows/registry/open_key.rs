use super::finish;
use super::key_path;
use super::read_name;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::registry_store as store;
use crate::windows::constants::errors::*;

pub(crate) fn open_registry_key(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    wide: bool,
    ex: bool,
) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let sub = match read_name(emu, call.arg(emu, 1)?, wide) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => return finish(emu, "", error),
    };
    let result_ptr = if ex {
        call.arg(emu, 4)?
    } else {
        call.arg(emu, 2)?
    };

    let base = match key_path(emu, hkey) {
        Ok(base) => base,
        Err(err) => return finish(emu, &sub, err),
    };
    let path = store::join(&base, &sub);
    let err = if result_ptr == 0 || !writable_pointer(emu, result_ptr) {
        ERROR_INVALID_PARAMETER
    } else if !emu.registry.key_exists(&path) {
        ERROR_FILE_NOT_FOUND
    } else {
        let handle = emu.handle_management.open_registry_key(path.clone());
        write_pointer(emu, result_ptr, handle as u64);
        ERROR_SUCCESS
    };
    finish(emu, &path, err)
}

pub(crate) fn open_current_user(emu: &mut emu::Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let access = call.arg_u32(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = if output == 0 || !writable_pointer(emu, output) {
        if native {
            STATUS_ACCESS_VIOLATION
        } else {
            ERROR_INVALID_PARAMETER
        }
    } else {
        let handle = emu
            .handle_management
            .open_registry_key_access("HKEY_CURRENT_USER".into(), access);
        write_pointer(emu, output, handle as u64);
        ERROR_SUCCESS
    };
    log_api!(emu, "access=0x{:x}", access);
    Ok(ApiExit::Return(result))
}
