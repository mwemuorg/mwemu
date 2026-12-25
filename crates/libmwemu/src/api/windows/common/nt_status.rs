//! NTSTATUS conversion for the RTL and LSA exports.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::errors::*;
use crate::windows::structures::{TEB, TEB64};

const HRESULT_NT_ERROR_MASK: u32 = 0xf000_0000;
const HRESULT_NT_ERROR: u32 = 0xd000_0000;
const CUSTOMER: u32 = 1 << 29;
const HRESULT_FROM_WIN32: u32 = 0x8007;
const NTSTATUS_FROM_WIN32: u32 = 0xc007;
const NTSTATUS_FROM_DOS: u32 = 0xc001;

fn last_status_address(emu: &Emu) -> Option<u64> {
    let offset = if emu.cfg.arch.is_64bits() {
        TEB64::LAST_STATUS_VALUE_OFFSET
    } else {
        TEB::LAST_STATUS_VALUE_OFFSET
    };
    emu.windows_teb()?.checked_add(offset)
}

pub(crate) fn last_status(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let Some(value) = last_status_address(emu).and_then(|address| emu.maps.read_dword(address))
    else {
        return Ok(ApiExit::Unsupported);
    };
    log_api!(emu, "status={value:#x}");
    Ok(ApiExit::Return(value as u64))
}

pub(crate) fn to_win32(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let status = call.arg_u32(emu, 0)?;
    if let Some(address) = last_status_address(emu)
        && !emu.maps.write_dword(address, status)
    {
        return Ok(ApiExit::Unsupported);
    }
    Ok(convert(emu, status))
}

pub(crate) fn to_win32_no_teb(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let status = call.arg_u32(emu, 0)?;
    Ok(convert(emu, status))
}

fn convert(emu: &mut Emu, status: u32) -> ApiExit {
    let error = error_code(status);
    log_api!(emu, "status={status:#x} error={error}");
    ApiExit::Return(error)
}

