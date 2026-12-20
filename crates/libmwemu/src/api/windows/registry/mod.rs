//! Guest registry operations shared by Windows library gateways.

use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::environment_store::Encoding;
use crate::winapi::registry_store::{self as store, Value};
use crate::windows::constants::errors::*;

mod close_key;
mod create_key;
mod delete_key;
mod delete_value;
pub(crate) mod enum_key;
mod enum_value;
mod flush_key;
mod get_value;
pub(crate) mod native;
mod open_key;
mod query_info_key;
pub(crate) mod query_value;
pub(crate) mod remote;
pub(crate) mod set_value;

pub(crate) use close_key::close_key;
pub(crate) use create_key::create_registry_key as create_key;
pub(crate) use delete_key::delete_registry_key as delete_key;
pub(crate) use delete_value::delete_registry_value as delete_value;
pub(crate) use enum_key::enum_key;
pub(crate) use enum_value::enum_value;
pub(crate) use flush_key::flush_key;
pub(crate) use get_value::get_value;
pub(crate) use open_key::{open_current_user, open_registry_key as open_key};
pub(crate) use query_info_key::query_info_key;
pub(crate) use query_value::query_value;
pub use remote::{
    BaseRegCloseKey, BaseRegDeleteKeyEx, BaseRegDeleteValue, BaseRegFlushKey, BaseRegOpenKey,
};
pub(crate) use set_value::set_value;

pub(crate) fn create_path(emu: &mut emu::Emu, path: &str) -> Option<bool> {
    let mut parent = path;
    while !emu.registry.key_exists(parent) {
        parent = parent.rsplit_once('\\')?.0;
    }
    let created = emu.registry.create_key(path)?;
    if created {
        emu.handle_management.registry_names_changed(parent);
    }
    Some(created)
}

const REG_CREATED_NEW_KEY: u32 = 1;
const REG_OPENED_EXISTING_KEY: u32 = 2;

fn read_name(emu: &emu::Emu, ptr: u64, wide: bool) -> Result<Option<String>, u64> {
    if ptr == 0 {
        return Ok(None);
    }
    let units = Encoding::from_wide(wide).read(emu, ptr)?;
    String::from_utf16(&units)
        .map(Some)
        .map_err(|_| ERROR_INVALID_PARAMETER)
}

fn key_path(emu: &emu::Emu, hkey: u64) -> Result<String, u64> {
    if let Some(path) = store::predefined_path(hkey) {
        return Ok(path.to_owned());
    }
    let path = emu
        .handle_management
        .registry_key(hkey)
        .ok_or(ERROR_INVALID_HANDLE)?;
    if emu.registry.key_exists(path) {
        Ok(path.to_owned())
    } else {
        Err(ERROR_KEY_DELETED)
    }
}

fn finish(emu: &mut emu::Emu, what: &str, err: u64) -> ApiResult {
    log_api!(emu, "{} = {}", what, err);
    Ok(ApiExit::Return(err))
}

fn is_string(kind: u32) -> bool {
    matches!(
        kind,
        store::REG_SZ | store::REG_EXPAND_SZ | store::REG_MULTI_SZ
    )
}

/// Data as the caller passed it, converted to the stored form.
fn data_in(kind: u32, data: &[u8], wide: bool) -> Vec<u8> {
    if wide || !is_string(kind) {
        return data.to_vec();
    }
    data.iter()
        .flat_map(|b| Encoding::Ansi.decode_byte(*b).to_le_bytes())
        .collect()
}

/// Stored data in the form the caller reads.
fn data_out(value: &Value, wide: bool) -> Vec<u8> {
    if wide || !is_string(value.kind) {
        return value.data.clone();
    }
    let words: Vec<_> = value
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    Encoding::Ansi.encode(&words)
}

