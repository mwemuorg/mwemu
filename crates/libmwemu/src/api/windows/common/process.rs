use std::collections::BTreeMap;

use goblin::pe::dll_characteristic::IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
use goblin::pe::header::COFF_MACHINE_UNKNOWN;
use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult, Handler};
use crate::api::dispatch_api;
use crate::api::windows::Continuation;
use crate::config::DepPolicy;
use crate::emu::Emu;
use crate::exception::types::{ExceptionRecord, ExceptionType, MemoryAccess};
use crate::exception::{handlers, raise};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{
    pointer_size, read_guest_bytes, read_pointer, writable_pointer, write_pointer,
};
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::{handles, modules, strings, threads, trace};
use crate::winapi::environment_store::Encoding;
use crate::winapi::policy;
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_EXECUTE_HANDLER, EXCEPTION_MAXIMUM_PARAMETERS,
};
use crate::windows::constants::process::*;
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, MAXIMUM_ALLOWED,
};
use crate::windows::kuser_shared::PROCESSOR_FEATURES;
use crate::windows::structures::{
    ACTIVE_PROCESSOR_MASK, PROCESSORS, Structure, SystemInfo, TEB, TEB64,
};
use crate::windows::time::{filetime_ticks, guest_file_time, performance_count};

mod attributes;
mod child;
mod execution;
mod job;

pub(crate) use child::{prepare_child, shell_execute, shell_open};
pub(crate) use execution::{run_child, run_detached_children};

const DEFAULT_PROCESS_ID: u64 = 0x123;
const PROCESS_COOKIE: u32 = 0x0123_4567;
const BASE_PRIORITY_NORMAL: u64 = 8;
const BASIC_INFORMATION_SLOTS: usize = 6;
const EXTENDED_INFORMATION_SLOTS: usize = 8;

pub(crate) fn current_process_id(emu: &Emu) -> u64 {
    let offset = if emu.cfg.arch.is_64bits() {
        TEB64::CLIENT_ID_PROCESS_ID_OFFSET
    } else {
        TEB::CLIENT_ID_PROCESS_ID_OFFSET
    };
    emu.windows_teb()
        .and_then(|base| base.checked_add(offset))
        .and_then(|address| read_pointer(emu, address))
        .filter(|pid| *pid != 0)
        .unwrap_or(DEFAULT_PROCESS_ID)
}

pub(crate) fn get_process_version(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let pid = call.arg_u32(emu, 0)?;
    if pid != 0 && pid as u64 != current_process_id(emu) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let version = if let Some(pe) = &emu.pe32 {
        (
            pe.opt.major_subsystem_version,
            pe.opt.minor_subsystem_version,
        )
    } else if let Some(pe) = &emu.pe64 {
        (
            pe.opt.major_subsystem_version,
            pe.opt.minor_subsystem_version,
        )
    } else {
        emu.set_last_error(ERROR_BAD_EXE_FORMAT);
        return Ok(ApiExit::Return(0));
    };
    let (major, minor) = version;
    log_api!(emu, "pid={pid} subsystem_version={major}.{minor}");
    Ok(ApiExit::Return(
        ((major as u64) << u16::BITS) | minor as u64,
    ))
}

pub(crate) fn GetCurrentProcessId(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let pid = current_process_id(emu);
    log_api!(emu, "=> {}", pid);
    Ok(ApiExit::Return(pid))
}

pub(crate) fn query_current_process(emu: &Emu, handle: u64) -> bool {
    handle == NT_CURRENT_PROCESS
        || !emu.cfg.arch.is_64bits() && handle == NT_CURRENT_PROCESS as u32 as u64
        || emu
            .handle_management
            .process_handle_id(handle)
            .is_some_and(|id| u64::from(id) == current_process_id(emu))
}

pub(crate) fn require_memory_access(emu: &Emu, handle: u64, required: u32) -> Result<(), u64> {
    if !query_current_process(emu, handle) {
        return Err(STATUS_INVALID_HANDLE);
    }
    if let Some(mut access) = emu.handle_management.process_access(handle) {
        if access & (GENERIC_ALL | MAXIMUM_ALLOWED) != 0 {
            return Ok(());
        }
        if access & GENERIC_READ != 0 {
            access |= PROCESS_VM_READ | PROCESS_QUERY_INFORMATION;
        }
        if access & GENERIC_WRITE != 0 {
            access |= PROCESS_VM_OPERATION | PROCESS_VM_WRITE;
        }
        if access & required != required {
            return Err(STATUS_ACCESS_DENIED);
        }
    }
    Ok(())
}

pub(crate) fn query_information_process(emu: &mut Emu, call: WindowsAbi) {
    trace::invoke(
        emu,
        call,
        Some(NtApi::NtQueryInformationProcess),
        "ProcessHandle Class Buffer Length ReturnLength",
        true,
        |emu| {
            Handler::windows(
                call,
                NtApi::NtQueryInformationProcess.words(),
                query_process_information,
            )
            .invoke(emu)
        },
    );
}

fn query_process_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let class = call.arg_u32(emu, 1)? as u64;
    let buffer = call.arg(emu, 2)?;
    let length = call.arg_u32(emu, 3)?;
    let returned = call.arg(emu, 4)?;
    let status = query_process(emu, handle, class, buffer, length, returned);

    Ok(ApiExit::Return(status))
}

