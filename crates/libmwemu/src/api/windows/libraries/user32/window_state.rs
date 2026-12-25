use super::display_profile::insets;
use super::rectangles::Rect;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_array;
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::{
    ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS,
};

const SWP_NOSIZE: u32 = 1;
const SWP_NOMOVE: u32 = 2;
const SWP_NOZORDER: u32 = 4;
const SWP_NOACTIVATE: u32 = 0x10;
const SWP_SHOWWINDOW: u32 = 0x40;
const SWP_HIDEWINDOW: u32 = 0x80;
pub(super) const SCREEN_WIDTH: i32 = 1920;
pub(super) const SCREEN_HEIGHT: i32 = 1080;
pub(super) const WORK_HEIGHT: i32 = 1040;
const CW_USEDEFAULT: i32 = i32::MIN;

fn extent(value: i32, default: i32) -> i32 {
    if value == CW_USEDEFAULT {
        default
    } else {
        value
    }
}

pub(super) struct Geometry {
    pub client: Rect,
    pub origin: [i32; 2],
    outer: Rect,
}

pub(super) fn geometry(emu: &Emu, hwnd: u64) -> Option<Geometry> {
    if hwnd == DESKTOP_WINDOW {
        let desktop = Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT);
        return Some(Geometry {
            client: desktop,
            origin: [0; 2],
            outer: desktop,
        });
    }

    let window = emu.guest_windows.get(hwnd)?;
    let [x, y, width, height] = window.bounds;
    let (mut x, mut y) = (extent(x, 0), extent(y, 0));
    let width = extent(width, SCREEN_WIDTH).max(0);
    let height = extent(height, WORK_HEIGHT).max(0);
    let mut parent = window.parent;
    while let Some(w) = emu.guest_windows.get(parent) {
        let [left, top] = insets(w.style, w.extended_style, w.menu != 0);
        x = x.wrapping_add(extent(w.bounds[0], 0)).wrapping_add(left);
        y = y.wrapping_add(extent(w.bounds[1], 0)).wrapping_add(top);
        parent = w.parent;
    }

    let [left, top] = insets(window.style, window.extended_style, window.menu != 0);
    Some(Geometry {
        client: Rect::new(
            0,
            0,
            (width - 2 * left).max(0),
            (height - top - left).max(0),
        ),
        origin: [x.wrapping_add(left), y.wrapping_add(top)],
        outer: Rect::new(x, y, x.wrapping_add(width), y.wrapping_add(height)),
    })
}

pub(crate) fn rectangle(emu: &mut Emu, call: WindowsAbi, client: bool) -> ApiResult {
    let [hwnd, output] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} rect={output:#x}");
    let Some(bounds) = geometry(emu, hwnd) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    let rect = if client { bounds.client } else { bounds.outer };
    let ok = rect.write(emu, output);
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub(crate) fn convert_point(emu: &mut Emu, call: WindowsAbi, to_screen: bool) -> ApiResult {
    const POINT_BYTES: usize = size_of::<[i32; 2]>();
    let [hwnd, point] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} point={point:#x}");
    let Some(bounds) = geometry(emu, hwnd) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    let Some(bytes) = read_array::<POINT_BYTES>(emu, point)
        .filter(|_| point != 0 && emu.maps.validate_write_range(point, POINT_BYTES as u64))
    else {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    };
    let (words, _) = bytes.as_chunks::<4>();
    let translate = if to_screen {
        i32::wrapping_add
    } else {
        i32::wrapping_sub
    };
    let [dx, dy] = bounds.origin;
    let result = [
        translate(i32::from_le_bytes(words[0]), dx),
        translate(i32::from_le_bytes(words[1]), dy),
    ]
    .map(i32::to_le_bytes);
    let ok = emu.maps.write_bytes(point, result.as_flattened());
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub(super) fn visible(emu: &Emu, mut hwnd: u64) -> bool {
    if hwnd == DESKTOP_WINDOW {
        return true;
    }
    while let Some(w) = emu.guest_windows.get(hwnd) {
        if w.style & WS_VISIBLE == 0 {
            return false;
        }
        hwnd = w.parent;
        if hwnd == 0 {
            return true;
        }
    }
    false
}

pub(crate) fn is_iconic(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let minimized = if hwnd == DESKTOP_WINDOW {
        false
    } else if let Some(window) = emu.guest_windows.get(hwnd) {
        window.style & WS_MINIMIZE != 0
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        false
    };
    Ok(ApiExit::Return(minimized.into()))
}

pub(crate) fn show(emu: &mut Emu, call: WindowsAbi, close: bool) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let command = if close {
        SW_MINIMIZE
    } else {
        call.arg_u32(emu, 1)?
    };
    log_api!(emu, "hwnd={hwnd:#x} command={command}");
    if command > SW_FORCEMINIMIZE {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        Ok(ApiExit::Return(0))
    } else if let Some(w) = emu.guest_windows.get_mut(hwnd) {
        let previous = w.style & WS_VISIBLE != 0;
        if command == SW_HIDE {
            w.style &= !WS_VISIBLE;
        } else {
            w.style |= WS_VISIBLE;
            if matches!(
                command,
                SW_MINIMIZE | SW_SHOWMINIMIZED | SW_SHOWMINNOACTIVE | SW_FORCEMINIMIZE
            ) {
                w.style |= WS_MINIMIZE;
            } else if !matches!(command, SW_SHOW | SW_SHOWNA) {
                w.style &= !WS_MINIMIZE;
            }
        }
        let activate = !matches!(command, SW_SHOWNOACTIVATE | SW_SHOWMINNOACTIVE | SW_SHOWNA);
        update_activation(emu, hwnd, activate);
        Ok(ApiExit::Return(u64::from(close || previous)))
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        Ok(ApiExit::Return(0))
    }
}

pub(super) fn update_activation(emu: &mut Emu, hwnd: u64, activate: bool) {
    let Some(window) = emu.guest_windows.get(hwnd) else {
        return;
    };
    let thread = window.thread;
    if window.style & (WS_VISIBLE | WS_MINIMIZE) != WS_VISIBLE {
        if emu.guest_windows.active(thread) == hwnd {
            emu.guest_windows.activate(thread, 0);
        }
    } else if activate && window.parent == 0 && window.extended_style & WS_EX_NOACTIVATE == 0 {
        emu.guest_windows.activate(thread, hwnd);
    }
}

pub(super) fn active_window(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let thread = emu.current_thread().id;
    let previous = emu.guest_windows.active(thread);
    if set {
        let hwnd = call.arg(emu, 0)?;
        log_api!(emu, "hwnd={hwnd:#x} previous={previous:#x}");
        if emu.guest_windows.activate(thread, hwnd).is_none() {
            emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return Ok(ApiExit::Return(0));
        }
    } else {
        log_api!(emu, "hwnd={previous:#x}");
    }
    Ok(ApiExit::Return(previous))
}

pub fn GetDesktopWindow(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(DESKTOP_WINDOW))
}