/// Copy `data` to an optional (lpData, lpcbData) pair.
fn write_data(emu: &mut emu::Emu, data_ptr: u64, size_ptr: u64, data: &[u8]) -> u64 {
    if size_ptr == 0 {
        return if data_ptr == 0 {
            ERROR_SUCCESS
        } else {
            ERROR_INVALID_PARAMETER
        };
    }
    let Some(capacity) = emu.maps.read_dword(size_ptr) else {
        return ERROR_NOACCESS;
    };
    if !emu.maps.write_dword(size_ptr, data.len() as u32) {
        return ERROR_NOACCESS;
    }
    if data_ptr == 0 {
        return ERROR_SUCCESS;
    }
    if data.len() > capacity as usize {
        return ERROR_MORE_DATA;
    }
    if emu.maps.write_bytes(data_ptr, data) {
        ERROR_SUCCESS
    } else {
        ERROR_NOACCESS
    }
}

/// Copy a name to a buffer of `*cch_ptr` characters; on success `*cch_ptr`
/// is the length without the terminator.
fn write_name(emu: &mut emu::Emu, ptr: u64, cch_ptr: u64, name: &str, wide: bool) -> u64 {
    if ptr == 0 || cch_ptr == 0 {
        return ERROR_INVALID_PARAMETER;
    }
    let Some(capacity) = emu.maps.read_dword(cch_ptr) else {
        return ERROR_NOACCESS;
    };
    let encoding = Encoding::from_wide(wide);
    let encoded = encoding.terminated(&name.encode_utf16().collect::<Vec<_>>());
    let units = encoded.len() / encoding.width();
    if units > capacity as usize {
        return ERROR_MORE_DATA;
    }
    if !emu.maps.validate_write_range(cch_ptr, 4) || !emu.maps.write_bytes(ptr, &encoded) {
        return ERROR_NOACCESS;
    }
    emu.maps.write_dword(cch_ptr, (units - 1) as u32);
    ERROR_SUCCESS
}

/// RRF_RT_* bit that admits `kind`.
fn type_flag(kind: u32) -> u32 {
    match kind {
        store::REG_NONE => 0x01,
        store::REG_SZ => 0x02,
        store::REG_EXPAND_SZ => 0x04,
        store::REG_BINARY => 0x08,
        store::REG_DWORD => 0x10,
        store::REG_MULTI_SZ => 0x20,
        store::REG_QWORD => 0x40,
        _ => 0,
    }
}

windows_exports! {
    Advapi32, EXPORTS, {
        RegCloseKey => close_key(),
        RegEnumKeyExA => enum_key(false),
        RegEnumKeyExW => enum_key(true),
        RegEnumValueA => enum_value(false),
        RegEnumValueW => enum_value(true),
        RegFlushKey => flush_key(),
        RegGetValueA => get_value(false),
        RegGetValueW => get_value(true),
        RegOpenCurrentUser => open_current_user(false),
        RegQueryInfoKeyA => query_info_key(false),
        RegQueryInfoKeyW => query_info_key(true),
        RegQueryValueExA => query_value(false),
        RegQueryValueExW => query_value(true),
        RegSetValueExA => set_value(false),
        RegSetValueExW => set_value(true),
        RegCreateKeyExA => create_key(false, true),
        RegCreateKeyExW => create_key(true, true),
        RegDeleteKeyExA => delete_key(false, false),
        RegDeleteKeyExW => delete_key(true, false),
        RegDeleteTreeA => delete_key(false, true),
        RegDeleteTreeW => delete_key(true, true),
        RegDeleteValueA => delete_value(false, false),
        RegDeleteValueW => delete_value(true, false),
        RegOpenKeyExA => open_key(false, true),
        RegOpenKeyExW => open_key(true, true),
    }
}

windows_exports! {
    Advapi32, ADVAPI_ONLY, {
        RegCreateKeyA => create_key(false, false),
        RegCreateKeyW => create_key(true, false),
        RegDeleteKeyA => delete_key(false, false),
        RegDeleteKeyW => delete_key(true, false),
        RegDeleteKeyValueA => delete_value(false, true),
        RegDeleteKeyValueW => delete_value(true, true),
        RegOpenKeyA => open_key(false, false),
        RegOpenKeyW => open_key(true, false),
    }
}
