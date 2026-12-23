use goblin::pe::header::Header;
use goblin::pe::subsystem::IMAGE_SUBSYSTEM_WINDOWS_CUI;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_array;
use crate::winapi::common::process::query_current_process;
use crate::windows::constants::errors::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_HANDLE, ERROR_NOACCESS, ERROR_NOT_GUI_PROCESS,
};
use crate::windows::constants::process::WAIT_FAILED;

const KEYBOARD_BYTES: usize = 256;
const DESKTOP_CENTER: [i32; 2] = [960, 540];

pub fn WaitForInputIdle(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let timeout = call.arg_u32(emu, 1)?;
    log_api!(emu, "process={process:#x} timeout_ms={timeout}");
    // Only the immediate failure paths are modeled. A GUI wait needs the
    // target process's startup event, independent of the caller's queue.
    let current = query_current_process(emu, process);
    let pending_console = emu
        .handle_management
        .child_for_handle(process, false)
        .and_then(|child| child.pending_image.as_deref())
        .and_then(|bytes| Header::parse(bytes).ok())
        .and_then(|header| header.optional_header)
        .is_some_and(|optional| optional.windows_fields.subsystem == IMAGE_SUBSYSTEM_WINDOWS_CUI);
    let windows = &emu.guest_windows;
    let error = if !current && emu.handle_management.process_handle_id(process).is_none() {
        ERROR_INVALID_HANDLE
    } else if pending_console
        || (current && windows.user.gui_threads.is_empty() && windows.enumerate(0).is_empty())
    {
        ERROR_NOT_GUI_PROCESS
    } else {
        return Ok(ApiExit::Unsupported);
    };
    emu.set_last_error(error);
    Ok(ApiExit::Return(WAIT_FAILED))
}

pub fn BlockInput(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let block = call.arg_u32(emu, 0)? != 0;
    let thread = emu.current_thread().id;
    let owner = emu.guest_windows.user.input_blocked_by;
    let ok = if block {
        owner.is_none()
    } else {
        owner == Some(thread)
    };
    log_api!(emu, "block={block} thread={thread} => {ok}");
    if ok {
        emu.guest_windows.user.input_blocked_by = block.then_some(thread);
    } else {
        emu.set_last_error(ERROR_ACCESS_DENIED);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub fn GetKeyboardState(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let buffer = call.arg(emu, 0)?;
    let thread = emu.current_thread().id;
    log_api!(emu, "key_state={buffer:#x}");
    let ok = buffer != 0
        && emu.maps.validate_write_range(buffer, KEYBOARD_BYTES as u64)
        && match emu.keyboard_state.get(&thread) {
            Some(state) => state.len() == KEYBOARD_BYTES && emu.maps.write_bytes(buffer, state),
            None => emu.maps.write_bytes(buffer, &[0; KEYBOARD_BYTES]),
        };
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub fn SetKeyboardState(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let buffer = call.arg(emu, 0)?;
    let thread = emu.current_thread().id;
    log_api!(emu, "key_state={buffer:#x}");
    let state = read_array::<KEYBOARD_BYTES>(emu, buffer).filter(|_| buffer != 0);
    let ok = state.is_some();
    if let Some(bytes) = state {
        emu.keyboard_state.insert(thread, bytes.to_vec());
    } else {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub(crate) fn GetKeyState(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let key = call.arg_u32(emu, 0)?;
    log_api!(emu, "virtual_key={key:#x}");
    let byte = emu
        .keyboard_state
        .get(&emu.current_thread().id)
        .and_then(|state| state.get(key as usize))
        .copied()
        .unwrap_or(0);
    let result = (u16::from(byte & 0x80) << 8) | u16::from(byte & 1);
    Ok(ApiExit::Return(result.into()))
}

pub(crate) fn cursor(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let point = call.arg(emu, 0)?;
    log_api!(emu, "point={point:#x}");
    let [x, y] = emu
        .guest_windows
        .user
        .cursor_position
        .unwrap_or(DESKTOP_CENTER);
    let ok = point != 0
        && emu
            .maps
            .validate_write_range(point, size_of::<[i32; 2]>() as u64)
        && emu.maps.write_dword(point, x as u32)
        && emu
            .maps
            .write_dword(point + size_of::<i32>() as u64, y as u32);
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub fn IsGUIThread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let convert = call.arg_i32(emu, 0)? != 0;
    let thread = emu.current_thread().id;
    if convert {
        emu.guest_windows.user.gui_threads.insert(thread);
    }
    let result = emu.guest_windows.user.gui_threads.contains(&thread);
    log_api!(emu, "thread={thread} convert={convert} is_gui={result}");
    Ok(ApiExit::Return(result.into()))
}

pub fn IsProcessDPIAware(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(emu.guest_windows.user.dpi_aware.into()))
}

pub fn SetProcessDPIAware(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    emu.guest_windows.user.dpi_aware = true;
    log_api!(emu);
    Ok(ApiExit::Return(1))
}
