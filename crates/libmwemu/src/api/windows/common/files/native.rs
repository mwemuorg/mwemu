use std::io;

use super::information::{basic_information, remember_created_file};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::FileHandle;
use crate::maps::mem64::Permission;
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::winapi::common::object_manager;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{
    DELETE, GENERIC_READ, IMPERSONATION_LEVEL_IMPERSONATION, SECURITY_DYNAMIC_TRACKING,
    SECURITY_QOS_SIZE,
};

fn read_object(emu: &Emu, object: u64) -> Result<(u64, String, u32), u64> {
    let attributes = object_manager::read_object(emu, object)?;
    if attributes.descriptor != 0
        || attributes.flags & !(OBJ_CASE_INSENSITIVE | OBJ_OPENIF | OBJ_DONT_REPARSE) != 0
    {
        return Err(STATUS_NOT_SUPPORTED);
    }
    // CreateFile supplies default SECURITY_QUALITY_OF_SERVICE even for local
    // files. No server uses it on this path and it grants no extra access.
    let qos = attributes.qos;
    if qos != 0 {
        const LEVEL: u64 = size_of::<u32>() as u64;
        const TRACKING: u64 = 2 * LEVEL;
        const EFFECTIVE_ONLY: u64 = TRACKING + 1;
        if !emu
            .maps
            .can_access_range(qos, SECURITY_QOS_SIZE, Permission::READ)
        {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        if emu.maps.read_dword(qos) != Some(SECURITY_QOS_SIZE as u32) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if emu.maps.read_dword(qos + LEVEL) != Some(IMPERSONATION_LEVEL_IMPERSONATION)
            || emu.maps.read_byte(qos + TRACKING) != Some(SECURITY_DYNAMIC_TRACKING)
            || emu.maps.read_byte(qos + EFFECTIVE_ONLY) != Some(1)
        {
            return Err(STATUS_NOT_SUPPORTED);
        }
    }
    Ok((attributes.root, attributes.name, attributes.flags))
}

fn guest_path(emu: &Emu, root: u64, name: &str) -> Result<String, u64> {
    let path = if root == 0 {
        if !name.starts_with('\\') {
            return Err(STATUS_OBJECT_PATH_SYNTAX_BAD);
        }
        if let Some(dos) = name.strip_prefix(r"\??\") {
            if !matches!(dos.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
                return Err(STATUS_NOT_SUPPORTED);
            }
            dos.to_owned()
        } else if let Some((device, tail)) = name.split_at_checked(SYSTEM_VOLUME_DEVICE.len())
            && device.eq_ignore_ascii_case(SYSTEM_VOLUME_DEVICE)
            && tail.starts_with('\\')
        {
            format!("C:{tail}")
        } else {
            return Err(STATUS_NOT_SUPPORTED);
        }
    } else {
        if name.starts_with('\\') {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if name.contains(':') {
            return Err(STATUS_OBJECT_NAME_INVALID);
        }
        let parent = emu
            .handle_management
            .file_handle(root)
            .ok_or(STATUS_INVALID_HANDLE)?;
        if name.is_empty() {
            return Ok(parent.guest_name().to_owned());
        }
        if !parent.is_dir() {
            return Err(STATUS_OBJECT_PATH_NOT_FOUND);
        }
        format!("{}\\{name}", parent.guest_name().trim_end_matches('\\'))
    };
    if path.split(['\\', '/']).any(|s| matches!(s, "." | "..")) {
        return Err(STATUS_OBJECT_NAME_INVALID);
    }
    Ok(path)
}

fn open_error(error: &io::Error) -> u64 {
    match error.kind() {
        io::ErrorKind::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        io::ErrorKind::NotADirectory => STATUS_OBJECT_PATH_NOT_FOUND,
        io::ErrorKind::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        io::ErrorKind::PermissionDenied => STATUS_ACCESS_DENIED,
        _ => STATUS_INVALID_PARAMETER,
    }
}

pub(crate) fn native_query_attributes(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [object, output] = call.args(emu)?;
    let result = (|| {
        let (root, name, _) = read_object(emu, object)?;
        if name.is_empty() {
            return Err(STATUS_OBJECT_NAME_INVALID);
        }
        let path = guest_path(emu, root, &name)?;
        let metadata = emu
            .guest_file_metadata(&path)
            .map_err(|error| open_error(&error))?;
        let info = basic_information(emu, &path, &metadata);
        if output == 0
            || !emu.maps.validate_write_range(output, info.len() as u64)
            || !emu.maps.write_bytes(output, &info)
        {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        Ok(())
    })();
    let status = result.err().unwrap_or(STATUS_SUCCESS);
    log_api!(emu, "object={object:#x} output={output:#x} => {status:#x}");
    if status == STATUS_NOT_SUPPORTED {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(status))
}

fn open_flags(
    emu: &Emu,
    path: &str,
    options: u32,
    object_flags: u32,
    mut attributes: u32,
    disposition: u32,
) -> Result<u32, u64> {
    const DIRECTORY_OPTIONS: u32 = FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE;
    if options & DIRECTORY_OPTIONS == DIRECTORY_OPTIONS {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if disposition == FILE_OPEN {
        // NT permits opening either type unless the caller restricts it.
        attributes |= FILE_FLAG_BACKUP_SEMANTICS as u32;
    } else if options & FILE_DIRECTORY_FILE != 0 {
        return Err(STATUS_NOT_SUPPORTED);
    }
    if (object_flags & OBJ_DONT_REPARSE != 0 || options & FILE_OPEN_REPARSE_POINT != 0)
        && let Some(fs) = &emu.windows_file_system
        && fs
            .has_reparse_component(path)
            .map_err(|error| open_error(&error))?
    {
        // A reparse-point handle would refer to the link itself. Never open its target instead.
        return Err(if object_flags & OBJ_DONT_REPARSE != 0 {
            STATUS_REPARSE_POINT_ENCOUNTERED
        } else {
            STATUS_NOT_SUPPORTED
        });
    }
    Ok(attributes)
}

pub(crate) fn open_native_file(emu: &mut Emu, call: WindowsAbi, open: bool) -> ApiResult {
    let [
        out,
        access,
        object,
        io,
        allocation,
        attributes,
        share,
        disposition,
        options,
        ea,
        ea_len,
    ] = if open {
        let [out, access, object, io, share, options] = call.args(emu)?;
        [
            out,
            access,
            object,
            io,
            0,
            0,
            share,
            FILE_OPEN as u64,
            options,
            0,
            0,
        ]
    } else {
        call.args(emu)?
    };
    let access = access as u32;
    let attributes = attributes as u32;
    let share = share as u32;
    let disposition = disposition as u32;
    let width = pointer_size(emu);
    let result = (|| {
        if out == 0
            || io == 0
            || !emu.maps.validate_write_range(out, width)
            || !emu.maps.validate_write_range(io, 2 * width)
        {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let (root, native, object_flags) = read_object(emu, object)?;
        let options = options as u32;
        if ea != 0
            || ea_len as u32 != 0
            || allocation != 0
            // Without read sharing this option requires a separate write-access check.
            || (options & FILE_DISALLOW_EXCLUSIVE != 0 && share & FILE_SHARE_READ == 0)
            || options
                & !(FILE_SYNCHRONOUS_IO_ALERT
                    | FILE_SYNCHRONOUS_IO_NONALERT
                    | FILE_NON_DIRECTORY_FILE
                    | FILE_DIRECTORY_FILE
                    // The guest has no backup privilege. Apply the usual access checks.
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_DISALLOW_EXCLUSIVE
                    | FILE_OPEN_REPARSE_POINT)
                != 0
        {
            return Err(STATUS_NOT_SUPPORTED);
        }
        if root == 0
            && (native.eq_ignore_ascii_case(r"\??\NUL")
                || native.eq_ignore_ascii_case(r"\Device\Null"))
        {
            if disposition != FILE_OPEN {
                return Err(STATUS_NOT_SUPPORTED);
            }
            let file = FileHandle::null_device(native, access, attributes, share);
            let handle = emu.handle_management.insert_file_handle(file);
            write_pointer(emu, out, u64::from(handle));
            // The null device completes the create request with zero Information.
            return Ok(0);
        }
        // FILE_EXECUTE and FILE_TRAVERSE share the same access bit.
        let allowed = GENERIC_READ | FILE_GENERIC_READ | FILE_EXECUTE | DELETE;
        if open && access & !allowed != 0 {
            return Err(STATUS_NOT_SUPPORTED);
        }
        if root == 0
            && native.eq_ignore_ascii_case(SYSTEM_VOLUME_DEVICE)
            && options & FILE_DIRECTORY_FILE != 0
        {
            // A trailing separator identifies the root. The volume itself is not a directory.
            return Err(if options & FILE_NON_DIRECTORY_FILE != 0 {
                STATUS_INVALID_PARAMETER
            } else {
                STATUS_NOT_A_DIRECTORY
            });
        }
        // A trailing separator cannot turn an Object Manager directory into a disk directory.
        let directory = native
            .strip_suffix('\\')
            .filter(|path| !path.is_empty())
            .unwrap_or(&native);
        if root == 0
            && [r"\", r"\Device", r"\KnownDlls", r"\KnownDlls32"]
                .iter()
                .any(|name| {
                    directory == *name
                        || (object_flags & OBJ_CASE_INSENSITIVE != 0
                            && directory.eq_ignore_ascii_case(name))
                })
        {
            return Err(STATUS_OBJECT_TYPE_MISMATCH);
        }
        let path = guest_path(emu, root, &native)?;
        let flags = open_flags(emu, &path, options, object_flags, attributes, disposition)?;
        let disp = match disposition {
            FILE_OPEN => OPEN_EXISTING,
            FILE_CREATE => CREATE_NEW,
            FILE_OPEN_IF => OPEN_ALWAYS,
            FILE_OVERWRITE => TRUNCATE_EXISTING,
            FILE_OVERWRITE_IF => CREATE_ALWAYS,
            0 => return Err(STATUS_NOT_SUPPORTED),
            _ => return Err(STATUS_INVALID_PARAMETER),
        };
        let (file, existed) = FileHandle::open(emu, path, access, disp as u32, flags, share)
            .map_err(|error| {
                error
                    .downcast_ref::<io::Error>()
                    .map_or(STATUS_INVALID_PARAMETER, open_error)
            })?;
        remember_created_file(emu, &file, disp as u32, existed);
        if file.is_dir() && options & FILE_NON_DIRECTORY_FILE != 0 {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        if !file.is_dir() && options & FILE_DIRECTORY_FILE != 0 {
            return Err(STATUS_NOT_A_DIRECTORY);
        }
        let info = match disp {
            OPEN_EXISTING => FILE_OPENED,
            TRUNCATE_EXISTING => FILE_OVERWRITTEN,
            CREATE_ALWAYS if existed => FILE_OVERWRITTEN,
            OPEN_ALWAYS if existed => FILE_OPENED,
            _ => FILE_CREATED,
        };
        let handle = emu.handle_management.insert_file_handle(file);
        write_pointer(emu, out, u64::from(handle));
        Ok(info)
    })();
    if result == Err(STATUS_NOT_SUPPORTED) {
        return Ok(ApiExit::Unsupported);
    }
    let status = match result {
        Ok(information) => {
            write_pointer(emu, io, STATUS_SUCCESS);
            write_pointer(emu, io + width, information);
            STATUS_SUCCESS
        }
        Err(status) => status,
    };
    log_api!(
        emu,
        "object={object:#x} access={access:#x} status={status:#x}"
    );
    Ok(ApiExit::Return(status))
}
