use super::{data_in, finish, key_path, read_name};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::winapi::environment_store::Encoding;
use crate::winapi::registry::create_path;
use crate::winapi::registry_store::{self as store, REG_SZ, Value};
use crate::windows::constants::errors::*;

pub(crate) fn set_value(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let name = match read_name(emu, call.arg(emu, 1)?, wide) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => return finish(emu, "", error),
    };
    let kind = call.arg_u32(emu, 3)?;
    let data_ptr = call.arg(emu, 4)?;
    let size = call.arg_u32(emu, 5)? as usize;

    let path = match key_path(emu, hkey) {
        Ok(path) => path,
        Err(err) => return finish(emu, &name, err),
    };
    let data = if size == 0 {
        Vec::new()
    } else {
        match emu.maps.try_read_bytes(data_ptr, size) {
            Some(bytes) => bytes.to_vec(),
            None => return finish(emu, &name, ERROR_INVALID_PARAMETER),
        }
    };
    let value = Value {
        kind,
        data: data_in(kind, &data, wide),
    };
    emu.registry.set_value(&path, &name, value);
    let what = format!("{} `{}` type {} ({} bytes)", path, name, kind, size);
    finish(emu, &what, ERROR_SUCCESS)
}

pub(crate) fn set_subkey_value(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    wide: bool,
    legacy: bool,
) -> ApiResult {
    let [key, subkey] = call.args(emu)?;
    let (name, kind, data, size) = if legacy {
        (0, call.arg_u32(emu, 2)?, call.arg(emu, 3)?, 0)
    } else {
        (
            call.arg(emu, 2)?,
            call.arg_u32(emu, 3)?,
            call.arg(emu, 4)?,
            call.arg_u32(emu, 5)?,
        )
    };
    let result = (|| {
        let root = key_path(emu, key)?;
        let subkey = read_name(emu, subkey, wide)?.unwrap_or_default();
        let path = store::join(&root, &subkey);
        let name = read_name(emu, name, wide)?.unwrap_or_default();
        let bytes = if legacy {
            if kind != REG_SZ || data == 0 {
                return Err(ERROR_INVALID_PARAMETER);
            }
            let mut text = Encoding::from_wide(wide).read(emu, data)?;
            text.push(0);
            Encoding::Wide.encode(&text)
        } else if size == 0 {
            Vec::new()
        } else {
            let bytes = emu
                .maps
                .try_read_bytes(data, size as usize)
                .ok_or(ERROR_NOACCESS)?;
            data_in(kind, &bytes, wide)
        };
        if create_path(emu, &path).is_none()
            || !emu
                .registry
                .set_value(&path, &name, Value { kind, data: bytes })
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        Ok(())
    })();
    finish(emu, "", result.err().unwrap_or(ERROR_SUCCESS))
}
