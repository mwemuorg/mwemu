use super::{data_out, finish, key_path, read_name, write_data};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::winapi::registry_store::{REG_SZ, join};
use crate::windows::constants::errors::*;

pub(crate) fn query_value(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let name = match read_name(emu, call.arg(emu, 1)?, wide) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => return finish(emu, "", error),
    };
    let type_ptr = call.arg(emu, 3)?;
    let data_ptr = call.arg(emu, 4)?;
    let size_ptr = call.arg(emu, 5)?;

    let path = match key_path(emu, hkey) {
        Ok(path) => path,
        Err(err) => return finish(emu, &name, err),
    };
    let what = format!("{} `{}`", path, name);
    let Some(value) = emu.registry.get_value(&path, &name) else {
        return finish(emu, &what, ERROR_FILE_NOT_FOUND);
    };
    if type_ptr != 0 {
        emu.maps.write_dword(type_ptr, value.kind);
    }
    let err = write_data(emu, data_ptr, size_ptr, &data_out(&value, wide));
    finish(emu, &what, err)
}

pub(crate) fn query_default(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [key, sub, output, size] = call.args(emu)?;
    let result = (|| {
        let parent = key_path(emu, key)?;
        let path = join(&parent, &read_name(emu, sub, wide)?.unwrap_or_default());
        if !emu.registry.key_exists(&path) {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        let data = match emu.registry.get_value(&path, "") {
            Some(v) if v.kind == REG_SZ => data_out(&v, wide),
            Some(_) => return Err(ERROR_INVALID_DATA),
            None => vec![0; if wide { 2 } else { 1 }],
        };
        Ok(write_data(emu, output, size, &data))
    })();
    finish(emu, "", result.unwrap_or_else(|error| error))
}
