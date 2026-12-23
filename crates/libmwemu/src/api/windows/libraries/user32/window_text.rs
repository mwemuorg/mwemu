use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::{ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS};

pub(super) fn window_text(
    emu: &Emu,
    hwnd: u64,
    encoding: Encoding,
    class_name: bool,
) -> Result<Vec<u8>, u64> {
    let title = emu
        .guest_windows
        .get(hwnd)
        .map(|w| if class_name { &w.class } else { &w.title })
        .ok_or(ERROR_INVALID_WINDOW_HANDLE)?;
    Ok(encoding.encode(&title.encode_utf16().collect::<Vec<_>>()))
}

pub(crate) fn text_length(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let encoding = Encoding::from_wide(wide);
    let length =
        window_text(emu, hwnd, encoding, false).map(|bytes| bytes.len() / encoding.width());
    log_api!(emu, "hwnd={hwnd:#x}");
    let result = length.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(result as u64))
}

pub(crate) fn get_text(
    emu: &mut Emu,
    call: WindowsAbi,
    wide: bool,
    class_name: bool,
    dialog: bool,
) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let hwnd = if dialog {
        let id = call.arg_u32(emu, 1)?;
        emu.guest_windows.control(hwnd, id)
    } else {
        hwnd
    };
    let buffer = call.arg(emu, 1 + usize::from(dialog))?;
    let capacity = call.arg_i32(emu, 2 + usize::from(dialog))?;
    log_api!(emu, "hwnd={hwnd:#x} buffer={buffer:#x} capacity={capacity}");
    let encoding = Encoding::from_wide(wide);
    let result = copy_text(emu, hwnd, encoding, class_name, buffer, capacity);
    let length = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(length as u64))
}

pub(crate) fn set_text(emu: &mut Emu, call: WindowsAbi, wide: bool, dialog: bool) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let (hwnd, text) = if dialog {
        let id = call.arg_u32(emu, 1)?;
        (emu.guest_windows.control(hwnd, id), call.arg(emu, 2)?)
    } else {
        (hwnd, call.arg(emu, 1)?)
    };
    let encoding = Encoding::from_wide(wide);
    log_api!(
        emu,
        "hwnd={hwnd:#x} text={}",
        input_string(emu, text, encoding)
    );
    let title = if text == 0 {
        Ok(Vec::new())
    } else {
        encoding.read(emu, text)
    };
    let result = title.and_then(|units| {
        let window = emu
            .guest_windows
            .get_mut(hwnd)
            .ok_or(ERROR_INVALID_WINDOW_HANDLE)?;
        window.title = String::from_utf16_lossy(&units);
        emu.guest_windows.user.edit_selection.remove(&hwnd);
        Ok(())
    });
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}

pub(super) fn copy_text(
    emu: &mut Emu,
    hwnd: u64,
    encoding: Encoding,
    class_name: bool,
    buffer: u64,
    capacity: i32,
) -> Result<usize, u64> {
    window_text(emu, hwnd, encoding, class_name).and_then(|mut bytes| {
        if capacity <= 0 {
            return Ok(0);
        }
        bytes.truncate((capacity as usize - 1) * encoding.width());
        let copied = bytes.len() / encoding.width();
        bytes.resize(bytes.len() + encoding.width(), 0);
        if buffer == 0
            || !emu.maps.validate_write_range(buffer, bytes.len() as u64)
            || !emu.maps.write_bytes(buffer, &bytes)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(copied)
    })
}
