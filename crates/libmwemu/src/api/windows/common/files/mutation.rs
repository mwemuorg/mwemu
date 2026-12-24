use std::path::Path;
use std::{fs, io};

use tempfile::NamedTempFile;

use super::cleanup::MAX_CREATED_ENTRIES;
use super::information::path_identity;
use super::{absolute_guest_path, io_error};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::security;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;

#[derive(Clone, Copy)]
enum Operation {
    CreateDirectory,
    RemoveDirectory,
    DeleteFile,
    Copy,
    Move,
}

fn copy(source: &Path, dest: &Path, replace: bool) -> io::Result<()> {
    let input = fs::File::open(source)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if let Ok(existing) = fs::symlink_metadata(dest) {
        if !replace {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !existing.is_file() || existing.permissions().readonly() || source == dest {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let mut temp = NamedTempFile::new_in(dest.parent().ok_or(io::ErrorKind::NotADirectory)?)?;
    io::copy(&mut &input, temp.as_file_mut())?;
    temp.as_file().set_permissions(metadata.permissions())?;
    if replace {
        temp.persist(dest)
    } else {
        temp.persist_noclobber(dest)
    }
    .map_err(|e| e.error)?;
    Ok(())
}

pub(crate) fn unlink(emu: &mut Emu, name: &str, directory: bool) -> Result<(), u64> {
    let operation = if directory {
        Operation::RemoveDirectory
    } else {
        Operation::DeleteFile
    };
    mutate(emu, operation, name, None, false)
}

pub(crate) fn rename(emu: &mut Emu, from: u64, to: u64) -> Result<(), u64> {
    let source = absolute_guest_path(emu, from, true)?;
    let destination = absolute_guest_path(emu, to, true)?;
    mutate(emu, Operation::Move, &source, Some(&destination), false)
}

fn mutate(
    emu: &mut Emu,
    op: Operation,
    from: &str,
    to: Option<&str>,
    replace: bool,
) -> Result<(), u64> {
    let path = emu
        .guest_operation_path(from, !matches!(op, Operation::Copy))
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    let result = match op {
        Operation::CreateDirectory => fs::create_dir(&path).inspect(|_| {
            if let Some(fs) = emu.windows_file_system.as_mut()
                && fs.created_entries.len() < MAX_CREATED_ENTRIES
                && let Ok(id) = path_identity(&path)
            {
                fs.created_entries.insert(from.to_lowercase(), id);
            }
        }),
        Operation::RemoveDirectory => fs::remove_dir(path),
        Operation::DeleteFile => fs::remove_file(path),
        Operation::Copy | Operation::Move => {
            let dest = emu
                .guest_operation_path(to.ok_or(ERROR_INVALID_PARAMETER)?, true)
                .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
            if matches!(op, Operation::Copy) {
                copy(&path, &dest, replace)
            } else if !replace
                && dest
                    .try_exists()
                    .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?
            {
                return Err(ERROR_ALREADY_EXISTS);
            } else {
                fs::rename(path, dest)
            }
        }
    };
    if result.is_ok()
        && let Some(fs) = emu.windows_file_system.as_mut()
    {
        if let Some(destination) = to {
            fs.set_file_attributes(destination, fs.file_attributes(from));
        }
        if matches!(
            op,
            Operation::DeleteFile | Operation::RemoveDirectory | Operation::Move
        ) {
            fs.created_entries.remove(&from.to_lowercase());
            fs.set_file_attributes(from, None);
            let dacl = fs.remove_file_dacl(from);
            if let Some(destination) = to {
                fs.remove_file_dacl(destination);
                if let Some(dacl) = dacl {
                    fs.set_file_dacl(destination, dacl);
                }
            }
        }
    }
    result.map_err(|e| match (op, e.kind()) {
        (Operation::CreateDirectory, io::ErrorKind::AlreadyExists) => ERROR_ALREADY_EXISTS,
        (Operation::RemoveDirectory, io::ErrorKind::NotFound) => ERROR_PATH_NOT_FOUND,
        (Operation::RemoveDirectory, io::ErrorKind::NotADirectory) => ERROR_DIRECTORY,
        _ => io_error(&e, ERROR_ACCESS_DENIED),
    })
}

fn mutate_file(
    emu: &mut Emu,
    call: WindowsAbi,
    wide: bool,
    extended: bool,
    op: Operation,
) -> ApiResult {
    let from = call.arg(emu, 0)?;
    let mut to = None;
    let mut replace = false;
    match op {
        Operation::CreateDirectory => {}
        Operation::DeleteFile | Operation::RemoveDirectory => {}
        Operation::Copy | Operation::Move => {
            let dest = call.arg(emu, 1)?;
            if extended && matches!(op, Operation::Copy) {
                let callback = call.arg(emu, 2)?;
                let cancel = call.arg(emu, 4)?;
                let flags = call.arg_u32(emu, 5)?;
                if callback != 0 || cancel != 0 || flags & !COPY_FILE_FAIL_IF_EXISTS != 0 {
                    return Ok(ApiExit::Unsupported);
                }
                replace = flags & COPY_FILE_FAIL_IF_EXISTS == 0;
            } else if matches!(op, Operation::Copy) {
                replace = call.arg_u32(emu, 2)? == 0;
            } else if extended {
                let flags = call.arg_u32(emu, 2)?;
                if flags == MOVEFILE_DELAY_UNTIL_REBOOT
                    && dest == 0
                    && from != 0
                    && security::desktop_admin() == Some(false)
                {
                    // The desktop token cannot enqueue a deletion for the next boot.
                    log_api!(emu, "source={from:#x} flags={flags:#x} access denied");
                    emu.set_last_error(ERROR_ACCESS_DENIED);
                    return Ok(ApiExit::Return(0));
                }
                if flags & !MOVEFILE_REPLACE_EXISTING != 0 {
                    return Ok(ApiExit::Unsupported);
                }
                replace = flags & MOVEFILE_REPLACE_EXISTING != 0;
            }
            to = Some(absolute_guest_path(emu, dest, wide));
        }
    };
    let result = absolute_guest_path(emu, from, wide)
        .and_then(|from| mutate(emu, op, &from, to.transpose()?.as_deref(), replace));
    log_api!(emu, "=> {result:?}");
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

windows_exports! {
    Kernel32, EXPORTS, {
        CreateDirectoryA => mutate_file(false, false, Operation::CreateDirectory),
        CreateDirectoryW => mutate_file(true, false, Operation::CreateDirectory),
        RemoveDirectoryA => mutate_file(false, false, Operation::RemoveDirectory),
        RemoveDirectoryW => mutate_file(true, false, Operation::RemoveDirectory),
        DeleteFileA => mutate_file(false, false, Operation::DeleteFile),
        DeleteFileW => mutate_file(true, false, Operation::DeleteFile),
        CopyFileA => mutate_file(false, false, Operation::Copy),
        CopyFileW => mutate_file(true, false, Operation::Copy),
        CopyFileExA => mutate_file(false, true, Operation::Copy),
        CopyFileExW => mutate_file(true, true, Operation::Copy),
        MoveFileA => mutate_file(false, false, Operation::Move),
        MoveFileW => mutate_file(true, false, Operation::Move),
        MoveFileExA => mutate_file(false, true, Operation::Move),
        MoveFileExW => mutate_file(true, true, Operation::Move),
    }
}

windows_exports! {
    Kernel32, BASE_ONLY, {
        CreateDirectoryFromAppW => mutate_file(true, false, Operation::CreateDirectory),
        RemoveDirectoryFromAppW => mutate_file(true, false, Operation::RemoveDirectory),
        DeleteFileFromAppW => mutate_file(true, false, Operation::DeleteFile),
        CopyFileFromAppW => mutate_file(true, false, Operation::Copy),
        MoveFileFromAppW => mutate_file(true, false, Operation::Move),
    }
}
