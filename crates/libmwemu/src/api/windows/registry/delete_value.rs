use super::{finish, key_path, read_name};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::winapi::registry_store::join;
use crate::windows::constants::errors::*;

pub(crate) fn delete_registry_value(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    wide: bool,
    has_subkey: bool,
) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let subkey = if has_subkey {
        match read_name(emu, call.arg(emu, 1)?, wide) {
            Ok(value) => value.unwrap_or_default(),
            Err(e) => return finish(emu, "", e),
        }
    } else {
        String::new()
    };
    let name = match read_name(emu, call.arg(emu, if has_subkey { 2 } else { 1 })?, wide) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => return finish(emu, "", error),
    };
    let path = match key_path(emu, hkey) {
        Ok(path) => join(&path, &subkey),
        Err(err) => return finish(emu, &name, err),
    };
    let err = if emu.registry.delete_value(&path, &name) {
        ERROR_SUCCESS
    } else {
        ERROR_FILE_NOT_FOUND
    };
    finish(emu, &format!("{} `{}`", path, name), err)
}