fn error_code(status: u32) -> u64 {
    if status & CUSTOMER != 0 {
        return status as u64;
    }
    let status = if status & HRESULT_NT_ERROR_MASK == HRESULT_NT_ERROR {
        status & !(FACILITY_NT_BIT as u32)
    } else {
        status
    };
    if matches!(
        status >> u16::BITS,
        NTSTATUS_FROM_DOS | HRESULT_FROM_WIN32 | NTSTATUS_FROM_WIN32
    ) {
        return (status & u16::MAX as u32) as u64;
    }
    match status {
        STATUS_BREAKPOINT
        | STATUS_SINGLE_STEP
        | STATUS_ILLEGAL_INSTRUCTION
        | STATUS_NONCONTINUABLE_EXCEPTION
        | STATUS_INVALID_DISPOSITION
        | STATUS_INTEGER_DIVIDE_BY_ZERO
        | STATUS_PRIVILEGED_INSTRUCTION => status as u64,
        STATUS_UNWIND => ERROR_UNWIND,
        STATUS_BAD_STACK => ERROR_BAD_STACK,
        STATUS_INVALID_UNWIND_TARGET => ERROR_INVALID_UNWIND_TARGET,
        STATUS_INTEGER_OVERFLOW => ERROR_ARITHMETIC_OVERFLOW,
        _ => match status as u64 {
            STATUS_SUCCESS => ERROR_SUCCESS,
            STATUS_TIMEOUT => ERROR_TIMEOUT,
            STATUS_PENDING => ERROR_IO_PENDING,
            STATUS_OBJECT_NAME_EXISTS => ERROR_OBJECT_NAME_EXISTS,
            STATUS_IMAGE_NOT_AT_BASE => ERROR_IMAGE_NOT_AT_BASE,
            STATUS_DATATYPE_MISALIGNMENT | STATUS_ACCESS_VIOLATION => ERROR_NOACCESS,
            STATUS_BUFFER_OVERFLOW => ERROR_MORE_DATA,
            STATUS_NO_MORE_FILES => ERROR_NO_MORE_FILES,
            STATUS_PARTIAL_COPY => ERROR_PARTIAL_COPY,
            STATUS_NO_MORE_ENTRIES => ERROR_NO_MORE_ITEMS,
            STATUS_UNSUCCESSFUL => ERROR_GEN_FAILURE,
            STATUS_NOT_IMPLEMENTED | STATUS_INVALID_DEVICE_REQUEST => ERROR_INVALID_FUNCTION,
            STATUS_INVALID_INFO_CLASS
            | STATUS_INVALID_CID
            | STATUS_INVALID_PARAMETER
            | STATUS_INVALID_PAGE_PROTECTION
            | STATUS_SECTION_PROTECTION
            | STATUS_INVALID_PARAMETER_1
            | STATUS_INVALID_PARAMETER_2
            | STATUS_INVALID_PARAMETER_3
            | STATUS_INVALID_PARAMETER_4 => ERROR_INVALID_PARAMETER,
            STATUS_INFO_LENGTH_MISMATCH => ERROR_BAD_LENGTH,
            STATUS_INVALID_HANDLE | STATUS_OBJECT_TYPE_MISMATCH | STATUS_FILE_CLOSED => {
                ERROR_INVALID_HANDLE
            }
            STATUS_NO_SUCH_DEVICE => ERROR_NO_SUCH_DEVICE,
            STATUS_NO_MEDIA_IN_DEVICE | STATUS_DEVICE_NOT_READY => ERROR_NOT_READY,
            STATUS_DEVICE_BUSY => ERROR_BUSY,
            STATUS_MEDIA_WRITE_PROTECTED => ERROR_WRITE_PROTECT,
            STATUS_DISK_FULL => ERROR_DISK_FULL,
            STATUS_NO_SUCH_FILE | STATUS_OBJECT_NAME_NOT_FOUND => ERROR_FILE_NOT_FOUND,
            STATUS_END_OF_FILE => ERROR_HANDLE_EOF,
            STATUS_NO_MEMORY => ERROR_NOT_ENOUGH_MEMORY,
            STATUS_CONFLICTING_ADDRESSES
            | STATUS_NOT_MAPPED_VIEW
            | STATUS_NOT_COMMITTED
            | STATUS_MEMORY_NOT_ALLOCATED => ERROR_INVALID_ADDRESS,
            STATUS_ACCESS_DENIED
            | STATUS_THREAD_IS_TERMINATING
            | STATUS_PROCESS_IS_TERMINATING
            | STATUS_DELETE_PENDING
            | STATUS_CANNOT_DELETE
            | STATUS_FILE_IS_A_DIRECTORY => ERROR_ACCESS_DENIED,
            STATUS_BUFFER_TOO_SMALL => ERROR_INSUFFICIENT_BUFFER,
            STATUS_OBJECT_NAME_INVALID => ERROR_INVALID_NAME,
            STATUS_OBJECT_NAME_COLLISION => ERROR_ALREADY_EXISTS,
            STATUS_OBJECT_PATH_NOT_FOUND => ERROR_PATH_NOT_FOUND,
            STATUS_OBJECT_PATH_INVALID | STATUS_OBJECT_PATH_SYNTAX_BAD => ERROR_BAD_PATHNAME,
            STATUS_SHARING_VIOLATION => ERROR_SHARING_VIOLATION,
            STATUS_FILE_LOCK_CONFLICT | STATUS_LOCK_NOT_GRANTED => ERROR_LOCK_VIOLATION,
            STATUS_TOO_MANY_OPENED_FILES => ERROR_TOO_MANY_OPEN_FILES,
            STATUS_DIRECTORY_NOT_EMPTY => ERROR_DIR_NOT_EMPTY,
            STATUS_PRIVILEGE_NOT_HELD => ERROR_PRIVILEGE_NOT_HELD,
            STATUS_INVALID_IMAGE_FORMAT => ERROR_BAD_EXE_FORMAT,
            STATUS_NO_TOKEN => ERROR_NO_TOKEN,
            STATUS_FILE_INVALID => ERROR_FILE_INVALID,
            STATUS_PIPE_BUSY | STATUS_PIPE_NOT_AVAILABLE => ERROR_PIPE_BUSY,
            STATUS_INVALID_PIPE_STATE => ERROR_BAD_PIPE,
            STATUS_PIPE_DISCONNECTED => ERROR_PIPE_NOT_CONNECTED,
            STATUS_PIPE_CLOSING => ERROR_NO_DATA,
            STATUS_PIPE_CONNECTED => ERROR_PIPE_CONNECTED,
            STATUS_PIPE_LISTENING => ERROR_PIPE_LISTENING,
            STATUS_PIPE_BROKEN => ERROR_BROKEN_PIPE,
            STATUS_IO_TIMEOUT => ERROR_SEM_TIMEOUT,
            STATUS_BAD_NETWORK_PATH => ERROR_BAD_NETPATH,
            STATUS_NETWORK_ACCESS_DENIED => ERROR_NETWORK_ACCESS_DENIED,
            STATUS_NOT_SUPPORTED => ERROR_NOT_SUPPORTED,
            STATUS_NOT_SAME_DEVICE => ERROR_NOT_SAME_DEVICE,
            STATUS_NOT_A_DIRECTORY => ERROR_DIRECTORY,
            STATUS_NAME_TOO_LONG => ERROR_FILENAME_EXCED_RANGE,
            STATUS_CANCELLED => ERROR_OPERATION_ABORTED,
            STATUS_DLL_NOT_FOUND => ERROR_MOD_NOT_FOUND,
            STATUS_ORDINAL_NOT_FOUND => ERROR_INVALID_ORDINAL,
            STATUS_PROCEDURE_NOT_FOUND | STATUS_ENTRYPOINT_NOT_FOUND => ERROR_PROC_NOT_FOUND,
            STATUS_INVALID_ADDRESS => ERROR_UNEXP_NET_ERR,
            STATUS_DLL_INIT_FAILED => ERROR_DLL_INIT_FAILED,
            STATUS_APP_INIT_FAILURE => ERROR_APP_INIT_FAILURE,
            STATUS_KEY_DELETED => ERROR_KEY_DELETED,
            STATUS_MAPPED_ALIGNMENT => ERROR_MAPPED_ALIGNMENT,
            STATUS_NOT_FOUND => ERROR_NOT_FOUND,
            STATUS_BAD_COMPRESSION_BUFFER => ERROR_BAD_COMPRESSION_BUFFER,
            STATUS_PORT_NOT_SET => ERROR_PORT_NOT_SET,
            STATUS_REPARSE_POINT_ENCOUNTERED => ERROR_REPARSE_POINT_ENCOUNTERED,
            STATUS_MUTANT_NOT_OWNED => ERROR_NOT_OWNER,
            STATUS_SEMAPHORE_LIMIT_EXCEEDED => ERROR_TOO_MANY_POSTS,
            // Windows reports this for a status its own table does not list.
            _ => ERROR_MR_MID_NOT_FOUND,
        },
    }
}
