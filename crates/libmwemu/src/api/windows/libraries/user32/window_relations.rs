use std::mem::replace;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::{
    ERROR_INVALID_INDEX, ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS,
};

pub(super) fn window_links(emu: &Emu, style: u32, hwnd: u64) -> Result<(u64, u64), u64> {
    if style & WS_CHILD != 0 {
        return emu
            .guest_windows
            .contains(hwnd)
            .then_some((hwnd, 0))
            .ok_or(ERROR_INVALID_WINDOW_HANDLE);
    }
    if hwnd == 0 || hwnd == DESKTOP_WINDOW {
        return Ok((0, 0));
    }
    let owner = emu
        .guest_windows
        .top_level(hwnd)
        .ok_or(ERROR_INVALID_WINDOW_HANDLE)?;
    Ok((0, owner))
}

pub fn GetParent(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let parent = emu.guest_windows.get(hwnd).map(|w| w.reported_parent());
    if parent.is_none() {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    }
    Ok(ApiExit::Return(parent.unwrap_or(0)))
}

pub(crate) fn get_window(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let command = call.arg_u32(emu, 1)?;
    log_api!(emu, "hwnd={hwnd:#x} command={command}");
    if command > GW_ENABLEDPOPUP {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let windows = &emu.guest_windows;
    if hwnd == DESKTOP_WINDOW {
        let result = match command {
            GW_CHILD => windows.children(0).next().map_or(0, |(id, _)| id),
            GW_HWNDFIRST | GW_HWNDLAST | GW_ENABLEDPOPUP => hwnd,
            _ => 0,
        };
        return Ok(ApiExit::Return(result));
    }
    let Some(window) = windows.get(hwnd) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };

    // Use the same stable order as EnumWindows, restricted to direct siblings.
    let mut siblings = windows.children(window.parent);
    let related = match command {
        GW_HWNDFIRST => siblings.next(),
        GW_HWNDLAST => siblings.next_back(),
        GW_HWNDNEXT => siblings.skip_while(|&(id, _)| id != hwnd).nth(1),
        GW_HWNDPREV => siblings.rev().skip_while(|&(id, _)| id != hwnd).nth(1),
        GW_CHILD => windows.children(hwnd).next(),
        GW_ENABLEDPOPUP => {
            let popup = windows
                .children(0)
                .find(|(_, candidate)| candidate.owner == hwnd && candidate.enabled);
            return Ok(ApiExit::Return(popup.map_or(hwnd, |(id, _)| id)));
        }
        GW_OWNER => return Ok(ApiExit::Return(window.owner)),
        _ => None,
    };
    Ok(ApiExit::Return(related.map_or(0, |(id, _)| id)))
}

pub(crate) fn get_ancestor(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let flags = call.arg_u32(emu, 1)?;
    log_api!(emu, "hwnd={hwnd:#x} flags={flags}");
    let windows = &emu.guest_windows;
    let ancestor = match flags {
        GA_PARENT => windows.get(hwnd).map(|w| {
            if w.parent == 0 {
                DESKTOP_WINDOW
            } else {
                w.parent
            }
        }),
        GA_ROOT => windows.top_level(hwnd),
        GA_ROOTOWNER => windows.root_owner(hwnd),
        _ => {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            return Ok(ApiExit::Return(0));
        }
    };
    Ok(ApiExit::Return(ancestor.unwrap_or_else(|| {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        0
    })))
}

pub fn SetParent(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, new_parent] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} new_parent={new_parent:#x}");
    let previous = if !emu.guest_windows.contains(hwnd)
        || new_parent != 0 && !emu.guest_windows.contains(new_parent)
    {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        0
    } else if emu.guest_windows.depends_on(new_parent, hwnd) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    } else if let Some(window) = emu.guest_windows.get_mut(hwnd) {
        if window.owner != 0 && new_parent != 0 {
            return Ok(ApiExit::Unsupported);
        }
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

pub(super) fn set_enabled(emu: &mut Emu, hwnd: u64, enabled: bool) -> bool {
    emu.guest_windows.get_mut(hwnd).is_some_and(|window| {
        let previous = window.enabled;
        window.enabled = enabled;
        if window.enabled {
            window.style &= !WS_DISABLED;
        } else {
            window.style |= WS_DISABLED;
        }
        !previous
    })
}

pub fn EnableWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, enable] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} enable={enable}");
    let disabled = set_enabled(emu, hwnd, enable as u32 != 0);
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
            DWLP_MSGRESULT => {
                let Some(dialog) = window.dialog.as_mut() else {
                    return Ok(ApiExit::Unsupported);
                };
                match value {
                    Some(v) => replace(&mut dialog.message_result, v),
                    None => dialog.message_result,
                }
            }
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
            GWLP_HWNDPARENT if !setter => window.parent_or_owner(),
            GWLP_WNDPROC => {
                if !pointer_width && emu.cfg.arch.is_64bits() {
                    emu.set_last_error(ERROR_INVALID_INDEX);
                    return Ok(ApiExit::Return(0));
                }
                let Some(slot) = window.window_procedure.as_mut() else {
                    // Built-in controls do not expose guest code for their default procedure.
                    return Ok(ApiExit::Unsupported);
                };
                match value {
                    Some(v) => replace(slot, v),
                    None => *slot,
                }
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