pub fn GetTopWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let parent = call.arg(emu, 0)?;
    let result = emu.guest_windows.find(
        if parent == DESKTOP_WINDOW { 0 } else { parent },
        0,
        None,
        None,
    );
    log_api!(emu, "hwnd={parent:#x} top={result:#x}");
    Ok(ApiExit::Return(result))
}

pub fn IsWindowVisible(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let value = visible(emu, hwnd);
    log_api!(emu, "hwnd={hwnd:#x} visible={value}");
    Ok(ApiExit::Return(value.into()))
}

pub fn GetFocus(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let window = emu
        .guest_windows
        .user
        .focus
        .get(&emu.current_thread().id)
        .copied()
        .unwrap_or(0);
    let result = if emu.guest_windows.contains(window) {
        window
    } else {
        0
    };
    log_api!(emu, "hwnd={result:#x}");
    Ok(ApiExit::Return(result))
}

pub fn GetForegroundWindow(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let window = emu.guest_windows.user.foreground;
    let result = if emu.guest_windows.contains(window) {
        window
    } else {
        0
    };
    log_api!(emu, "hwnd={result:#x}");
    Ok(ApiExit::Return(result))
}

pub(super) fn set_focus(emu: &mut Emu, hwnd: u64) -> u64 {
    let thread = emu.current_thread().id;
    if hwnd != 0
        && emu
            .guest_windows
            .get(hwnd)
            .is_none_or(|w| w.thread != thread || !w.enabled)
    {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        0
    } else {
        if let Some(parent) = emu.guest_windows.top_level(hwnd) {
            emu.guest_windows.activate(thread, parent);
        }
        let old = emu
            .guest_windows
            .user
            .focus
            .insert(thread, hwnd)
            .unwrap_or(0);
        if emu.guest_windows.contains(old) {
            old
        } else {
            0
        }
    }
}

pub fn SetFocus(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let old = set_focus(emu, hwnd);
    log_api!(emu, "hwnd={hwnd:#x} previous={old:#x}");
    Ok(ApiExit::Return(old))
}

pub fn SetForegroundWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let ok = emu
        .guest_windows
        .get(hwnd)
        .map(|w| w.thread)
        .is_some_and(|thread| emu.guest_windows.activate(thread, hwnd).is_some());
    if ok {
        emu.guest_windows.user.foreground = hwnd;
    }
    log_api!(emu, "hwnd={hwnd:#x} success={ok}");
    Ok(ApiExit::Return(ok.into()))
}

pub(crate) fn bring_to_top(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let windows = &mut emu.guest_windows;
    let Some(root) = windows.top_level(hwnd) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    if !windows.position_after(hwnd, HWND_TOP) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    if let Some(thread) = windows.get(root).map(|w| w.thread) {
        windows.activate(thread, root);
    }
    Ok(ApiExit::Return(1))
}

pub fn SetWindowPos(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, insert_after, x, y, width, height, flags] = call.args(emu)?;
    let flags = flags as u32;
    log_api!(
        emu,
        "hwnd={hwnd:#x} insert_after={insert_after:#x} x={x} y={y} width={width} height={height} flags={flags:#x}"
    );
    if !emu.guest_windows.contains(hwnd) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    if flags & SWP_NOZORDER == 0 && !emu.guest_windows.position_after(hwnd, insert_after) {
        if matches!(insert_after as i32, -1 | -2) {
            return Ok(ApiExit::Unsupported);
        }
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    if let Some(w) = emu.guest_windows.get_mut(hwnd) {
        if flags & SWP_NOMOVE == 0 {
            w.bounds[0] = x as i32;
            w.bounds[1] = y as i32;
        }
        if flags & SWP_NOSIZE == 0 {
            w.bounds[2] = width as i32;
            w.bounds[3] = height as i32;
        }
        if flags & SWP_SHOWWINDOW != 0 {
            w.style |= WS_VISIBLE;
        }
        if flags & SWP_HIDEWINDOW != 0 {
            w.style &= !WS_VISIBLE;
        }
        update_activation(emu, hwnd, flags & SWP_NOACTIVATE == 0);
        return Ok(ApiExit::Return(1));
    }
    Ok(ApiExit::Return(0))
}
