use goblin::pe::subsystem::IMAGE_SUBSYSTEM_WINDOWS_GUI;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::dispatch_api;
use crate::api::windows::Continuation;
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{
    pointer_size, read_array, read_guest_bytes, writable_pointer, write_pointer,
};
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::{
    files, ipc, process, sections, security, security_descriptor, threads,
};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::nls::{CP_IBM437, CP_UTF8, CP_WINDOWS_1252};
use crate::windows::constants::process::*;
use crate::windows::constants::security::{CURRENT_THREAD_EFFECTIVE_TOKEN, GENERIC_ALL};
use crate::windows::time::guest_file_time;

const DEFAULT_INPUT_MODE: u32 = 0x7; // Processed, line and echo input.
const DEFAULT_OUTPUT_MODE: u32 = 0x3; // Processed output and wrapping.
const INPUT_MODE_MASK: u32 = 0x3ff;
const OUTPUT_MODE_MASK: u32 = 0x1f;

pub(crate) fn console_mode(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let [handle, argument] = call.args(emu)?;
    let result = (|| {
        let (selector, mode) = emu
            .handle_management
            .console(handle)
            .ok_or(ERROR_INVALID_HANDLE)?;
        if set {
            let new_mode = argument as u32;
            let allowed = if selector == STD_INPUT_HANDLE {
                INPUT_MODE_MASK
            } else {
                OUTPUT_MODE_MASK
            };
            if new_mode & !allowed != 0 {
                return Err(ERROR_INVALID_PARAMETER);
            }
            emu.handle_management.set_console_mode(selector, new_mode);
        } else if !emu.maps.write_bytes(argument, &mode.to_le_bytes()) {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(emu, "handle={handle:#x}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn current_handle(emu: &mut Emu, _call: WindowsAbi, thread: bool) -> ApiResult {
    let handle = if thread {
        NT_CURRENT_THREAD
    } else {
        NT_CURRENT_PROCESS
    };
    log_api!(emu, "=> 0x{:x}", handle);
    Ok(ApiExit::Return(handle))
}

pub(crate) fn standard_console(emu: &mut Emu, selector: u32) -> Option<u64> {
    let (index, mode) = match selector {
        STD_INPUT_HANDLE => (0, DEFAULT_INPUT_MODE),
        STD_OUTPUT_HANDLE => (1, DEFAULT_OUTPUT_MODE),
        STD_ERROR_HANDLE => (2, DEFAULT_OUTPUT_MODE),
        _ => return None,
    };
    if let Some(streams) = emu
        .windows_child
        .as_ref()
        .and_then(|child| child.standard_handles)
    {
        return Some(streams[index]);
    }
    if emu.console_state.attached == Some(false) {
        return Some(0);
    }
    Some(emu.handle_management.console_handle(selector, mode))
}

fn standard_handle(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let selector = call.arg_u32(emu, 0)?;
    let handle = standard_console(emu, selector).unwrap_or_else(|| {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        INVALID_HANDLE_VALUE_64
    });
    log_api!(emu, "selector=0x{:x} => 0x{:x}", selector, handle);
    Ok(ApiExit::Return(handle))
}

fn handle_information(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let [handle, argument] = call.args(emu)?;
    let flags = if set { call.arg_u32(emu, 2)? } else { 0 };
    let Some(attributes) = emu.handle_management.handle_attributes(handle) else {
        if emu.handle_management.contains_handle(handle) || type_name(emu, handle).is_some() {
            return Ok(ApiExit::Unsupported);
        }
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    if set {
        let mask = argument as u32;
        log_api!(emu, "handle={handle:#x} mask={mask:#x} flags={flags:#x}");
        if mask & !(HANDLE_FLAG_INHERIT | HANDLE_FLAG_PROTECT_FROM_CLOSE) != 0
            || mask & flags & HANDLE_FLAG_PROTECT_FROM_CLOSE != 0
        {
            return Ok(ApiExit::Unsupported);
        }
        if mask & HANDLE_FLAG_INHERIT != 0
            && emu
                .handle_management
                .set_handle_inherit(handle, flags & HANDLE_FLAG_INHERIT != 0)
                .is_none()
        {
            return Ok(ApiExit::Unsupported);
        }
    } else {
        let flags = if attributes & OBJ_INHERIT != 0 {
            HANDLE_FLAG_INHERIT
        } else {
            0
        };
        log_api!(
            emu,
            "handle={handle:#x} output={argument:#x} flags={flags:#x}"
        );
        if argument == 0 || !emu.maps.write_dword(argument, flags) {
            return Ok(ApiExit::bad_address(emu));
        }
    }
    Ok(ApiExit::Return(1))
}

fn close(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "handle={handle:#x}");
    // NtClose accepts the process, thread, session and token pseudo-handles (-1 through -6).
    let pseudo = (CURRENT_THREAD_EFFECTIVE_TOKEN as i64..=NT_CURRENT_PROCESS as i64)
        .contains(&(extend_handle(emu, handle) as i64));
    let closed = pseudo || close_object(emu, handle);
    let status = if native {
        if closed {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_HANDLE
        }
    } else {
        if !closed {
            emu.set_last_error(ERROR_INVALID_HANDLE);
        }
        u64::from(closed)
    };
    if !closed && handle != 0 && emu.raise_on_invalid_handle_close {
        return Ok(ApiExit::resume(Some(status), Continuation::InvalidHandle));
    }
    Ok(ApiExit::Return(status))
}

pub(crate) fn close_object(emu: &mut Emu, handle: u64) -> bool {
    if let Some(name) = emu.section_handles.remove(&handle) {
        emu.last_closed_section_dll = Some(name);
        return true;
    }
    if let Some(job) = emu.handle_management.completions.jobs.get(&handle)
        && job.kill_on_close
    {
        let pids: Vec<_> = job.members.iter().copied().collect();
        let now = guest_file_time(emu);
        for pid in pids {
            emu.handle_management.terminate_child(pid, 0, now, 0);
            emu.handle_management.release_child(pid);
        }
    }
    files::information::unlink_on_close(emu, handle);
    let bootstrap_file = emu.file_handles.remove(&handle).is_some();
    bootstrap_file
        || emu.file_image_sections.remove(&handle).is_some()
        || emu.known_dll_dir_handles.remove(&handle)
        || emu.symbolic_link_targets.remove(&handle).is_some()
        || ipc::close(emu, handle)
        || sections::close(emu, handle)
        || emu.handle_management.close_registry_key(handle)
        || emu.handle_management.close_handle(handle)
}

pub(crate) fn dispatch_nt(service: NtApi, emu: &mut Emu, call: WindowsAbi) -> bool {
    match service {
        NtApi::NtClose => {
            dispatch_api!(emu, NtApi::NtClose.layout(call) => close(true))
        }
        NtApi::NtDuplicateObject => {
            dispatch_api!(emu, NtApi::NtDuplicateObject.layout(call) => duplicate(true))
        }
        NtApi::NtQueryVolumeInformationFile => {
            dispatch_api!(emu, NtApi::NtQueryVolumeInformationFile.layout(call) => files::query_volume_information())
        }
        NtApi::NtQueryObject => {
            dispatch_api!(emu, NtApi::NtQueryObject.layout(call) => native_query_object())
        }
        NtApi::NtOpenProcessToken => security::native_open_process_token(emu, call),
        NtApi::NtQueryInformationToken => {
            dispatch_api!(emu, NtApi::NtQueryInformationToken.layout(call) => security::native_query_token())
        }
        NtApi::NtSetSecurityObject => {
            dispatch_api!(emu, NtApi::NtSetSecurityObject.layout(call) => security_descriptor::set_waitable_security())
        }
        NtApi::NtAccessCheck => {
            dispatch_api!(emu, NtApi::NtAccessCheck.layout(call) => security::native_access_check())
        }
        NtApi::NtOpenProcess => {
            dispatch_api!(emu, NtApi::NtOpenProcess.layout(call) => process::native_open_process())
        }
        NtApi::NtSetInformationThread => {
            dispatch_api!(emu, NtApi::NtSetInformationThread.layout(call) => threads::set_thread_information())
        }
        _ => return false,
    }
    true
}

fn extend_handle(emu: &Emu, handle: u64) -> u64 {
    if emu.cfg.arch.is_64bits() {
        handle
    } else {
        handle as u32 as i32 as i64 as u64
    }
}

fn pseudo_type_name(emu: &Emu, handle: u64) -> Option<&'static str> {
    match extend_handle(emu, handle) {
        NT_CURRENT_PROCESS => Some("Process"),
        NT_CURRENT_THREAD => Some("Thread"),
        _ => None,
    }
}

pub(super) fn type_name(emu: &Emu, handle: u64) -> Option<&'static str> {
    if let Some(name) = pseudo_type_name(emu, handle) {
        return Some(name);
    }
    if emu.file_handles.contains_key(&handle) {
        Some("File")
    } else if emu.section_handles.contains_key(&handle)
        || emu.file_image_sections.contains_key(&handle)
    {
        Some("Section")
    } else if emu.known_dll_dir_handles.contains(&handle) {
        Some("Directory")
    } else if emu.symbolic_link_targets.contains_key(&handle) {
        Some("SymbolicLink")
    } else {
        emu.handle_management.native_type_name(handle)
    }
}

fn write_object_type(emu: &mut Emu, name: &str, output: u64, capacity: u32, returned: u64) -> u64 {
    // PUBLIC_OBJECT_TYPE_INFORMATION starts with UNICODE_STRING and 22 reserved ULONGs.
    let width = pointer_size(emu);
    let header_size = 2 * width as usize + size_of::<[u32; 22]>();
    let text: Vec<u8> = name
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let written = header_size + text.len();
    // The WOW64 thunk checks the aligned size, then reports the bytes copied to the 32-bit layout.
    let required = written.next_multiple_of(size_of::<u64>());
    if returned != 0
        && !emu
            .maps
            .validate_write_range(returned, size_of::<u32>() as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    if (capacity as usize) < required {
        if returned != 0 {
            emu.maps.write_dword(returned, required as u32);
        }
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if output == 0 || !emu.maps.validate_write_range(output, required as u64) {
        return STATUS_ACCESS_VIOLATION;
    }
    let mut bytes = vec![0; written];
    bytes[..2].copy_from_slice(&((text.len() - 2) as u16).to_le_bytes());
    bytes[2..4].copy_from_slice(&(text.len() as u16).to_le_bytes());
    bytes[header_size..].copy_from_slice(&text);
    emu.maps.write_bytes(output, &bytes);
    write_pointer(emu, output + width, output + header_size as u64);
    if returned != 0 {
        let length = if width == 4 { written } else { required };
        emu.maps.write_dword(returned, length as u32);
    }
    STATUS_SUCCESS
}

fn query_handle_flags(
    emu: &mut Emu,
    handle: u64,
    output: u64,
    capacity: u32,
    returned: u64,
) -> Option<u64> {
    if !emu.maps.validate_write_range(output, capacity as u64)
        || (returned != 0
            && !emu
                .maps
                .validate_write_range(returned, size_of::<u32>() as u64))
    {
        return Some(STATUS_ACCESS_VIOLATION);
    }
    let attributes = if let Some(attributes) = emu.handle_management.handle_attributes(handle) {
        attributes
    } else if pseudo_type_name(emu, handle).is_some() {
        0
    } else if type_name(emu, handle).is_some() || emu.handle_management.contains_handle(handle) {
        return None;
    } else {
        return Some(STATUS_INVALID_HANDLE);
    };

    // No modeled handle can acquire ProtectFromClose.
    let flags = [u8::from(attributes & OBJ_INHERIT != 0), 0];
    let status = if (capacity as usize) < flags.len() {
        STATUS_INFO_LENGTH_MISMATCH
    } else {
        emu.maps.write_bytes(output, &flags);
        STATUS_SUCCESS
    };
    if returned != 0 {
        emu.maps.write_dword(returned, flags.len() as u32);
    }
    Some(status)
}

fn native_query_object(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, class, output, capacity, returned] = call.args(emu)?;
    let class = class as u32;
    log_api!(
        emu,
        "handle={handle:#x} class={class} capacity={}",
        capacity as u32
    );
    let status = match class {
        OBJECT_TYPE_INFORMATION => {
            if let Some(name) = type_name(emu, handle) {
                Some(write_object_type(
                    emu,
                    name,
                    output,
                    capacity as u32,
                    returned,
                ))
            } else {
                (!emu.handle_management.contains_handle(handle)).then_some(STATUS_INVALID_HANDLE)
            }
        }
        OBJECT_HANDLE_FLAG_INFORMATION => {
            query_handle_flags(emu, handle, output, capacity as u32, returned)
        }
        _ => None,
    };
    let Some(status) = status else {
        return Ok(ApiExit::Unsupported);
    };
    Ok(ApiExit::Return(status))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct ConsoleState {
    attached: Option<bool>,
    pub(super) ignore_ctrl_c: bool,
    control_handlers: Vec<u64>,
    input_cp: u32,
    output_cp: u32,
    size: u32,
    visible: bool,
}

impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            attached: None,
            ignore_ctrl_c: false,
            control_handlers: Vec::new(),
            input_cp: CP_IBM437,
            output_cp: CP_IBM437,
            size: 25,
            visible: true,
        }
    }
}

pub(crate) fn generate_console_ctrl_event(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let event = call.arg_u32(emu, 0)?;
    let group = call.arg_u32(emu, 1)?;
    log_api!(emu, "event={event} process_group={group}");
    let error = if !matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        ERROR_INVALID_PARAMETER
    } else if !has_console(emu) {
        ERROR_INVALID_HANDLE
    } else if group == 0 || group as u64 == process::current_process_id(emu) {
        return Ok(ApiExit::Unsupported);
    } else if let Some(child) = emu.handle_management.child(group)
        && child.new_process_group
    {
        // A retained process handle can outlive the last recipient in the group.
        if child.exit_code.is_some() || event == CTRL_C_EVENT {
            return Ok(ApiExit::Return(1));
        }
        return Ok(ApiExit::Unsupported);
    } else {
        ERROR_INVALID_PARAMETER
    };
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

pub(crate) fn set_console_ctrl_handler(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handler = call.arg(emu, 0)?;
    let add = call.arg_u32(emu, 1)? != 0;
    log_api!(emu, "handler={handler:#x} add={add}");
    let console = &mut emu.console_state;
    if handler == 0 {
        console.ignore_ctrl_c = add;
    } else if add {
        console.control_handlers.push(handler);
    } else if let Some(index) = console
        .control_handlers
        .iter()
        .rposition(|&entry| entry == handler)
    {
        console.control_handlers.remove(index);
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn cursor_info(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let [handle, ptr] = call.args(emu)?;
    let result = (|| {
        if emu
            .handle_management
            .console(handle)
            .is_none_or(|(s, _)| s == STD_INPUT_HANDLE)
        {
            return Err(ERROR_INVALID_HANDLE);
        }
        if ptr == 0 {
            return Err(ERROR_NOACCESS);
        }
        if set {
            let bytes = read_array::<8>(emu, ptr).ok_or(ERROR_NOACCESS)?;
            let size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if !(1..=100).contains(&size) {
                return Err(ERROR_INVALID_PARAMETER);
            }
            emu.console_state.size = size;
            emu.console_state.visible = bytes[4..].iter().any(|&b| b != 0);
        } else {
            let mut bytes = [0; 8];
            bytes[..4].copy_from_slice(&emu.console_state.size.to_le_bytes());
            bytes[4..].copy_from_slice(&u32::from(emu.console_state.visible).to_le_bytes());
            if !emu.maps.validate_write_range(ptr, 8) || !emu.maps.write_bytes(ptr, &bytes) {
                return Err(ERROR_NOACCESS);
            }
        }
        Ok(())
    })();
    log_api!(emu, "handle={handle:#x}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn input_event_count(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [h, out] = call.args(emu)?;
    let result = if emu
        .handle_management
        .console(h)
        .is_none_or(|(s, _)| s != STD_INPUT_HANDLE)
    {
        Err(ERROR_INVALID_HANDLE)
    } else if out == 0 || !emu.maps.validate_write_range(out, 4) || !emu.maps.write_dword(out, 0) {
        Err(ERROR_NOACCESS)
    } else {
        Ok(())
    };
    log_api!(emu, "handle={h:#x}");
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn write_console(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let buffer = call.arg(emu, 1)?;
    let count = call.arg_u32(emu, 2)?;
    let written = call.arg(emu, 3)?;
    let reserved = call.arg(emu, 4)?;
    log_api!(
        emu,
        "console={handle:#x} buffer={buffer:#x} characters={count} written={written:#x} reserved={reserved:#x}"
    );
    let result = (|| {
        if reserved != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let Some((selector, _)) = emu.handle_management.console(handle) else {
            return Err(ERROR_INVALID_HANDLE);
        };
        if selector == STD_INPUT_HANDLE {
            return Err(ERROR_INVALID_HANDLE);
        }
        if written != 0 && !emu.maps.validate_write_range(written, 4) {
            return Err(ERROR_NOACCESS);
        }
        let size = u64::from(count) * if wide { 2 } else { 1 };
        if size > emu.maps.max_alloc_size {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        if count != 0 {
            let bytes = read_guest_bytes(emu, buffer, size as usize).ok_or(ERROR_NOACCESS)?;
            let units = if wide {
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect::<Vec<_>>()
            } else if emu.console_state.output_cp as u64 == CP_UTF8 {
                String::from_utf8_lossy(&bytes).encode_utf16().collect()
            } else {
                let encoding = if emu.console_state.output_cp == CP_WINDOWS_1252 {
                    Encoding::Ansi
                } else {
                    Encoding::Oem
                };
                bytes.into_iter().map(|b| encoding.decode_byte(b)).collect()
            };
            emu.emulated_stdout
                .extend(String::from_utf16_lossy(&units).bytes());
        }
        if written != 0 {
            emu.maps.write_dword(written, count);
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) enum ConsoleAction {
    Allocate,
    Attach,
    Free,
}

pub(crate) fn has_console(emu: &Emu) -> bool {
    emu.console_state.attached.unwrap_or_else(|| {
        let subsystem = emu
            .pe64
            .as_ref()
            .map(|pe| pe.opt.subsystem)
            .or_else(|| emu.pe32.as_ref().map(|pe| pe.opt.subsystem));
        subsystem != Some(IMAGE_SUBSYSTEM_WINDOWS_GUI)
    })
}

pub(crate) fn console_attachment(
    emu: &mut Emu,
    call: WindowsAbi,
    action: ConsoleAction,
) -> ApiResult {
    let pid = if matches!(action, ConsoleAction::Attach) {
        Some(call.arg_u32(emu, 0)?)
    } else {
        None
    };
    let attach = !matches!(action, ConsoleAction::Free);
    log_api!(emu, "process_id={pid:?} attach={attach}");
    if attach && has_console(emu) {
        emu.set_last_error(ERROR_ACCESS_DENIED);
        return Ok(ApiExit::Return(0));
    }
    if let Some(pid) = pid
        && pid != ATTACH_PARENT_PROCESS
    {
        emu.set_last_error(if pid == process::current_process_id(emu) as u32 {
            ERROR_INVALID_HANDLE
        } else {
            ERROR_INVALID_PARAMETER
        });
        return Ok(ApiExit::Return(0));
    }
    if !attach {
        emu.handle_management.detach_console();
    }
    emu.console_state = ConsoleState {
        attached: Some(attach),
        ..ConsoleState::default()
    };
    Ok(ApiExit::Return(1))
}

pub(crate) fn console_window(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The guest console has standard handles but no top-level window.
    log_api!(emu, "window=NULL");
    Ok(ApiExit::Return(0))
}

pub(crate) fn console_process_list(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let capacity = call.arg_u32(emu, 1)?;
    log_api!(emu, "process_list={output:#x} capacity={capacity}");
    if !has_console(emu) {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    // Only the emulated process is attached to this console.
    if capacity == 0 || output == 0 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let pid = process::current_process_id(emu) as u32;
    if !emu.maps.write_dword(output, pid) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn console_code_page(emu: &mut Emu, _call: WindowsAbi, output: bool) -> ApiResult {
    let code_page = if output {
        emu.console_state.output_cp
    } else {
        emu.console_state.input_cp
    };
    log_api!(emu, "=> {code_page}");
    Ok(ApiExit::Return(code_page as u64))
}

pub(crate) fn set_console_code_page(emu: &mut Emu, call: WindowsAbi, output: bool) -> ApiResult {
    let code_page = call.arg_u32(emu, 0)?;
    log_api!(emu, "code_page={code_page}");
    if !matches!(code_page, CP_IBM437 | CP_WINDOWS_1252) && code_page as u64 != CP_UTF8 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    if output {
        emu.console_state.output_cp = code_page;
    } else {
        emu.console_state.input_cp = code_page;
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn duplicate(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let api = if native {
        "NtDuplicateObject"
    } else {
        "DuplicateHandle"
    };
    let [
        source_process,
        source,
        target_process,
        output,
        desired_access,
        inherit,
        options,
    ] = call.args(emu)?;
    log_api!(
        emu,
        "source_process={source_process:#x} source_handle={source:#x} target_process={target_process:#x} target_handle={output:#x} desired_access={desired_access:#x} handle_attributes={inherit} options={options:#x}"
    );
    let options = options as u32;
    let copy_attributes = native && options & DUPLICATE_SAME_ATTRIBUTES != 0;
    let attributes = if copy_attributes {
        // Pseudo-handles have no inheritable handle-table entry.
        emu.handle_management
            .handle_attributes(source)
            .unwrap_or_default()
    } else if native {
        inherit as u32
    } else if inherit as u32 != 0 {
        OBJ_INHERIT
    } else {
        0
    };
    // With no target process the caller asks only to close its temporary copy.
    if options == DUPLICATE_CLOSE_SOURCE && target_process == 0 && output == 0 {
        let status = match process::require_memory_access(emu, source_process, PROCESS_DUP_HANDLE) {
            Err(status) => status,
            Ok(()) if close_object(emu, source) => STATUS_SUCCESS,
            Ok(()) => STATUS_INVALID_HANDLE,
        };
        return duplicate_result(emu, native, status);
    }
    if options & DUPLICATE_CLOSE_SOURCE != 0 || output == 0 || attributes & !OBJ_INHERIT != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let mut error = STATUS_INVALID_HANDLE;
    let valid_output = writable_pointer(emu, output);
    let result = if !valid_output {
        error = STATUS_ACCESS_VIOLATION;
        None
    } else if options
        & !(DUPLICATE_SAME_ACCESS | if native { DUPLICATE_SAME_ATTRIBUTES } else { 0 })
        != 0
    {
        error = STATUS_INVALID_PARAMETER;
        None
    } else if let Err(status) =
        process::require_memory_access(emu, source_process, PROCESS_DUP_HANDLE)
            .and_then(|()| process::require_memory_access(emu, target_process, PROCESS_DUP_HANDLE))
    {
        error = status;
        None
    } else if options & DUPLICATE_SAME_ACCESS != 0
        && let Some(handle) = emu
            .handle_management
            .duplicate_file_handle(source, attributes)
    {
        Some(handle)
    } else if options & DUPLICATE_SAME_ACCESS != 0
        && let Some(handle) = emu
            .handle_management
            .duplicate_console_handle(source, attributes)
    {
        Some(handle)
    } else if let Some(NativeObject::ConsoleDevice { access, .. }) =
        emu.handle_management.native_object(source)
    {
        let requested = if options & DUPLICATE_SAME_ACCESS != 0 {
            access
        } else {
            desired_access as u32
        };
        if requested & !access != 0 {
            error = STATUS_ACCESS_DENIED;
            None
        } else {
            Some(
                emu.handle_management
                    .insert_native_object(NativeObject::ConsoleDevice {
                        access: requested,
                        attributes,
                    }),
            )
        }
    } else if let Some((id, access)) = emu.handle_management.waitable_handle(source) {
        let requested = if options & DUPLICATE_SAME_ACCESS != 0 {
            access
        } else {
            desired_access as u32
        };
        if requested & !access != 0 {
            return Ok(ApiExit::Unsupported);
        }
        Some(
            emu.handle_management
                .open_waitable(id, requested, attributes),
        )
    } else if let Some((id, access)) = threads::resolve_thread_handle(emu, source) {
        let requested = if options & DUPLICATE_SAME_ACCESS != 0 {
            access
        } else {
            desired_access as u32
        };
        if requested & !access != 0 {
            error = STATUS_ACCESS_DENIED;
            None
        } else {
            Some(
                emu.handle_management
                    .insert_thread_handle(id, requested, attributes) as u64,
            )
        }
    } else if let Some(pid) = emu.handle_management.process_handle_id(source) {
        let rights = emu
            .handle_management
            .process_access(source)
            .unwrap_or_default();
        let desired = desired_access as u32;
        if options & DUPLICATE_SAME_ACCESS == 0 && desired & !rights != 0 {
            return Ok(ApiExit::Unsupported);
        }
        Some(u64::from(emu.handle_management.insert_process_handle(
            pid,
            if options & DUPLICATE_SAME_ACCESS != 0 {
                rights
            } else {
                desired
            },
            attributes,
        )))
    } else if source
        == if emu.cfg.arch.is_64bits() {
            NT_CURRENT_PROCESS
        } else {
            u64::from(NT_CURRENT_PROCESS as u32)
        }
    {
        let rights = if options & DUPLICATE_SAME_ACCESS != 0 {
            GENERIC_ALL
        } else {
            desired_access as u32
        };
        Some(u64::from(emu.handle_management.insert_process_handle(
            process::current_process_id(emu) as u32,
            rights,
            attributes,
        )))
    } else if emu.handle_management.contains_handle(source)
        || emu.file_handles.contains_key(&source)
        || emu.section_handles.contains_key(&source)
        || emu.file_image_sections.contains_key(&source)
        || emu.known_dll_dir_handles.contains(&source)
        || emu.symbolic_link_targets.contains_key(&source)
    {
        return Ok(ApiExit::Unsupported);
    } else {
        None
    };
    if valid_output {
        write_pointer(emu, output, result.unwrap_or_default());
    }
    duplicate_result(
        emu,
        native,
        if result.is_some() {
            STATUS_SUCCESS
        } else {
            error
        },
    )
}

fn duplicate_result(emu: &mut Emu, native: bool, status: u64) -> ApiResult {
    if native {
        Ok(ApiExit::Return(status))
    } else {
        if status != STATUS_SUCCESS {
            emu.set_last_error(match status {
                STATUS_ACCESS_VIOLATION => ERROR_NOACCESS,
                STATUS_INVALID_PARAMETER => ERROR_INVALID_PARAMETER,
                STATUS_ACCESS_DENIED => ERROR_ACCESS_DENIED,
                _ => ERROR_INVALID_HANDLE,
            });
        }
        Ok(ApiExit::Return((status == STATUS_SUCCESS) as u64))
    }
}

pub(crate) fn set_handle_count(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let requested = call.arg_u32(emu, 0)?;
    log_api!(emu, "count={requested}");
    Ok(ApiExit::Return(u64::from(requested)))
}

windows_exports! {
    Kernel32, EXPORTS, {
        GetConsoleMode => console_mode(false),
        SetConsoleMode => console_mode(true),
    }
}

windows_exports! {
    Kernel32, OBJECTS, {
        GetCurrentProcess => current_handle(false),
        GetCurrentThread => current_handle(true),
        GetStdHandle => standard_handle(),
        CloseHandle => close(false),
        GetHandleInformation => handle_information(false),
        SetHandleInformation => handle_information(true),
        DuplicateHandle => duplicate(false),
    }
}