fn query_process(
    emu: &mut Emu,
    handle: u64,
    class: u64,
    buffer: u64,
    length: u32,
    returned: u64,
) -> u64 {
    let width = pointer_size(emu) as usize;
    if class == PROCESS_RAISE_UM_EXCEPTION_ON_INVALID_HANDLE_CLOSE {
        return invalid_close_information(emu, handle, buffer, length, Some(returned));
    }
    let basic_size = BASIC_INFORMATION_SLOTS * width;
    let extended_size = EXTENDED_INFORMATION_SLOTS * width;
    let size = match class {
        PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION if length as usize == extended_size => {
            extended_size
        }
        PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION => basic_size,
        PROCESS_MITIGATION_POLICY => 2 * size_of::<u32>(),
        PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_PORT
        | PROCESS_INFORMATION_CLASS_PROCESS_WOW64_INFORMATION
        | PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_OBJECT_HANDLE
        | PROCESS_CONSOLE_HOST_PROCESS => width,
        PROCESS_INFORMATION_CLASS_PROCESS_BREAK_ON_TERMINATION
        | PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_FLAGS
        | PROCESS_EXECUTE_FLAGS
        | PROCESS_INFORMATION_CLASS_PROCESS_COOKIE => size_of::<u32>(),
        _ => {
            trace::warning(emu, format_args!("unsupported information class {class}"));
            return STATUS_NOT_IMPLEMENTED;
        }
    };
    if length as usize != size {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if !query_current_process(emu, handle) {
        return STATUS_INVALID_HANDLE;
    }
    if buffer == 0
        || !emu.maps.validate_write_range(buffer, size as u64)
        || (returned != 0
            && !emu
                .maps
                .validate_write_range(returned, size_of::<u32>() as u64))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let mut output = vec![0u8; size];
    let mut status = STATUS_SUCCESS;
    match class {
        PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION => {
            let peb = emu
                .maps
                .get_map_by_name("peb")
                .map(|map| map.get_base())
                .unwrap_or(0);
            let fields = [
                STATUS_PENDING,
                peb,
                1,
                BASE_PRIORITY_NORMAL,
                current_process_id(emu),
                SYSTEM_PROCESS_ID as u64,
            ];
            let offset = if size == extended_size {
                output[..width].copy_from_slice(&(size as u64).to_le_bytes()[..width]);
                width
            } else {
                0
            };
            for (slot, value) in output[offset..offset + basic_size]
                .chunks_exact_mut(width)
                .zip(fields)
            {
                slot.copy_from_slice(&value.to_le_bytes()[..width]);
            }
        }
        PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_FLAGS => {
            output.copy_from_slice(&1u32.to_le_bytes())
        }
        PROCESS_EXECUTE_FLAGS => {
            if let Err(status) = require_memory_access(emu, handle, PROCESS_QUERY_INFORMATION) {
                return status;
            }
            output.copy_from_slice(&execute_flags(emu).to_le_bytes())
        }
        PROCESS_INFORMATION_CLASS_PROCESS_COOKIE => {
            output.copy_from_slice(&PROCESS_COOKIE.to_le_bytes())
        }
        PROCESS_CONSOLE_HOST_PROCESS => {
            output.copy_from_slice(&emu.console_host_process.to_le_bytes()[..width])
        }
        PROCESS_MITIGATION_POLICY => {
            let Some(policy) = emu.maps.read_dword(buffer) else {
                return STATUS_ACCESS_VIOLATION;
            };
            // The guest can generate code and has no per-process syscall filter.
            match policy {
                PROCESS_DYNAMIC_CODE_POLICY | PROCESS_SYSTEM_CALL_FILTER_POLICY => {
                    output[..size_of::<u32>()].copy_from_slice(&policy.to_le_bytes());
                }
                _ => return STATUS_NOT_IMPLEMENTED,
            }
        }
        PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_OBJECT_HANDLE => status = STATUS_PORT_NOT_SET,
        _ => {}
    }
    if !emu.maps.write_bytes(buffer, &output)
        || (returned != 0 && !emu.maps.write_dword(returned, size as u32))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    status
}

/// A query probes its optional ReturnLength pointer but does not update it for this class.
fn invalid_close_information(
    emu: &mut Emu,
    handle: u64,
    buffer: u64,
    length: u32,
    query_return_length: Option<u64>,
) -> u64 {
    if length != 0 && !buffer.is_multiple_of(align_of::<u32>() as u64) {
        return STATUS_DATATYPE_MISALIGNMENT;
    }
    if query_return_length
        .is_some_and(|out| out != 0 && !emu.maps.validate_write_range(out, size_of::<u32>() as u64))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    if length as usize != size_of::<u32>() {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    let query = query_return_length.is_some();
    let value = if query {
        if !emu.maps.validate_write_range(buffer, length as u64) {
            return STATUS_ACCESS_VIOLATION;
        }
        0
    } else if let Some(value) = emu.maps.read_dword(buffer) {
        value
    } else {
        return STATUS_ACCESS_VIOLATION;
    };
    if !query_current_process(emu, handle) {
        return if handles::type_name(emu, handle).is_some()
            || emu.handle_management.contains_handle(handle)
        {
            STATUS_OBJECT_TYPE_MISMATCH
        } else {
            STATUS_INVALID_HANDLE
        };
    }
    let access = if query {
        PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION | GENERIC_READ
    } else {
        PROCESS_SET_INFORMATION | GENERIC_WRITE
    };
    if emu
        .handle_management
        .process_access(handle)
        .is_some_and(|rights| rights & (access | GENERIC_ALL | MAXIMUM_ALLOWED) == 0)
    {
        return STATUS_ACCESS_DENIED;
    }
    if query {
        emu.maps
            .write_dword(buffer, u32::from(emu.raise_on_invalid_handle_close));
    } else if value <= 1 {
        emu.raise_on_invalid_handle_close = value != 0;
    }
    STATUS_SUCCESS
}

fn set_invalid_close_policy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, _, buffer, length] = call.args(emu)?;
    let status = invalid_close_information(emu, handle, buffer, length as u32, None);
    log_api!(
        emu,
        "ProcessRaiseUMExceptionOnInvalidHandleClose process={handle:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

fn set_console_host_process(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, _, buffer, length] = call.args(emu)?;
    let status = if length as u32 != pointer_size(emu) as u32 {
        STATUS_INFO_LENGTH_MISMATCH
    } else if let Err(status) = require_memory_access(emu, handle, PROCESS_SET_INFORMATION) {
        status
    } else if let Some(value) = read_pointer(emu, buffer) {
        emu.console_host_process = value;
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn dispatch_set_information(emu: &mut Emu, call: WindowsAbi) -> bool {
    let class = match call.arg_u32(emu, 1) {
        Ok(class) => class,
        Err(error) => {
            policy::argument_fault(emu, error);
            return true;
        }
    };
    match class as u64 {
        PROCESS_EXECUTE_FLAGS => {
            dispatch_api!(emu, NtApi::NtSetInformationProcess.layout(call) => set_execute_flags())
        }
        PROCESS_CONSOLE_HOST_PROCESS => {
            dispatch_api!(emu, NtApi::NtSetInformationProcess.layout(call) => set_console_host_process())
        }
        PROCESS_RAISE_UM_EXCEPTION_ON_INVALID_HANDLE_CLOSE => {
            dispatch_api!(emu, NtApi::NtSetInformationProcess.layout(call) => set_invalid_close_policy())
        }
        _ => return false,
    }
    true
}

pub(crate) fn dispatch_nt(service: NtApi, emu: &mut Emu, call: WindowsAbi) -> bool {
    match service {
        NtApi::NtQueryInformationProcess => query_information_process(emu, call),
        NtApi::NtSetInformationProcess => return dispatch_set_information(emu, call),
        NtApi::NtQueryInformationThread => query_information_thread(emu, call),
        _ => return false,
    }
    true
}

// WER records registrations in the process. Executing a reporter would require
// a separate service outside the guest process.
fn wer_runtime_module(emu: &mut Emu, call: WindowsAbi, register: bool) -> ApiResult {
    let [path, context] = call.args(emu)?;
    let Some(name) = strings::read_text_checked(emu, path, true).filter(|s| !s.is_empty()) else {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    };
    log_api!(emu, "module={name:?} context={context:#x}");
    let status = if register {
        if emu.wer_modules.len() >= WER_MAX_REGISTERED_RUNTIME_EXCEPTION_MODULES {
            HRESULT_INSUFFICIENT_BUFFER
        } else {
            emu.wer_modules.push((name, context));
            S_OK
        }
    } else if let Some(i) = emu
        .wer_modules
        .iter()
        .position(|(module, data)| *data == context && module.eq_ignore_ascii_case(&name))
    {
        emu.wer_modules.remove(i);
        S_OK
    } else {
        HRESULT_NOT_FOUND
    };
    Ok(ApiExit::Return(status))
}

fn wer_get_flags(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [process, output] = call.args(emu)?;
    log_api!(emu, "process={process:#x} flags_out={output:#x}");
    let result = if !query_current_process(emu, process) || output == 0 {
        HRESULT_E_INVALID_ARG
    } else if let Some(flags) = emu.wer_flags {
        if emu.maps.write_dword(output, flags) {
            S_OK
        } else {
            E_POINTER
        }
    } else {
        HRESULT_NOT_FOUND
    };
    Ok(ApiExit::Return(result))
}

fn wer_set_flags(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    log_api!(emu, "flags={flags:#x}");
    emu.wer_flags = Some(flags);
    Ok(ApiExit::Return(S_OK))
}

fn GetErrorMode(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let mode = emu.process_error_mode;
    Ok(ApiExit::Return(u64::from(mode)))
}

fn SetErrorMode(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let mode = call.arg_u32(emu, 0)?;
    let previous = emu.process_error_mode;
    emu.process_error_mode = mode | (previous & SEM_NOALIGNMENTFAULTEXCEPT);

    Ok(ApiExit::Return(u64::from(previous)))
}

fn GetThreadErrorMode(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let mode = emu.current_thread().error_mode;
    Ok(ApiExit::Return(u64::from(mode)))
}

fn SetThreadErrorMode(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let mode = call.arg_u32(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let previous = emu.current_thread().error_mode;
    let success =
        if mode & !(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX) != 0 {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            false
        } else if output != 0
            && (!emu.maps.validate_write_range(output, 4)
                || !emu.maps.write_dword(output, previous))
        {
            emu.set_last_error(ERROR_NOACCESS);
            false
        } else {
            emu.current_thread_mut().error_mode = mode;
            true
        };

    Ok(ApiExit::Return(u64::from(success)))
}

pub(crate) fn native_open_process(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [output, desired_access, attributes, client] = call.args(emu)?;
    log_api!(
        emu,
        "process_handle={output:#x} desired_access={desired_access:#x} object_attributes={attributes:#x} client_id={client:#x}"
    );
    // OBJECT_ATTRIBUTES holds a length and five pointer-aligned fields.
    let width = pointer_size(emu);
    let oa_size = 6 * width;
    let result = (|| {
        if !writable_pointer(emu, output) {
            return Some(STATUS_ACCESS_VIOLATION);
        }
        let (Some(attr), Some(cid)) = (
            read_guest_bytes(emu, attributes, oa_size as usize),
            read_guest_bytes(emu, client, (2 * width) as usize),
        ) else {
            return Some(STATUS_ACCESS_VIOLATION);
        };
        let len = u32::from_le_bytes(attr[..4].try_into().ok()?);
        if u64::from(len) != oa_size {
            return Some(STATUS_INVALID_PARAMETER);
        }
        let slot = width as usize;
        let flags = u32::from_le_bytes(
            attr[3 * slot..3 * slot + size_of::<u32>()]
                .try_into()
                .ok()?,
        );
        if flags & !OBJ_INHERIT != 0
            || attr[slot..3 * slot]
                .iter()
                .chain(&attr[4 * slot..])
                .any(|b| *b != 0)
            || cid[slot..].iter().any(|b| *b != 0)
        {
            return None;
        }
        let pid = read_pointer(emu, client)?;
        if pid != current_process_id(emu) {
            return Some(STATUS_INVALID_CID);
        }
        let handle =
            emu.handle_management
                .insert_process_handle(pid as u32, desired_access as u32, flags);
        write_pointer(emu, output, u64::from(handle));
        Some(STATUS_SUCCESS)
    })();
    if let Some(status) = result {
        return Ok(ApiExit::Return(status));
    }
    Ok(ApiExit::Unsupported)
}

fn OpenProcess(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let access = call.arg_u32(emu, 0)?;
    let inherit = call.arg_u32(emu, 1)?;
    let pid = call.arg_u32(emu, 2)?;
    let handle = if pid != 0 && u64::from(pid) == current_process_id(emu) {
        emu.handle_management.insert_process_handle(
            pid,
            access,
            if inherit != 0 { OBJ_INHERIT } else { 0 },
        )
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    };

    Ok(ApiExit::Return(u64::from(handle)))
}

fn GetProcessId(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let id = if let Some(child) = emu.handle_management.child_for_handle(handle, false) {
        child.pid as u64
    } else if query_current_process(emu, handle) {
        current_process_id(emu)
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        0
    };

    Ok(ApiExit::Return(id))
}

fn GetProcessIdOfThread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let id = if let Some(child) = emu.handle_management.child_for_handle(handle, true) {
        child.pid as u64
    } else if threads::thread_index(emu, handle).is_some() {
        current_process_id(emu)
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        0
    };

    Ok(ApiExit::Return(id))
}

// Charge guest instructions to user mode. Waiting advances the wall clock
// only, and API hooks do not execute guest kernel instructions.
fn process_user_ticks(emu: &Emu) -> u64 {
    filetime_ticks(Emu::instruction_duration(emu.pos))
}

fn can_query_process(emu: &Emu, handle: u64) -> bool {
    const QUERY: u32 = PROCESS_QUERY_INFORMATION
        | PROCESS_QUERY_LIMITED_INFORMATION
        | GENERIC_ALL
        | GENERIC_READ
        | MAXIMUM_ALLOWED;
    emu.handle_management
        .process_access(handle)
        .is_none_or(|access| access & QUERY != 0)
}

fn process_times(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, created, exited, kernel, user] = call.args(emu)?;
    log_api!(
        emu,
        "process={handle:#x} created={created:#x} exited={exited:#x} kernel={kernel:#x} user={user:#x}"
    );
    let times = if let Some(child) = emu.handle_management.child_for_handle(handle, false) {
        [child.created_at, child.exited_at, 0, child.user_ticks]
    } else if query_current_process(emu, handle) {
        let start = emu.windows_child.as_ref().map_or_else(
            || guest_file_time(emu).saturating_sub(performance_count(emu)),
            |child| child.created_at,
        );
        [start, 0, 0, process_user_ticks(emu)]
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    if !can_query_process(emu, handle) {
        emu.set_last_error(ERROR_ACCESS_DENIED);
        return Ok(ApiExit::Return(0));
    }
    let outputs = [created, exited, kernel, user];
    if outputs
        .iter()
        .any(|&p| p == 0 || !emu.maps.validate_write_range(p, size_of::<u64>() as u64))
    {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    for (address, value) in outputs.into_iter().zip(times) {
        emu.maps.write_qword(address, value);
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn exit_code(emu: &mut Emu, call: WindowsAbi, thread: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let code = if let Some(child) = emu.handle_management.child_for_handle(handle, thread) {
        Some(child.exit_code.map_or(STATUS_PENDING, u64::from))
    } else if thread {
        threads::thread_index(emu, handle)
            .map(|index| emu.threads[index].exit_value.unwrap_or(STATUS_PENDING))
    } else {
        query_current_process(emu, handle).then_some(STATUS_PENDING)
    };
    let success = if let Some(code) = code {
        let written = output != 0
            && emu.maps.validate_write_range(output, 4)
            && emu.maps.write_dword(output, code as u32);
        if !written {
            emu.set_last_error(ERROR_NOACCESS);
        }
        written
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        false
    };

    Ok(ApiExit::Return(u64::from(success)))
}

const DEP_ENABLED_WITHOUT_ATL: u32 = PROCESS_DEP_ENABLE | PROCESS_DEP_DISABLE_ATL_THUNK_EMULATION;
const PERMANENT_DEP: u32 = MEM_EXECUTE_OPTION_DISABLE | MEM_EXECUTE_OPTION_PERMANENT;
const PERMANENT_DEP_WITHOUT_ATL: u32 = PERMANENT_DEP | MEM_EXECUTE_OPTION_DISABLE_THUNK_EMULATION;

fn execute_flags(emu: &Emu) -> u32 {
    if emu.cfg.arch.is_64bits() {
        return PERMANENT_DEP_WITHOUT_ATL;
    }
    let initial = match emu.cfg.dep_policy {
        DepPolicy::AlwaysOff => return MEM_EXECUTE_OPTION_ENABLE | MEM_EXECUTE_OPTION_PERMANENT,
        DepPolicy::AlwaysOn => return PERMANENT_DEP_WITHOUT_ATL,
        DepPolicy::OptIn => MEM_EXECUTE_OPTION_ENABLE,
        DepPolicy::OptOut => MEM_EXECUTE_OPTION_DISABLE,
    };
    if emu
        .pe32
        .as_ref()
        .is_some_and(|pe| pe.opt.dll_characteristics & IMAGE_DLLCHARACTERISTICS_NX_COMPAT != 0)
    {
        return PERMANENT_DEP_WITHOUT_ATL;
    }
    emu.process_execute_flags.unwrap_or(initial)
}

pub(crate) fn dep_enabled(emu: &Emu) -> bool {
    execute_flags(emu) & MEM_EXECUTE_OPTION_DISABLE != 0
}

fn update_execute_flags(emu: &mut Emu, flags: u32) -> u64 {
    let mode = flags & (MEM_EXECUTE_OPTION_ENABLE | MEM_EXECUTE_OPTION_DISABLE);
    if emu.cfg.arch.is_64bits()
        || flags & !MEM_EXECUTE_OPTION_VALID_FLAGS != 0
        || !matches!(mode, MEM_EXECUTE_OPTION_ENABLE | MEM_EXECUTE_OPTION_DISABLE)
    {
        return STATUS_INVALID_PARAMETER;
    }
    if execute_flags(emu) & MEM_EXECUTE_OPTION_PERMANENT != 0 {
        return STATUS_ACCESS_DENIED;
    }
    let previous = dep_enabled(emu);
    emu.process_execute_flags = Some(flags);
    if dep_enabled(emu) != previous {
        emu.maps.invalidate_code_cache();
    }
    STATUS_SUCCESS
}

fn set_execute_flags(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, _, buffer, length] = call.args(emu)?;
    let status = if length as u32 != size_of::<u32>() as u32 {
        STATUS_INFO_LENGTH_MISMATCH
    } else if let Err(status) = require_memory_access(emu, handle, PROCESS_SET_INFORMATION) {
        status
    } else if let Some(flags) = emu.maps.read_dword(buffer) {
        update_execute_flags(emu, flags)
    } else {
        STATUS_ACCESS_VIOLATION
    };
    log_api!(
        emu,
        "ProcessExecuteFlags process={handle:#x} buffer={buffer:#x} length={length} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

fn GetSystemDEPPolicy(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    Ok(ApiExit::Return(emu.cfg.dep_policy as u64))
}

fn set_dep_policy(emu: &mut Emu, flags: u32) -> Result<(), u64> {
    if emu.cfg.arch.is_64bits() {
        return Err(ERROR_NOT_SUPPORTED);
    }
    // DEP prevents execution on data pages, so enabling DEP disables execution.
    let options = match flags {
        0 => MEM_EXECUTE_OPTION_ENABLE,
        PROCESS_DEP_ENABLE => PERMANENT_DEP,
        DEP_ENABLED_WITHOUT_ATL => PERMANENT_DEP_WITHOUT_ATL,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    if update_execute_flags(emu, options) != STATUS_SUCCESS {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(())
}

fn SetProcessDEPPolicy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    let result = set_dep_policy(emu, flags);
    if let Err(error) = result {
        emu.set_last_error(error);
    }

    Ok(ApiExit::Return(result.is_ok().into()))
}

fn GetProcessDEPPolicy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, flags_output, permanent_output] = call.args(emu)?;
    if let Err(status) = require_memory_access(emu, handle, PROCESS_QUERY_INFORMATION) {
        let error = if status == STATUS_INVALID_HANDLE {
            ERROR_INVALID_HANDLE
        } else {
            ERROR_ACCESS_DENIED
        };
        emu.set_last_error(error);

        return Ok(ApiExit::Return(0));
    }

    let options = execute_flags(emu);
    let mut flags = 0;
    if options & MEM_EXECUTE_OPTION_DISABLE != 0 {
        flags |= PROCESS_DEP_ENABLE;
    }
    if options & MEM_EXECUTE_OPTION_DISABLE_THUNK_EMULATION != 0 {
        flags |= PROCESS_DEP_DISABLE_ATL_THUNK_EMULATION;
    }
    let permanent = u32::from(options & MEM_EXECUTE_OPTION_PERMANENT != 0);
    for (address, value) in [(flags_output, flags), (permanent_output, permanent)] {
        if !emu.maps.write_dword(address, value) {
            emu.memory_exception(
                ExceptionType::WritingWord,
                address,
                size_of::<u32>(),
                MemoryAccess::Write,
            );
            return Ok(ApiExit::after_exception(emu));
        }
    }

    Ok(ApiExit::Return(1))
}

pub(crate) fn query_information_thread(emu: &mut Emu, call: WindowsAbi) {
    trace::invoke(
        emu,
        call,
        Some(NtApi::NtQueryInformationThread),
        "thread class buffer length returned",
        true,
        |emu| {
            Handler::windows(
                call,
                NtApi::NtQueryInformationThread.words(),
                query_thread_information,
            )
            .invoke(emu)
        },
    );
}

fn query_thread_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let class = u64::from(call.arg_u32(emu, 1)?);
    let buffer = call.arg(emu, 2)?;
    let length = call.arg_u32(emu, 3)?;
    let returned = call.arg(emu, 4)?;
    let status = query_thread(emu, handle, class, buffer, length, returned);

    Ok(ApiExit::Return(status))
}

fn query_thread(
    emu: &mut Emu,
    handle: u64,
    class: u64,
    buffer: u64,
    length: u32,
    returned: u64,
) -> u64 {
    let width = pointer_size(emu) as usize;
    let size = match class {
        THREAD_INFORMATION_CLASS_THREAD_BASIC_INFORMATION => 5 * width + 2 * size_of::<i32>(),
        THREAD_INFORMATION_CLASS_THREAD_QUERY_SET_WIN32_START_ADDRESS => width,
        _ => return STATUS_NOT_IMPLEMENTED,
    };
    if (length as usize) < size {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    let Some(index) = threads::thread_index(emu, handle) else {
        return STATUS_INVALID_HANDLE;
    };
    if buffer == 0
        || !emu.maps.validate_write_range(buffer, size as u64)
        || (returned != 0
            && !emu
                .maps
                .validate_write_range(returned, size_of::<u32>() as u64))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let thread = &emu.threads[index];
    let mut data = vec![0u8; size];
    if class == THREAD_INFORMATION_CLASS_THREAD_BASIC_INFORMATION {
        let teb = emu.windows_thread_teb(index).unwrap_or(0);
        data[..4]
            .copy_from_slice(&(thread.exit_value.unwrap_or(STATUS_PENDING) as u32).to_le_bytes());
        for (slot, value) in data[width..5 * width].chunks_exact_mut(width).zip([
            teb,
            current_process_id(emu),
            thread.id,
            1,
        ]) {
            slot.copy_from_slice(&value.to_le_bytes()[..width]);
        }
        for priority in data[5 * width..].as_chunks_mut::<{ size_of::<i32>() }>().0 {
            priority.copy_from_slice(&(BASE_PRIORITY_NORMAL as i32).to_le_bytes());
        }
    } else if let Some(start) = thread.windows_start_address {
        data.copy_from_slice(&start.to_le_bytes()[..width]);
    } else {
        return STATUS_NOT_IMPLEMENTED;
    }
    if !emu.maps.write_bytes(buffer, &data)
        || (returned != 0 && !emu.maps.write_dword(returned, size as u32))
    {
        return STATUS_ACCESS_VIOLATION;
    }
    STATUS_SUCCESS
}

pub(crate) fn process_image(emu: &mut Emu, call: WindowsAbi, codec: Encoding) -> ApiResult {
    let [handle, flags, out, size] = call.args(emu)?;
    let result = (|| {
        let child = emu.handle_management.child_for_handle(handle, false);
        if child.is_none() && !query_current_process(emu, handle) {
            return Err(ERROR_INVALID_HANDLE);
        }
        if let Some(access) = emu.handle_management.process_access(handle)
            && access
                & (PROCESS_QUERY_INFORMATION
                    | PROCESS_QUERY_LIMITED_INFORMATION
                    | GENERIC_READ
                    | GENERIC_ALL
                    | MAXIMUM_ALLOWED)
                == 0
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        let path = child.map_or_else(
            || modules::main_module_path(emu),
            |child| child.image.clone(),
        );
        let path = match flags as u32 {
            0 => path,
            PROCESS_NAME_NATIVE => path
                .strip_prefix("C:\\")
                .map(|tail| format!("\\Device\\HarddiskVolume1\\{tail}"))
                .ok_or(ERROR_INVALID_PARAMETER)?,
            _ => return Err(ERROR_INVALID_PARAMETER),
        };
        let bytes = codec.terminated(&path.encode_utf16().collect::<Vec<_>>());
        let capacity = emu.maps.read_dword(size).ok_or(ERROR_NOACCESS)? as usize;
        let units = bytes.len() / codec.width();
        if units > capacity {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if out == 0
            || size == 0
            || !emu.maps.validate_write_range(size, 4)
            || !emu.maps.validate_write_range(out, bytes.len() as u64)
        {
            return Err(ERROR_NOACCESS);
        }
        emu.maps.write_bytes(out, &bytes);
        emu.maps.write_dword(size, (units - 1) as u32);
        Ok(())
    })();
    log_api!(emu, "process={handle:#x}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Priorities {
    class: u32,
    boost_disabled: bool,
    threads: BTreeMap<u64, i32>,
}
impl Default for Priorities {
    fn default() -> Self {
        Self {
            class: NORMAL_PRIORITY_CLASS,
            boost_disabled: false,
            threads: Default::default(),
        }
    }
}

fn check_priority_access(emu: &Emu, handle: u64, set: bool) -> Result<(), u64> {
    if !query_current_process(emu, handle) {
        return Err(ERROR_INVALID_HANDLE);
    }
    if let Some(rights) = emu.handle_management.process_access(handle) {
        let allowed = if set {
            PROCESS_SET_INFORMATION | GENERIC_WRITE
        } else {
            PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION | GENERIC_READ
        };
        if rights & (allowed | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
            return Err(ERROR_ACCESS_DENIED);
        }
    }
    Ok(())
}

fn process_priority_boost(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let [handle, value] = call.args(emu)?;
    let result = check_priority_access(emu, handle, set).and_then(|()| {
        if set {
            emu.priorities.boost_disabled = value as u32 != 0;
        } else if value == 0
            || !emu
                .maps
                .validate_write_range(value, size_of::<u32>() as u64)
            || !emu
                .maps
                .write_dword(value, emu.priorities.boost_disabled as u32)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    });
    if set {
        log_api!(emu, "process={handle:#x} disable={}", value as u32 != 0);
    } else {
        log_api!(emu, "process={handle:#x} disabled_out={value:#x}");
    }
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}

fn thread_priority(emu: &mut Emu, call: WindowsAbi, thread: bool, set: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;

    let value = if set { call.arg_i32(emu, 1)? } else { 0 };
    let result = (|| {
        if thread {
            let idx = threads::thread_index(emu, handle).ok_or(ERROR_INVALID_HANDLE)?;
            let id = emu.threads[idx].id;
            if set {
                if !matches!(
                    value,
                    THREAD_PRIORITY_IDLE | THREAD_PRIORITY_TIME_CRITICAL | -2..=2
                ) {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                emu.priorities.threads.insert(id, value);
                Ok(1)
            } else {
                Ok(u64::from(
                    emu.priorities.threads.get(&id).copied().unwrap_or_default() as u32,
                ))
            }
        } else {
            check_priority_access(emu, handle, set)?;
            if set {
                if !matches!(
                    value as u32,
                    IDLE_PRIORITY_CLASS
                        | BELOW_NORMAL_PRIORITY_CLASS
                        | NORMAL_PRIORITY_CLASS
                        | ABOVE_NORMAL_PRIORITY_CLASS
                        | HIGH_PRIORITY_CLASS
                        | REALTIME_PRIORITY_CLASS
                ) {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                emu.priorities.class = value as u32;
                Ok(1)
            } else {
                Ok(u64::from(emu.priorities.class))
            }
        }
    })();
    let value = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        if thread && !set {
            THREAD_PRIORITY_ERROR_RETURN
        } else {
            0
        }
    });
    log_api!(emu, "handle={handle:#x}");
    Ok(ApiExit::Return(value))
}

pub(crate) fn system_info(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let info = call.arg(emu, 0)?;
    let wide = emu.cfg.arch.is_64bits();
    log_api!(emu, "system_info={info:#x}");
    if info == 0 {
        return Ok(ApiExit::bad_address(emu));
    }
    let saved = if wide {
        SystemInfo::<u64>::new(true).and_then(|system| system.save(info, &mut emu.maps))
    } else {
        SystemInfo::<u32>::new(native).and_then(|system| system.save(info, &mut emu.maps))
    };
    if saved.is_err() {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Void)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlatformQuery {
    Wow64,
    Machines,
    Debugger,
}

pub(crate) fn is_wow64(emu: &Emu) -> bool {
    !emu.cfg.arch.is_64bits()
}

pub(crate) fn query_platform(emu: &mut Emu, call: WindowsAbi, query: PlatformQuery) -> ApiResult {
    let machines = query == PlatformQuery::Machines;
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;

    let native_machine = if machines { call.arg(emu, 2)? } else { 0 };
    match query {
        PlatformQuery::Machines => log_api!(
            emu,
            "process={handle:#x} process_machine={output:#x} native_machine={native_machine:#x}"
        ),
        PlatformQuery::Wow64 => log_api!(emu, "process={handle:#x} wow64={output:#x}"),
        _ => log_api!(emu, "process={handle:#x} debugger_present={output:#x}"),
    }
    let result = (|| {
        let debugger = query == PlatformQuery::Debugger;
        if debugger && (handle == 0 || output == 0) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !query_current_process(emu, handle) {
            return Err(ERROR_INVALID_HANDLE);
        }
        let mut rights = PROCESS_QUERY_INFORMATION | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED;
        if !debugger {
            rights |= PROCESS_QUERY_LIMITED_INFORMATION;
        }
        if emu
            .handle_management
            .process_access(handle)
            .is_some_and(|access| access & rights == 0)
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        let wow64 = is_wow64(emu);
        if machines {
            if output == 0
                || !emu.maps.validate_write_range(output, 2)
                || (native_machine != 0 && !emu.maps.validate_write_range(native_machine, 2))
            {
                return Err(ERROR_NOACCESS);
            }
            emu.maps.write_word(
                output,
                if wow64 {
                    IMAGE_FILE_MACHINE_I386
                } else {
                    COFF_MACHINE_UNKNOWN
                },
            );
            if native_machine != 0 {
                emu.maps
                    .write_word(native_machine, IMAGE_FILE_MACHINE_AMD64);
            }
        } else {
            if output == 0 || !emu.maps.validate_write_range(output, 4) {
                return Err(ERROR_NOACCESS);
            }
            let present = query == PlatformQuery::Wow64 && wow64;
            emu.maps.write_dword(output, u32::from(present));
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn current_package_identity(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [length, buffer] = call.args(emu)?;
    log_api!(emu, "buffer_length={length:#x} buffer={buffer:#x}");
    let result = match emu.maps.read_dword(length) {
        _ if length == 0 => ERROR_INVALID_PARAMETER,
        None => ERROR_NOACCESS,
        Some(n) if n != 0 && buffer == 0 => ERROR_INVALID_PARAMETER,
        Some(_) => APPMODEL_ERROR_NO_PACKAGE,
    };
    Ok(ApiExit::Return(result))
}

pub(crate) fn terminate(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let exit_code = call.arg_u32(emu, 1)?;
    log_api!(emu, "process={handle:#x} exit_code={exit_code}");
    let child = emu
        .handle_management
        .child_for_handle(handle, false)
        .map(|child| child.pid);
    if child.is_none() && !query_current_process(emu, handle) {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    } else if emu
        .handle_management
        .process_access(handle)
        .is_some_and(|rights| rights & (PROCESS_TERMINATE | GENERIC_ALL | MAXIMUM_ALLOWED) == 0)
    {
        emu.set_last_error(ERROR_ACCESS_DENIED);
    } else if let Some(pid) = child {
        if emu
            .handle_management
            .terminate_child(pid, exit_code, guest_file_time(emu), 0)
        {
            return Ok(ApiExit::Return(1));
        }
        emu.set_last_error(ERROR_ACCESS_DENIED);
    } else {
        return Ok(ApiExit::resume(
            None,
            Continuation::TerminateProcess(exit_code),
        ));
    }
    Ok(ApiExit::Return(0))
}

pub(crate) fn hardware_support(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let feature = call.arg_u32(emu, 0)?;
    log_api!(emu, "feature={feature:#x}");
    // The guest CPU has neither enclaves nor user-mode shadow stacks.
    Ok(ApiExit::Return(0))
}

pub(crate) fn processor_feature(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let feature = call.arg_u32(emu, 0)?;
    let present = PROCESSOR_FEATURES.contains(&feature);
    log_api!(emu, "feature={feature} present={present}");
    Ok(ApiExit::Return(u64::from(present)))
}

fn check_process_query(emu: &Emu, process: u64) -> Result<(), u64> {
    if !query_current_process(emu, process) {
        Err(ERROR_INVALID_HANDLE)
    } else if emu
        .handle_management
        .process_access(process)
        .is_some_and(|a| {
            a & (GENERIC_ALL
                | MAXIMUM_ALLOWED
                | PROCESS_QUERY_INFORMATION
                | PROCESS_QUERY_LIMITED_INFORMATION)
                == 0
        })
    {
        Err(ERROR_ACCESS_DENIED)
    } else {
        Ok(())
    }
}

fn query_job(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [job, class, output, length, returned] = call.args(emu)?;
    log_api!(
        emu,
        "job={job:#x} class={class} output={output:#x} length={length} return_length={returned:#x}"
    );
    if emu.handle_management.completions.jobs.contains_key(&job) {
        return Ok(ApiExit::Unsupported);
    }
    emu.set_last_error(if job == 0 {
        ERROR_ACCESS_DENIED
    } else {
        ERROR_INVALID_HANDLE
    });
    Ok(ApiExit::Return(0))
}

fn process_groups(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [process, count, groups] = call.args(emu)?;
    log_api!(
        emu,
        "process={process:#x} count={count:#x} groups={groups:#x}"
    );
    let result = (|| {
        check_process_query(emu, process)?;
        let capacity = emu
            .maps
            .read_word(count)
            .filter(|_| count != 0)
            .ok_or(ERROR_NOACCESS)?;
        if !emu
            .maps
            .validate_write_range(count, size_of::<u16>() as u64)
        {
            return Err(ERROR_NOACCESS);
        }
        if capacity == 0 {
            emu.maps.write_word(count, 1);
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if groups == 0 || !emu.maps.write_word(groups, 0) {
            return Err(ERROR_NOACCESS);
        }
        emu.maps.write_word(count, 1);
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

fn query_process_masks(emu: &mut Emu, call: WindowsAbi, affinity: bool) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;

    let system = if affinity { call.arg(emu, 2)? } else { 0 };
    if affinity {
        log_api!(
            emu,
            "process={process:#x} process_mask={output:#x} system_mask={system:#x}"
        );
    } else {
        log_api!(emu, "process={process:#x} critical={output:#x}");
    }
    let result = if let Err(error) = check_process_query(emu, process) {
        Err(error)
    } else if affinity
        && writable_pointer(emu, output)
        && writable_pointer(emu, system)
        && output != 0
        && system != 0
    {
        write_pointer(emu, output, u64::from(ACTIVE_PROCESSOR_MASK));
        write_pointer(emu, system, u64::from(ACTIVE_PROCESSOR_MASK));
        Ok(())
    } else if !affinity
        && output != 0
        && emu.maps.validate_write_range(output, 4)
        && emu.maps.write_dword(output, 0)
    {
        Ok(())
    } else {
        Err(ERROR_NOACCESS)
    };
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn startup_info(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let bytes = child::startup_size(emu);
    log_api!(emu, "startup_info={address:#x}");
    if address == 0 || !emu.maps.validate_write_range(address, bytes as u64) {
        return Ok(ApiExit::bad_address(emu));
    }
    emu.maps.fill_range(address, 0, bytes);
    emu.maps.write_dword(address, bytes as u32);
    Ok(ApiExit::Void)
}

const ALL_PROCESSOR_GROUPS: u16 = u16::MAX;
pub(crate) fn processor_count(emu: &mut Emu, call: WindowsAbi, current: bool) -> ApiResult {
    if current {
        log_api!(emu, "processor=0");
        return Ok(ApiExit::Return(0));
    }
    let group = call.arg_u16(emu, 0)?;
    let count = if group == 0 || group == ALL_PROCESSOR_GROUPS {
        PROCESSORS
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    };
    log_api!(emu, "group={group} count={count}");
    Ok(ApiExit::Return(u64::from(count)))
}

fn being_debugged(emu: &Emu) -> bool {
    emu.maps
        .get_map_by_name("peb")
        .and_then(|map| {
            emu.maps
                .read_byte(map.get_base() + PEB_BEING_DEBUGGED_OFFSET)
        })
        .unwrap_or(0)
        != 0
}

pub(crate) fn debug_set_process_kill_on_exit(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let kill_on_exit = call.arg_u32(emu, 0)? != 0;
    log_api!(emu, "kill_on_exit={kill_on_exit}");
    // There is no debug object attached to the calling guest thread.
    emu.set_last_error(ERROR_INVALID_HANDLE);
    Ok(ApiExit::Return(0))
}

pub(crate) fn debugger_present(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let present = being_debugged(emu);
    log_api!(emu, "present={present}");
    Ok(ApiExit::Return(u64::from(present)))
}

fn thread_error(emu: &mut Emu, call: WindowsAbi, setter: bool) -> ApiResult {
    if setter {
        let error = call.arg_u32(emu, 0)?;
        log_api!(emu, "error={error}");
        emu.set_last_error(u64::from(error));
    } else {
        let error = emu.get_last_error();
        log_api!(emu, "=> {error}");
        return Ok(ApiExit::Return(error));
    }
    Ok(ApiExit::Void)
}

pub(crate) fn working_set(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [process, minimum, maximum] = call.args(emu)?;
    log_api!(
        emu,
        "process={process:#x} minimum_size={minimum:#x} maximum_size={maximum:#x}"
    );
    const DEFAULT_MINIMUM_WORKING_SET: u64 = 200 * 1024;
    const DEFAULT_MAXIMUM_WORKING_SET: u64 = 345 * 4096;
    let outcome = if !query_current_process(emu, process) {
        Err(ERROR_INVALID_HANDLE)
    } else if emu
        .handle_management
        .process_access(process)
        .is_some_and(|access| {
            access & (PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION) == 0
        })
    {
        Err(ERROR_ACCESS_DENIED)
    } else if minimum == 0
        || maximum == 0
        || !writable_pointer(emu, minimum)
        || !writable_pointer(emu, maximum)
    {
        Err(ERROR_NOACCESS)
    } else {
        write_pointer(emu, minimum, DEFAULT_MINIMUM_WORKING_SET);
        write_pointer(emu, maximum, DEFAULT_MAXIMUM_WORKING_SET);
        Ok(())
    };
    if let Err(error) = outcome {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(outcome.is_ok())))
}

pub(crate) fn debug_output(emu: &mut Emu, call: WindowsAbi, codec: Encoding) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let message = codec
        .read(emu, address)
        .map(|units| String::from_utf16_lossy(&units));
    log_api!(emu, "message={message:?}");
    Ok(ApiExit::Void)
}

pub(crate) fn set_unhandled_exception_filter(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let callback = call.arg(emu, 0)?;
    let previous = emu.uef();
    log_api!(emu, "callback={callback:#x} => {previous:#x}");
    emu.set_uef(callback);
    Ok(ApiExit::Return(previous))
}

pub(crate) fn unhandled_exception_filter(
    emu: &mut Emu,
    call: WindowsAbi,
    library: &str,
) -> ApiResult {
    let info = call.arg(emu, 0)?;
    let Some(record) = read_pointer(emu, info) else {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            info,
            pointer_size(emu) as usize,
            MemoryAccess::Read,
        );
        return Ok(ApiExit::after_exception(emu));
    };
    let Some(code) = emu.maps.read_dword(record) else {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            record,
            size_of::<u32>(),
            MemoryAccess::Read,
        );
        return Ok(ApiExit::after_exception(emu));
    };
    let callback = emu.uef();
    let disposition = if being_debugged(emu) {
        EXCEPTION_CONTINUE_SEARCH
    } else if callback == 0 {
        EXCEPTION_EXECUTE_HANDLER
    } else {
        let Some(value) =
            policy::invoke_callback(emu, library, "UnhandledExceptionFilter", callback, [info])
        else {
            return Ok(ApiExit::Stopped);
        };
        match value as u32 {
            EXCEPTION_CONTINUE_SEARCH => EXCEPTION_EXECUTE_HANDLER,
            value => value,
        }
    };
    log_api!(
        emu,
        "info={info:#x} code={code:#x} callback={callback:#x} => {disposition:#x}"
    );
    Ok(ApiExit::Return(u64::from(disposition)))
}

pub(crate) fn raise_exception(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code = call.arg_u32(emu, 0)?;
    let flags = call.arg_u32(emu, 1)?;
    let count = call.arg_u32(emu, 2)? as usize;
    let arguments = call.arg(emu, 3)?;
    let width = pointer_size(emu);
    log_api!(
        emu,
        "code={code:#x} flags={flags:#x} count={count} arguments={arguments:#x}"
    );
    if emu.cfg.arch.is_aarch64() {
        return Ok(ApiExit::Unsupported);
    }
    let mut information = Vec::new();
    if arguments != 0 {
        for index in 0..count.min(EXCEPTION_MAXIMUM_PARAMETERS) {
            let Some(value) = arguments
                .checked_add(index as u64 * width)
                .and_then(|ptr| read_pointer(emu, ptr))
            else {
                return Ok(ApiExit::bad_address(emu));
            };
            information.push(value);
        }
    }
    Ok(ApiExit::resume(
        None,
        Continuation::Raise {
            code,
            flags,
            information,
        },
    ))
}

pub(crate) fn deliver_exception(emu: &mut Emu, code: u32, flags: u32, information: Vec<u64>) {
    let record = ExceptionRecord {
        code,
        flags,
        address: emu.pc(),
        nested: handlers::active_record(emu).unwrap_or(0),
        information,
    };
    if emu.cfg.is_x64() {
        if !raise::raise64(emu, code, flags, &record.information)
            && !emu.process_terminated
            && !emu.api_stopped()
        {
            emu.dispatch_structured_exception(&record);
        }
    } else {
        emu.dispatch_vectored_exception(&record, 0);
    }
}

windows_exports! {
    Kernel32, EXPORTS, {
        InitializeProcThreadAttributeList => attributes::initialize(),
        UpdateProcThreadAttribute => attributes::update(),
        DeleteProcThreadAttributeList => attributes::delete(),
        CreateProcessA => child::create(false),
        CreateProcessW => child::create(true),
        WerGetFlags => wer_get_flags(),
        WerRegisterRuntimeExceptionModule => wer_runtime_module(true),
        WerUnregisterRuntimeExceptionModule => wer_runtime_module(false),
        WerSetFlags => wer_set_flags(),
        GetErrorMode => GetErrorMode() trace("", true),
        SetErrorMode => SetErrorMode() trace("mode", true),
        GetThreadErrorMode => GetThreadErrorMode() trace("", true),
        SetThreadErrorMode => SetThreadErrorMode() trace("mode old_mode", true),
        OpenProcess => OpenProcess() trace("access inherit pid", true),
        GetProcessId => GetProcessId() trace("process", true),
        GetProcessIdOfThread => GetProcessIdOfThread() trace("thread", true),
        GetProcessTimes => process_times(),
        GetExitCodeProcess => exit_code(false) trace("process code", true),
        GetExitCodeThread => exit_code(true) trace("thread code", true),
    }
}

windows_exports! {
    Kernel32, KERNEL_ONLY, {
        GetSystemDEPPolicy => GetSystemDEPPolicy() trace("", true),
        SetProcessDEPPolicy => SetProcessDEPPolicy() trace("flags", true),
        GetProcessDEPPolicy => GetProcessDEPPolicy() trace("process flags permanent", true),
    }
}

windows_exports! {
    Kernel32, SYSTEM, {
        GetLastError => thread_error(false),
        SetLastError => thread_error(true),
        RestoreLastError => thread_error(true),
        GetProcessAffinityMask => query_process_masks(true),
        GetProcessGroupAffinity => process_groups(),
        CreateJobObjectA => job::create(),
        CreateJobObjectW => job::create(),
        AssignProcessToJobObject => job::assign(),
        SetInformationJobObject => job::configure(),
        IsProcessInJob => job::membership(),
        QueryInformationJobObject => query_job(),
        IsProcessCritical => query_process_masks(false),
        IsWow64Process => query_platform(PlatformQuery::Wow64),
        IsWow64Process2 => query_platform(PlatformQuery::Machines),
        CheckRemoteDebuggerPresent => query_platform(PlatformQuery::Debugger),
        GetProcessPriorityBoost => process_priority_boost(false),
        SetProcessPriorityBoost => process_priority_boost(true),
        GetPriorityClass => thread_priority(false, false),
        GetThreadPriority => thread_priority(true, false),
        SetPriorityClass => thread_priority(false, true),
        SetThreadPriority => thread_priority(true, true),
    }
}
