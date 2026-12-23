//! Named DACLs belong to the guest filesystem. Host permissions remain unchanged.

use std::fs;

use super::entries::copy_dacl;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::file_handle::GuestDacl;
use crate::winapi::common::files::{absolute_guest_path, io_error};
use crate::winapi::common::heap::{heap_allocate, heap_free};
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::common::security_descriptor::{RELATIVE_DESCRIPTOR_SIZE, relative_dacl};
use crate::windows::constants::errors::*;
use crate::windows::constants::security::*;

fn file_name(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    if address == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let path = absolute_guest_path(emu, address, wide)?;
    let host = emu
        .guest_operation_path(&path, true)
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    let metadata = fs::symlink_metadata(host).map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(path)
}

fn status(result: Result<(), u64>) -> ApiResult {
    match result {
        Ok(()) => Ok(ApiExit::Return(ERROR_SUCCESS)),
        Err(ERROR_NOT_SUPPORTED) => Ok(ApiExit::Unsupported),
        Err(error) => Ok(ApiExit::Return(error)),
    }
}

pub(crate) fn set_named_security(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [name, kind, info, _, _, dacl, _] = call.args(emu)?;
    let info = info as u32;
    log_api!(
        emu,
        "object_name={name:#x} object_type={kind} security_information={info:#x} dacl={dacl:#x}"
    );
    const PROTECTION: u32 =
        PROTECTED_DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION;
    if kind as u32 != SE_FILE_OBJECT || info & !PROTECTION != DACL_SECURITY_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    if info & PROTECTION == PROTECTION {
        return Ok(ApiExit::Return(ERROR_INVALID_PARAMETER));
    }
    let result = (|| {
        let path = file_name(emu, name, wide)?;
        let acl = if dacl == 0 {
            None
        } else {
            Some(copy_dacl(emu, dacl)?)
        };
        let fs = emu
            .windows_file_system
            .as_mut()
            .ok_or(ERROR_PATH_NOT_FOUND)?;
        let protected = match info & PROTECTION {
            PROTECTED_DACL_SECURITY_INFORMATION => true,
            UNPROTECTED_DACL_SECURITY_INFORMATION => false,
            _ => fs.file_dacl(&path).is_some_and(|d| d.protected),
        };
        fs.set_file_dacl(&path, GuestDacl { acl, protected });
        Ok(())
    })();
    status(result)
}

pub(crate) fn get_named_security(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [name, kind, info, _, _, dacl, _, descriptor] = call.args(emu)?;
    log_api!(
        emu,
        "object_name={name:#x} object_type={kind} security_information={info:#x} dacl_out={dacl:#x} descriptor_out={descriptor:#x}"
    );
    if kind as u32 != SE_FILE_OBJECT || info as u32 != DACL_SECURITY_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    if descriptor == 0 && dacl == 0 {
        return Ok(ApiExit::Return(ERROR_INVALID_PARAMETER));
    }
    if [dacl, descriptor]
        .into_iter()
        .any(|out| out != 0 && !writable_pointer(emu, out))
    {
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    let result = (|| {
        let path = file_name(emu, name, wide)?;
        let security = emu
            .windows_file_system
            .as_ref()
            .and_then(|fs| fs.file_dacl(&path))
            .ok_or(ERROR_NOT_SUPPORTED)?;
        // The ACL pointer is borrowed from the single LocalFree-owned descriptor.
        let bytes = relative_dacl(security.acl.as_deref(), security.protected);
        let base = heap_allocate(emu, 0, bytes.len() as u64).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        let acl = if bytes.len() > RELATIVE_DESCRIPTOR_SIZE {
            base + RELATIVE_DESCRIPTOR_SIZE as u64
        } else {
            0
        };
        if !emu.maps.write_bytes(base, &bytes)
            || (descriptor != 0 && !write_pointer(emu, descriptor, base))
            || (dacl != 0 && !write_pointer(emu, dacl, acl))
        {
            heap_free(emu, 0, base);
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    if let Err(code) = result
        && code != ERROR_NOT_SUPPORTED
    {
        for out in [descriptor, dacl] {
            if out != 0 && !write_pointer(emu, out, 0) {
                return Ok(ApiExit::Return(ERROR_NOACCESS));
            }
        }
    }
    status(result)
}
