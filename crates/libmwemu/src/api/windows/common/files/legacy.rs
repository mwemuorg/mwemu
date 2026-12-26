use std::io;

use super::{absolute_guest_path, file, io_error, seek, transfer};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::{Emu, object_handle::FileHandle};
use crate::winapi::catalog::windows_exports;
use crate::windows::constants::{errors::*, files::*, security::*};

const HFILE_ERROR: u64 = u32::MAX as u64;
const OF_WRITE: u32 = 1;
const OF_READWRITE: u32 = 2;
pub(super) const OF_ACCESS_MASK: u32 = 3;
pub(super) const OF_SHARE_MASK: u32 = 0x70;
const OF_SHARE_EXCLUSIVE: u32 = 0x10;
const OF_SHARE_DENY_WRITE: u32 = 0x20;
const OF_SHARE_DENY_READ: u32 = 0x30;
const OF_SHARE_DENY_NONE: u32 = 0x40;

pub(super) fn open_path(emu: &mut Emu, name: String, mode: u32, create: bool) -> Result<u64, u64> {
    let access = if create {
        GENERIC_READ | GENERIC_WRITE
    } else {
        match mode & OF_ACCESS_MASK {
            0 => GENERIC_READ,
            OF_WRITE => GENERIC_WRITE,
            OF_READWRITE => GENERIC_READ | GENERIC_WRITE,
            _ => return Err(ERROR_INVALID_PARAMETER),
        }
    };
    let share = match mode & OF_SHARE_MASK {
        OF_SHARE_EXCLUSIVE => 0,
        OF_SHARE_DENY_WRITE => FILE_SHARE_READ,
        OF_SHARE_DENY_READ => FILE_SHARE_WRITE,
        0 | OF_SHARE_DENY_NONE => FILE_SHARE_READ | FILE_SHARE_WRITE,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    let disposition = if create { CREATE_ALWAYS } else { OPEN_EXISTING };
    let file = FileHandle::new(
        emu,
        name,
        access,
        disposition as u32,
        FILE_ATTRIBUTE_NORMAL as u32,
        share,
    )
    .map_err(|e| {
        e.downcast_ref::<io::Error>()
            .map_or(ERROR_INVALID_PARAMETER, |e| {
                io_error(e, ERROR_ACCESS_DENIED)
            })
    })?;
    Ok(u64::from(emu.handle_management.insert_file_handle(file)))
}

fn open(emu: &mut Emu, call: WindowsAbi, create: bool) -> ApiResult {
    let pointer = call.arg(emu, 0)?;
    let mode = call.arg_u32(emu, 1)?;
    if create && mode != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let result = absolute_guest_path(emu, pointer, false)
        .and_then(|path| open_path(emu, path, mode, create));
    log_api!(emu, "=> {result:?}");
    let value = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        HFILE_ERROR
    });
    Ok(ApiExit::Return(value))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Close,
    Seek,
    Read,
    Write,
    ReadHuge,
    WriteHuge,
}

fn operation(emu: &mut Emu, call: WindowsAbi, operation: Operation) -> ApiResult {
    let handle = u64::from(call.arg_u32(emu, 0)?);
    let result = match operation {
        Operation::Close => {
            if file(emu, handle).is_ok() && emu.handle_management.close_handle(handle) {
                Ok(0)
            } else {
                Err(ERROR_INVALID_HANDLE)
            }
        }
        Operation::Seek => {
            let distance = call.arg_i32(emu, 1)?;
            let method = call.arg_u32(emu, 2)?;
            seek(emu, handle, i64::from(distance), method, true)
        }
        _ => {
            let buffer = call.arg(emu, 1)?;
            let count = call.arg_u32(emu, 2)?;
            let write = matches!(operation, Operation::Write | Operation::WriteHuge);
            if write && count == 0 {
                file(emu, handle)
                    .and_then(|f| {
                        f.set_end_of_file()
                            .map_err(|e| io_error(&e, ERROR_WRITE_FAULT))
                    })
                    .map(|()| 0)
            } else if matches!(operation, Operation::ReadHuge | Operation::WriteHuge)
                && count > i32::MAX as u32
            {
                Err(ERROR_INVALID_PARAMETER)
            } else {
                transfer(emu, handle, buffer, count as usize, write, None).map(|n| n as u64)
            }
        }
    };
    log_api!(emu, "handle={handle:#x} => {result:?}");
    let value = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        HFILE_ERROR
    });
    Ok(ApiExit::Return(value))
}

windows_exports! {
    Kernel32, KERNEL_ONLY, {
        _lcreat => open(true),
        _lopen => open(false),
        _lclose => operation(Operation::Close),
        _llseek => operation(Operation::Seek),
        _lread => operation(Operation::Read),
        _lwrite => operation(Operation::Write),
        _hread => operation(Operation::ReadHuge),
        _hwrite => operation(Operation::WriteHuge),
    }
}
