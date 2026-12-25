//! Named NT directories and symbolic links shared by Windows imports and system calls.

use std::mem::offset_of;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::maps::mem64::Permission;
use crate::winapi::common::memory::{pointer_size, read_pointer, writable_pointer, write_pointer};
use crate::winapi::common::ntdll::{ObjectAttributes, read_unicode_string};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::SYSTEM_VOLUME_DEVICE;
use crate::windows::constants::process::OBJ_CASE_INSENSITIVE;
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, MAXIMUM_ALLOWED,
};

const DIRECTORY_TRAVERSE: u32 = 0x0002;
const SYMBOLIC_LINK_QUERY: u32 = 0x0001;

pub(crate) struct NamedObject {
    pub root: u64,
    pub name: String,
    pub flags: u32,
    pub descriptor: u64,
    pub qos: u64,
}

fn object_name<P>(emu: &Emu, object: u64) -> Result<NamedObject, u64> {
    let length = size_of::<ObjectAttributes<P>>();
    if object == 0 || !emu.maps.can_access_range(object, length, Permission::READ) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    if emu.maps.read_dword(object) != Some(length as u32) {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let pointer =
        |offset: usize| read_pointer(emu, object + offset as u64).ok_or(STATUS_ACCESS_VIOLATION);
    let flags = emu
        .maps
        .read_dword(object + offset_of!(ObjectAttributes<P>, attributes) as u64)
        .ok_or(STATUS_ACCESS_VIOLATION)?;
    let root = pointer(offset_of!(ObjectAttributes<P>, root))?;
    let name = pointer(offset_of!(ObjectAttributes<P>, name))?;
    Ok(NamedObject {
        root,
        name: read_unicode_string(emu, name)?,
        flags,
        descriptor: pointer(offset_of!(ObjectAttributes<P>, descriptor))?,
        qos: pointer(offset_of!(ObjectAttributes<P>, qos))?,
    })
}

pub(crate) fn read_object(emu: &Emu, object: u64) -> Result<NamedObject, u64> {
    if emu.cfg.arch.is_64bits() {
        object_name::<u64>(emu, object)
    } else {
        object_name::<u32>(emu, object)
    }
}

fn allows(access: u32, right: u32, generic: u32) -> bool {
    access & (right | generic | MAXIMUM_ALLOWED | GENERIC_ALL) != 0
}

pub(crate) fn known_dll_directory(emu: &Emu, handle: u64) -> Result<bool, u64> {
    match emu.handle_management.native_object(handle) {
        Some(NativeObject::KnownDllDirectory { access, wow64 }) => {
            if allows(access, DIRECTORY_TRAVERSE, GENERIC_EXECUTE) {
                Ok(wow64)
            } else {
                Err(STATUS_ACCESS_DENIED)
            }
        }
        None if emu.known_dll_dir_handles.contains(&handle) => Ok(false),
        _ => Err(STATUS_INVALID_HANDLE),
    }
}

fn resolve(
    emu: &Emu,
    attributes: NamedObject,
    link: bool,
    access: u32,
) -> Result<NativeObject, u64> {
    let NamedObject {
        root, name, flags, ..
    } = attributes;
    let equals = |expected: &str| {
        if flags & OBJ_CASE_INSENSITIVE != 0 {
            name.eq_ignore_ascii_case(expected)
        } else {
            name == expected
        }
    };
    if root != 0 {
        let wow64 = known_dll_directory(emu, root)?;
        return (link && equals("KnownDllPath"))
            .then_some(NativeObject::KnownDllPath { wow64, access })
            .ok_or(STATUS_OBJECT_NAME_NOT_FOUND);
    }
    if !name.starts_with('\\') {
        return Err(STATUS_OBJECT_PATH_SYNTAX_BAD);
    }
    if link && (equals(r"\??\C:") || equals(r"\GLOBAL??\C:") || equals(r"\DosDevices\C:")) {
        return Ok(NativeObject::SystemVolumeLink { access });
    }
    let (native, wow64) = if link {
        (r"\KnownDlls\KnownDllPath", r"\KnownDlls32\KnownDllPath")
    } else {
        (r"\KnownDlls", r"\KnownDlls32")
    };
    if !equals(native) && !equals(wow64) {
        return Err(STATUS_OBJECT_NAME_NOT_FOUND);
    }
    let wow64 = equals(wow64);
    Ok(if link {
        NativeObject::KnownDllPath { wow64, access }
    } else {
        NativeObject::KnownDllDirectory { wow64, access }
    })
}

pub(crate) fn open(emu: &mut Emu, call: WindowsAbi, link: bool) -> ApiResult {
    let [out, access, attributes] = call.args(emu)?;
    log_api!(
        emu,
        "output={out:#x} access={access:#x} attributes={attributes:#x}"
    );
    if !writable_pointer(emu, out) {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    let result =
        read_object(emu, attributes).and_then(|object| resolve(emu, object, link, access as u32));
    let object = match result {
        Ok(object) => object,
        Err(status) => return Ok(ApiExit::Return(status)),
    };
    let handle = emu.handle_management.insert_native_object(object);
    if !write_pointer(emu, out, handle) {
        emu.handle_management.close_handle(handle);
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    Ok(ApiExit::Return(STATUS_SUCCESS))
}

pub(crate) fn query_link(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, descriptor, returned] = call.args(emu)?;
    log_api!(
        emu,
        "handle={handle:#x} descriptor={descriptor:#x} returned={returned:#x}"
    );
    let status = link_information(emu, handle, descriptor, returned);
    Ok(ApiExit::Return(status))
}

fn link_information(emu: &mut Emu, handle: u64, descriptor: u64, returned: u64) -> u64 {
    let width = pointer_size(emu);
    let target = match emu.handle_management.native_object(handle) {
        Some(NativeObject::SystemVolumeLink { access }) => {
            if !allows(access, SYMBOLIC_LINK_QUERY, GENERIC_READ) {
                return STATUS_ACCESS_DENIED;
            }
            SYSTEM_VOLUME_DEVICE
        }
        Some(NativeObject::KnownDllPath { wow64, access }) => {
            if !allows(access, SYMBOLIC_LINK_QUERY, GENERIC_READ) {
                return STATUS_ACCESS_DENIED;
            }
            if wow64 {
                r"C:\Windows\SysWOW64"
            } else {
                r"C:\Windows\System32"
            }
        }
        None => match emu.symbolic_link_targets.get(&handle) {
            Some(target) if !target.is_empty() => target.as_str(),
            _ => return STATUS_INVALID_HANDLE,
        },
        _ => return STATUS_INVALID_HANDLE,
    };
    let bytes: Vec<u8> = target.encode_utf16().flat_map(u16::to_le_bytes).collect();
    if !emu
        .maps
        .can_access_range(descriptor, (2 * width) as usize, Permission::READ)
        || !emu.maps.validate_write_range(descriptor, 2)
        || (returned != 0 && !emu.maps.validate_write_range(returned, 4))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(maximum) = emu.maps.read_word(descriptor + 2) else {
        return STATUS_ACCESS_VIOLATION;
    };
    if bytes.len() > usize::from(maximum) {
        if returned != 0 && !emu.maps.write_dword(returned, bytes.len() as u32) {
            return STATUS_ACCESS_VIOLATION;
        }
        return STATUS_BUFFER_TOO_SMALL;
    }
    let Some(buffer) = read_pointer(emu, descriptor + width) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let terminator_fits = bytes.len() + 2 <= usize::from(maximum);
    let written = bytes.len() + if terminator_fits { 2 } else { 0 };
    if !emu.maps.validate_write_range(buffer, written as u64)
        || !emu.maps.write_bytes(buffer, &bytes)
        || (terminator_fits && !emu.maps.write_word(buffer + bytes.len() as u64, 0))
        || !emu.maps.write_word(descriptor, bytes.len() as u16)
        || (returned != 0 && !emu.maps.write_dword(returned, written as u32))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    STATUS_SUCCESS
}
