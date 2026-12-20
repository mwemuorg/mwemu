use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_pointer;
use crate::winapi::common::process::current_process_id;
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::Encoding;
use crate::winapi::window_table::{UnregisterError, Window};
use crate::windows::constants::controls::{WS_CHILD, WS_DISABLED};
use crate::windows::constants::errors::*;

const WNDCLASS32_NAME: u64 = 36;
const WNDCLASSEX32_NAME: u64 = 40;
const WNDCLASS64_NAME: u64 = 64;
const WNDCLASSEX32_SIZE: u32 = 48;
const WNDCLASSEX64_SIZE: u32 = 80;

fn string(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    let units = Encoding::from_wide(wide).read(emu, address)?;
    Ok(String::from_utf16_lossy(&units))
}

fn class(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    if address == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if let Ok(atom) = u16::try_from(address) {
        return emu
            .guest_windows
            .class_name(atom)
            .map(str::to_owned)
            .ok_or(ERROR_CLASS_DOES_NOT_EXIST);
    }
    string(emu, address, wide)
}

pub(crate) fn register(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let record = call.arg(emu, 0)?;
    let is64 = emu.cfg.arch.is_64bits();
    let offset = if is64 {
        WNDCLASS64_NAME
    } else if extended {
        WNDCLASSEX32_NAME
    } else {
        WNDCLASS32_NAME
    };
    let result = (|| {
        if record == 0
            || (extended
                && emu.maps.read_dword(record)
                    != Some(if is64 {
                        WNDCLASSEX64_SIZE
                    } else {
                        WNDCLASSEX32_SIZE
                    }))
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let ptr = record
            .checked_add(offset)
            .and_then(|p| read_pointer(emu, p))
            .ok_or(ERROR_NOACCESS)?;
        let name = string(emu, ptr, wide)?;
        log_api!(emu, "class_name={name:?}");
        if name.is_empty() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        emu.guest_windows
            .register_class(&name, wide)
            .map(u64::from)
            .ok_or(ERROR_CLASS_ALREADY_EXISTS)
    })();
    let atom = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(atom))
}

pub(crate) fn unregister(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [name, instance] = call.args(emu)?;
    log_api!(emu, "class_identifier={name:#x} instance={instance:#x}");
    let name = class(emu, name, wide);
    let result = name.and_then(|n| {
        emu.guest_windows
            .unregister_class(&n)
            .map_err(|error| match error {
                UnregisterError::NotRegistered => ERROR_CLASS_DOES_NOT_EXIST,
                UnregisterError::HasWindows => ERROR_CLASS_HAS_WINDOWS,
            })
    });
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}

pub(crate) fn create(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [
        extended_style,
        class_ptr,
        title_ptr,
        style,
        x,
        y,
        width,
        height,
        parent,
        menu,
        instance,
        _parameter,
    ] = call.args(emu)?;
    if parent != 0 && style as u32 & WS_CHILD == 0 {
        // A top-level owner has separate lifetime and enumeration rules.
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        let class = class(emu, class_ptr, wide)?;
        let title = if title_ptr == 0 {
            String::new()
        } else {
            string(emu, title_ptr, wide)?
        };
        log_api!(
            emu,
            "class_name={class:?} window_name={title:?} parent={parent:#x} style={:#x}",
            style as u32
        );
        if (parent != 0 || style as u32 & WS_CHILD != 0) && !emu.guest_windows.contains(parent) {
            return Err(ERROR_INVALID_WINDOW_HANDLE);
        }
        let wide = emu.guest_windows.class_wide(&class).unwrap_or(wide);
        let process = current_process_id(emu) as u32;
        let thread = emu.current_thread().id;
        let control_id = if style as u32 & WS_CHILD != 0 {
            menu
        } else {
            0
        };
        emu.guest_windows
            .insert(Window {
                style: style as u32,
                extended_style: extended_style as u32,
                instance,
                user_data: 0,
                class,
                title,
                parent,
                control_id,
                thread,
                process,
                wide,
                enabled: style as u32 & WS_DISABLED == 0,
                bounds: [x as i32, y as i32, width as i32, height as i32],
                menu: if style as u32 & WS_CHILD == 0 {
                    menu
                } else {
                    0
                },
            })
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)
    })();
    let handle = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(handle))
}

pub(crate) fn find(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let (parent, after, class_ptr, title_ptr) = if extended {
        let [p, a, c, t] = call.args(emu)?;
        (p, a, c, t)
    } else {
        let [c, t] = call.args(emu)?;
        (0, 0, c, t)
    };
    let class = (class_ptr != 0)
        .then(|| class(emu, class_ptr, wide))
        .transpose();
    let title = (title_ptr != 0)
        .then(|| string(emu, title_ptr, wide))
        .transpose();
    log_api!(
        emu,
        "parent={parent:#x} after={after:#x} class_identifier={class_ptr:#x} window_name={}",
        input_string(emu, title_ptr, Encoding::from_wide(wide))
    );
    let hwnd = match (class, title) {
        (Ok(class), Ok(title)) => {
            emu.guest_windows
                .find(parent, after, class.as_deref(), title.as_deref())
        }
        _ => 0,
    };
    Ok(ApiExit::Return(hwnd))
}

pub fn DestroyWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let success = emu.guest_windows.destroy(hwnd);
    if success {
        emu.user_timers.remove_destroyed_windows(&emu.guest_windows);
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    }
    Ok(ApiExit::Return(success.into()))
}
