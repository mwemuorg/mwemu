use std::mem::replace;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::controls::{
    DESKTOP_WINDOW, GWL_EXSTYLE, GWL_STYLE, GWLP_HINSTANCE, GWLP_ID, GWLP_USERDATA, WS_DISABLED,
};
use crate::windows::constants::errors::{
    ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS,
};

pub fn GetParent(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let parent = emu.guest_windows.get(hwnd).map(|w| w.parent);
    if parent.is_none() {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    }
    Ok(ApiExit::Return(parent.unwrap_or(0)))
}

pub fn SetParent(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, new_parent] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} new_parent={new_parent:#x}");
    let previous = if !emu.guest_windows.contains(hwnd)
        || new_parent != 0 && !emu.guest_windows.contains(new_parent)
    {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        0
    } else if hwnd == new_parent || emu.guest_windows.is_child(hwnd, new_parent) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    } else if let Some(window) = emu.guest_windows.get_mut(hwnd) {
        replace(&mut window.parent, new_parent)
    } else {
        0
    };
    Ok(ApiExit::Return(previous))
}

pub fn IsChild(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [parent, hwnd] = call.args(emu)?;
    log_api!(emu, "parent={parent:#x} hwnd={hwnd:#x}");
    let child = emu.guest_windows.is_child(parent, hwnd);
    Ok(ApiExit::Return(child.into()))
}

pub fn IsWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    Ok(ApiExit::Return(u64::from(
        hwnd == DESKTOP_WINDOW || emu.guest_windows.contains(hwnd),
    )))
}

pub fn IsWindowUnicode(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    Ok(ApiExit::Return(
        emu.guest_windows.get(hwnd).is_some_and(|w| w.wide).into(),
    ))
}

pub fn IsWindowEnabled(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    Ok(ApiExit::Return(
        emu.guest_windows
            .get(hwnd)
            .is_some_and(|w| w.enabled)
            .into(),
    ))
}

pub fn EnableWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, enable] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} enable={enable}");
    let disabled = emu.guest_windows.get_mut(hwnd).is_some_and(|window| {
        let previous = window.enabled;
        window.enabled = enable as u32 != 0;
        if window.enabled {
            window.style &= !WS_DISABLED;
        } else {
            window.style |= WS_DISABLED;
        }
        !previous
    });
    Ok(ApiExit::Return(disabled.into()))
}

pub fn GetDlgCtrlID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let id = emu.guest_windows.get(hwnd).map(|w| w.control_id as u32);
    if id.is_none() {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    }
    Ok(ApiExit::Return(id.unwrap_or(0).into()))
}

pub fn GetDlgItem(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let parent = call.arg(emu, 0)?;
    let id = call.arg_u32(emu, 1)?;
    log_api!(emu, "dialog={parent:#x} control_id={id}");
    let hwnd = emu.guest_windows.control(parent, id);
    Ok(ApiExit::Return(hwnd))
}

pub fn GetWindowThreadProcessId(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, process_id] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} process_id={process_id:#x}");
    let result = emu
        .guest_windows
        .get(hwnd)
        .ok_or(ERROR_INVALID_WINDOW_HANDLE)
        .and_then(|w| {
            if process_id != 0
                && (!emu
                    .maps
                    .validate_write_range(process_id, size_of::<u32>() as u64)
                    || !emu.maps.write_dword(process_id, w.process))
            {
                return Err(ERROR_NOACCESS);
            }
            Ok(w.thread)
        });
    let thread = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(thread))
}

pub(crate) fn window_long(
    emu: &mut Emu,
    call: WindowsAbi,
    setter: bool,
    pointer_width: bool,
) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let index = call.arg_i32(emu, 1)?;
    let value = if setter {
        let raw = call.arg(emu, 2)?;
        Some(if pointer_width {
            raw
        } else {
            u64::from(raw as u32)
        })
    } else {
        None
    };
    log_api!(emu, "hwnd={hwnd:#x} index={index}");
    let previous = if let Some(window) = emu.guest_windows.get_mut(hwnd) {
        match index {
            GWL_STYLE => {
                let prev = window.style;
                if let Some(v) = value {
                    window.style = v as u32;
                    window.enabled = window.style & WS_DISABLED == 0;
                }
                prev.into()
            }
            GWL_EXSTYLE => {
                let prev = window.extended_style;
                if let Some(v) = value {
                    window.extended_style = v as u32;
                }
                prev.into()
            }
            GWLP_ID | GWLP_USERDATA | GWLP_HINSTANCE => {
                let slot = match index {
                    GWLP_ID => &mut window.control_id,
                    GWLP_USERDATA => &mut window.user_data,
                    _ => &mut window.instance,
                };
                match value {
                    Some(v) => replace(slot, v),
                    None => *slot,
                }
            }
            _ => {
                return Ok(ApiExit::Unsupported);
            }
        }
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        0
    };
    Ok(ApiExit::Return(if pointer_width {
        previous
    } else {
        u64::from(previous as u32)
    }))
}
