use super::finish;
use super::key_path;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::windows::constants::errors::*;

pub(crate) fn query_info_key(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [
        hkey,
        class_ptr,
        class_cch_ptr,
        _,
        subkeys,
        max_subkey,
        max_class,
        values,
        max_value_name,
        max_value,
        security_size,
        time_ptr,
    ] = call.args(emu)?;
    let path = match key_path(emu, hkey) {
        Ok(path) => path,
        Err(err) => return finish(emu, "", err),
    };
    let Some(info) = emu.registry.key_info(&path) else {
        return finish(emu, &path, ERROR_KEY_DELETED);
    };
    // keys carry no class
    if class_ptr != 0 && class_cch_ptr != 0 {
        if wide {
            emu.maps.write_word(class_ptr, 0);
        } else {
            emu.maps.write_byte(class_ptr, 0);
        }
    }
    if class_cch_ptr != 0 {
        emu.maps.write_dword(class_cch_ptr, 0);
    }
    let fields = [
        (subkeys, info.subkeys),
        (max_subkey, info.max_subkey_len),
        (max_class, 0),
        (values, info.values),
        (max_value_name, info.max_value_name_len),
        (max_value, info.max_value_len),
        (security_size, 0),
    ];
    for (ptr, value) in fields {
        if ptr != 0 {
            emu.maps.write_dword(ptr, value);
        }
    }
    if time_ptr != 0 {
        emu.maps.write_qword(time_ptr, 0);
    }
    finish(emu, &path, ERROR_SUCCESS)
}
