use super::messages::{control_message, invoke_window_proc};
use super::paint;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::winapi::policy;
use crate::winapi::window_table::UserTimer;
use crate::windows::constants::controls::{USER_TIMER_MAXIMUM, USER_TIMER_MINIMUM, WM_TIMER};
use crate::windows::constants::errors::{
    ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS, ERROR_NOT_ENOUGH_MEMORY,
};

fn timer_thread(emu: &Emu, hwnd: u64) -> Option<u64> {
    if hwnd == 0 {
        Some(emu.current_thread().id)
    } else {
        emu.guest_windows.get(hwnd).map(|window| window.thread)
    }
}

pub fn SetTimer(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, requested, millis, callback] = call.args(emu)?;
    let period = (millis as u32).clamp(USER_TIMER_MINIMUM, USER_TIMER_MAXIMUM);
    let result = timer_thread(emu, hwnd)
        .ok_or(ERROR_INVALID_WINDOW_HANDLE)
        .and_then(|thread| {
            let timer = UserTimer {
                thread,
                deadline: (emu.tick as u64).saturating_add(u64::from(period)),
                period,
                callback,
            };
            emu.user_timers
                .set(hwnd, requested, timer)
                .ok_or(ERROR_NOT_ENOUGH_MEMORY)
        });
    let id = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    log_api!(
        emu,
        "hwnd={hwnd:#x} timer_id={requested:#x} interval={period} callback={callback:#x} => {id:#x}"
    );
    Ok(ApiExit::Return(id))
}

pub fn KillTimer(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, id] = call.args(emu)?;
    let killed = if hwnd == 0 || emu.guest_windows.contains(hwnd) {
        emu.user_timers.kill(hwnd, id)
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        false
    };
    log_api!(emu, "hwnd={hwnd:#x} timer_id={id:#x} => {killed}");
    Ok(ApiExit::Return(u64::from(killed)))
}

pub(crate) fn dispatch(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let message = call.arg(emu, 0)?;
    let word = pointer_size(emu);
    let fields = (|| {
        message.checked_add(4 * word)?;
        Some((
            read_pointer(emu, message)?,
            emu.maps.read_dword(message + word)?,
            read_pointer(emu, message + 2 * word)?,
            read_pointer(emu, message + 3 * word)?,
        ))
    })();
    let Some((hwnd, id, wparam, lparam)) = fields else {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    };
    log_api!(
        emu,
        "hwnd={hwnd:#x} message={id:#x} wparam={wparam:#x} lparam={lparam:#x}"
    );
    deliver(emu, api, hwnd, id, wparam, lparam)
}

pub(super) fn deliver(
    emu: &mut Emu,
    api: &str,
    hwnd: u64,
    id: u32,
    wparam: u64,
    lparam: u64,
) -> ApiResult {
    let mut result = 0;
    if id == WM_TIMER && lparam != 0 {
        // Windows checks the process's live callback addresses, even for an already queued message.
        if emu.user_timers.has_callback(lparam) {
            let args = [
                hwnd,
                u64::from(WM_TIMER),
                wparam,
                u64::from(emu.tick as u32),
            ];
            let Some(value) = policy::invoke_callback(emu, "user32", api, lparam, args) else {
                return Ok(ApiExit::Stopped);
            };
            result = value;
        }
    } else if hwnd != 0 {
        let Some(window) = emu.guest_windows.get(hwnd) else {
            emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return Ok(ApiExit::Return(0));
        };
        if let Some(procedure) = window.window_procedure {
            return invoke_window_proc(emu, api, procedure, [hwnd, id as u64, wparam, lparam]);
        }
        let dialog = window.dialog;
        let wide = window.wide;
        if let Some(exit) = control_message(emu, api, hwnd, id, wparam, lparam, wide) {
            return Ok(exit);
        }
        if let Some(procedure) = dialog.and_then(|dialog| dialog.procedure) {
            let Some(handled) = policy::invoke_callback(
                emu,
                "user32",
                api,
                procedure,
                [hwnd, id as u64, wparam, lparam],
            ) else {
                return Ok(ApiExit::Stopped);
            };
            if handled == 0 {
                paint::default_paint(emu, hwnd, id);
            }
        } else if let Some(value) = paint::default_paint(emu, hwnd, id) {
            result = value;
        } else if id != WM_TIMER {
            return Ok(ApiExit::Unsupported);
        }
    }
    Ok(ApiExit::Return(result))
}
