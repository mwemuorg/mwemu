use super::{finish, key_path, write_name};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

pub(crate) fn enum_key(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let index = call.arg_u32(emu, 1)? as usize;
    let name_ptr = call.arg(emu, 2)?;
    let cch_ptr = call.arg(emu, 3)?;
    let class_cch_ptr = call.arg(emu, 6)?;
    let time_ptr = call.arg(emu, 7)?;

    let path = match key_path(emu, hkey) {
        Ok(path) => path,
        Err(err) => return finish(emu, "", err),
    };
    let what = format!("{} #{}", path, index);
    let Some(name) = emu.registry.subkeys(&path).into_iter().nth(index) else {
        return finish(emu, &what, ERROR_NO_MORE_ITEMS);
    };
    let err = write_name(emu, name_ptr, cch_ptr, &name, wide);
    if err == ERROR_SUCCESS {
        // keys carry no class
        if class_cch_ptr != 0 {
            emu.maps.write_dword(class_cch_ptr, 0);
        }
        if time_ptr != 0 {
            emu.maps.write_qword(time_ptr, 0);
        }
    }
    finish(emu, &format!("{} = {}", what, name), err)
}

pub(crate) fn enum_legacy(emu: &mut emu::Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let [key, index, output, capacity] = call.args(emu)?;
    let result = (|| {
        let path = key_path(emu, key)?;
        let item = emu
            .registry
            .subkeys(&path)
            .into_iter()
            .nth(index as u32 as usize)
            .ok_or(ERROR_NO_MORE_ITEMS)?;
        let data = encoding.terminated(&item.encode_utf16().collect::<Vec<_>>());
        if data.len() / encoding.width() > capacity as u32 as usize {
            return Err(ERROR_MORE_DATA);
        }
        if output == 0
            || !emu.maps.validate_write_range(output, data.len() as u64)
            || !emu.maps.write_bytes(output, &data)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    finish(emu, "", result.err().unwrap_or(ERROR_SUCCESS))
}
