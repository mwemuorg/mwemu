use std::array;

use super::rectangles::Rect;
use super::window_state::{SCREEN_HEIGHT, SCREEN_WIDTH, WORK_HEIGHT};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{read_array, write_pointer};
use crate::winapi::common::{strings, trace};
use crate::winapi::policy;
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::ERROR_NOACCESS;
use crate::windows::constants::system::*;

const MONITOR: u64 = 0x0001_0001;
const MONITOR_DEFAULTTONULL: u32 = 0;
const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const MONITORINFOF_PRIMARY: u32 = 1;
const MONITORINFO_BYTES: u32 = 40;
const CCHDEVICENAME: u32 = 32;
const SPI_GETWORKAREA: u32 = 0x30;
const CAPTION_HEIGHT: i32 = 23;
const MENU_HEIGHT: i32 = 19;

pub(crate) fn get_monitor(emu: &mut Emu, call: WindowsAbi, point: bool) -> ApiResult {
    let (intersects, flags) = if point {
        let coords = call.arg_u64(emu, 0)?;
        let x = coords as i32;
        let y = (coords >> 32) as i32;
        let flags = call.arg_u32(emu, if emu.cfg.arch.is_64bits() { 1 } else { 2 })?;
        log_api!(emu, "x={x} y={y} flags={flags:#x}");
        (
            (0..SCREEN_WIDTH).contains(&x) && (0..SCREEN_HEIGHT).contains(&y),
            flags,
        )
    } else {
        let window = call.arg(emu, 0)?;
        let flags = call.arg_u32(emu, 1)?;
        log_api!(emu, "hwnd={window:#x} flags={flags:#x}");
        let intersects = window == DESKTOP_WINDOW
            || emu.guest_windows.get(window).is_some_and(|w| {
                let [x, y, width, height] = w.bounds;
                x < SCREEN_WIDTH
                    && y < SCREEN_HEIGHT
                    && i64::from(x) + i64::from(width) > 0
                    && i64::from(y) + i64::from(height) > 0
            });
        (intersects, flags)
    };
    let value = match flags {
        MONITOR_DEFAULTTONULL if !intersects => 0,
        MONITOR_DEFAULTTONULL | MONITOR_DEFAULTTOPRIMARY | MONITOR_DEFAULTTONEAREST => MONITOR,
        _ => 0,
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn monitor_info(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [monitor, output] = call.args(emu)?;
    let full = MONITORINFO_BYTES + CCHDEVICENAME * if wide { 2 } else { 1 };
    let size = emu.maps.read_dword(output);
    let ok = if monitor != MONITOR || output == 0 {
        false
    } else if let Some(size) = size.filter(|&size| size == MONITORINFO_BYTES || size == full) {
        let mut data = Vec::with_capacity(size as usize);
        data.extend(size.to_le_bytes());
        for v in [
            0,
            0,
            SCREEN_WIDTH,
            SCREEN_HEIGHT,
            0,
            0,
            SCREEN_WIDTH,
            WORK_HEIGHT,
        ] {
            data.extend(v.to_le_bytes());
        }
        data.extend(MONITORINFOF_PRIMARY.to_le_bytes());
        if size == full {
            data.extend(strings::encode_text(r"\\.\DISPLAY1", wide));
            data.resize(size as usize, 0);
        }
        emu.maps.validate_write_range(output, size.into()) && emu.maps.write_bytes(output, &data)
    } else {
        false
    };
    log_api!(
        emu,
        "monitor={monitor:#x} monitor_info={output:#x} success={ok}"
    );
    Ok(ApiExit::Return(ok.into()))
}

pub(super) fn insets(style: u32, extra: u32, menu: bool) -> [i32; 2] {
    let frame = if style & WS_THICKFRAME != 0 {
        8
    } else if style & WS_DLGFRAME != 0 {
        3
    } else {
        i32::from(style & WS_BORDER != 0)
    };
    let border = frame
        + i32::from(extra & WS_EX_CLIENTEDGE != 0) * 2
        + i32::from(extra & WS_EX_WINDOWEDGE != 0);
    let top = border
        + if style & (WS_BORDER | WS_DLGFRAME) == WS_BORDER | WS_DLGFRAME {
            CAPTION_HEIGHT
        } else {
            0
        }
        + if menu { MENU_HEIGHT } else { 0 };
    [border, top]
}

pub(crate) fn adjust(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let [rect, style, menu] = call.args(emu)?;
    let extra = if extended { call.arg_u32(emu, 3)? } else { 0 };
    let style = style as u32;
    let [border, top] = insets(style, extra, menu != 0);
    let ok = read_array::<16>(emu, rect)
        .filter(|_| rect != 0)
        .is_some_and(|raw| {
            let (words, _) = raw.as_chunks::<4>();
            let [left, y, right, bottom] = array::from_fn(|i| i32::from_le_bytes(words[i]));
            let result = [
                left.wrapping_sub(border),
                y.wrapping_sub(top),
                right.wrapping_add(border),
                bottom.wrapping_add(border),
            ]
            .map(i32::to_le_bytes);
            emu.maps.validate_write_range(rect, 16)
                && emu.maps.write_bytes(rect, result.as_flattened())
        });
    log_api!(
        emu,
        "rect={rect:#x} style={style:#x} menu={menu} extended_style={extra:#x}"
    );
    Ok(ApiExit::Return(ok.into()))
}

pub(crate) fn parameters(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [action, parameter, output, flags] = call.args(emu)?;
    log_api!(
        emu,
        "action={action:#x} parameter={parameter:#x} output={output:#x} flags={flags:#x}"
    );
    if action as u32 != SPI_GETWORKAREA {
        trace::warning(
            emu,
            format_args!(
                "unsupported action={action:#x} parameter={parameter:#x} output={output:#x} flags={flags:#x}"
            ),
        );
        return Ok(ApiExit::Return(0));
    }
    let values = [0, 0, SCREEN_WIDTH, WORK_HEIGHT].map(i32::to_le_bytes);
    let ok = output != 0
        && emu.maps.validate_write_range(output, 16)
        && emu.maps.write_bytes(output, values.as_flattened());
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(ok.into()))
}

fn enumerate_primary_monitor(emu: &mut Emu, clip: u64, callback: u64, data: u64) -> Option<bool> {
    if callback == 0 {
        return Some(false);
    }
    let mut bounds = Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT);
    if clip != 0 {
        let Some(clip) = Rect::read(emu, clip) else {
            return Some(false);
        };
        bounds = bounds.intersection(clip);
        if bounds.empty() {
            return Some(true);
        }
    }

    // Keep the RECT in this invocation's guest stack frame while the callback runs.
    let sp = emu.sp();
    let Some(rect) = sp.checked_sub(Rect::BYTE_LEN as u64) else {
        return Some(false);
    };
    if !bounds.write(emu, rect) {
        return Some(false);
    }
    emu.set_sp(rect);
    let args = [MONITOR, 0, rect, data];
    let result = policy::invoke_callback(emu, "user32", "EnumDisplayMonitors", callback, args)?;
    emu.set_sp(sp);
    Some(result as u32 != 0)
}

pub fn EnumDisplayMonitors(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dc, clip, callback, data] = call.args(emu)?;
    log_api!(
        emu,
        "dc={dc:#x} clip={clip:#x} callback={callback:#x} data={data:#x}"
    );
    if dc != 0 {
        return Ok(ApiExit::Unsupported);
    }
    Ok(match enumerate_primary_monitor(emu, clip, callback, data) {
        Some(completed) => ApiExit::Return(completed.into()),
        None => ApiExit::Stopped,
    })
}

pub fn GetCaretBlinkTime(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    const DEFAULT_CARET_BLINK_MS: u64 = 530;
    log_api!(emu);
    Ok(ApiExit::Return(DEFAULT_CARET_BLINK_MS))
}

pub fn GetDoubleClickTime(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    const DEFAULT_DOUBLE_CLICK_MS: u64 = 500;
    log_api!(emu);
    Ok(ApiExit::Return(DEFAULT_DOUBLE_CLICK_MS))
}

pub fn GetKeyboardType(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let kind = call.arg_i32(emu, 0)?;
    let value = match kind {
        0 => 4,
        2 => 12,
        _ => 0,
    };
    log_api!(emu, "information={kind} value={value}");
    Ok(ApiExit::Return(value))
}

const US_KEYBOARD_LAYOUT: u64 = 0x0409_0409;

pub(crate) fn keyboard_layout_list(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let count = call.arg_i32(emu, 0)?;
    let layouts = call.arg(emu, 1)?;
    log_api!(emu, "capacity={count} layouts={layouts:#x}");
    // The guest desktop has one input locale. Windows also accepts a null array for a count query.
    if layouts != 0 && count != 0 && (count < 0 || !write_pointer(emu, layouts, US_KEYBOARD_LAYOUT))
    {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

pub fn GetKeyboardLayout(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let thread = call.arg_u32(emu, 0)?;
    log_api!(emu, "thread={thread} layout={US_KEYBOARD_LAYOUT:#x}");
    Ok(ApiExit::Return(US_KEYBOARD_LAYOUT))
}

const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const SM_CXVSCROLL: i32 = 2;
const SM_CYHSCROLL: i32 = 3;
const SM_CYCAPTION: i32 = 4;
const SM_CXBORDER: i32 = 5;
const SM_CYBORDER: i32 = 6;
const SM_CXDLGFRAME: i32 = 7;
const SM_CYDLGFRAME: i32 = 8;
const SM_CYVTHUMB: i32 = 9;
const SM_CXHTHUMB: i32 = 10;
const SM_CXICON: i32 = 11;
const SM_CYICON: i32 = 12;
const SM_CXCURSOR: i32 = 13;
const SM_CYCURSOR: i32 = 14;
const SM_CYMENU: i32 = 15;
const SM_CXFULLSCREEN: i32 = 16;
const SM_CYFULLSCREEN: i32 = 17;
const SM_CYVSCROLL: i32 = 20;
const SM_CXHSCROLL: i32 = 21;
const SM_CXMIN: i32 = 28;
const SM_CYMIN: i32 = 29;
const SM_CXSIZE: i32 = 30;
const SM_CYSIZE: i32 = 31;
const SM_CXFRAME: i32 = 32;
const SM_CYFRAME: i32 = 33;
const SM_CXMINTRACK: i32 = 34;
const SM_CYMINTRACK: i32 = 35;
const SM_CXDOUBLECLK: i32 = 36;
const SM_CYDOUBLECLK: i32 = 37;
const SM_CXICONSPACING: i32 = 38;
const SM_CYICONSPACING: i32 = 39;
const SM_CMOUSEBUTTONS: i32 = 43;
const SM_CYMINSPACING: i32 = 48;
const SM_CXSMICON: i32 = 49;
const SM_CYSMICON: i32 = 50;
const SM_CYSMCAPTION: i32 = 51;
const SM_CXSMSIZE: i32 = 52;
const SM_CYSMSIZE: i32 = 53;
const SM_CXMENUSIZE: i32 = 54;
const SM_CXMAXIMIZED: i32 = 61;
const SM_CYMAXIMIZED: i32 = 62;
const SM_NETWORK: i32 = 63;
const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;
const SM_CMONITORS: i32 = 80;

pub fn GetSystemMetrics(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let index = call.arg_i32(emu, 0)?;
    let result: u64 = match index {
        SM_CXSCREEN => 1920,
        SM_CYSCREEN => 1080,
        SM_CXVSCROLL => 20,
        SM_CYHSCROLL => 20,
        SM_CYCAPTION => 23,
        SM_CXBORDER => 1,
        SM_CYBORDER => 1,
        SM_CXDLGFRAME => 4,
        SM_CYDLGFRAME => 4,
        SM_CYVTHUMB => 20,
        SM_CXHTHUMB => 20,
        SM_CXICON => 32,
        SM_CYICON => 32,
        SM_CXCURSOR => 32,
        SM_CYCURSOR => 32,
        SM_CYMENU => 20,
        SM_CXFULLSCREEN => 1920,
        SM_CYFULLSCREEN => 1017,
        SM_CYVSCROLL => 17,
        SM_CXHSCROLL => 17,
        SM_CXMIN => 20,
        SM_CYMIN => 20,
        SM_CXSIZE => 22,
        SM_CYSIZE => 22,
        SM_CXFRAME => 8,
        SM_CYFRAME => 8,
        SM_CXMINTRACK => 112,
        SM_CYMINTRACK => 27,
        SM_CXDOUBLECLK => 4,
        SM_CYDOUBLECLK => 4,
        SM_CXICONSPACING => 75,
        SM_CYICONSPACING => 75,
        SM_CMOUSEBUTTONS => 1,
        SM_CYMINSPACING => 16,
        SM_CXSMICON => 16,
        SM_CYSMICON => 16,
        SM_CYSMCAPTION => 16,
        SM_CXSMSIZE => 16,
        SM_CYSMSIZE => 18,
        SM_CXMENUSIZE => 18,
        SM_CXMAXIMIZED => 1920,
        SM_CYMAXIMIZED => 1080,
        SM_NETWORK => 0,
        SM_XVIRTUALSCREEN => 0,
        SM_YVIRTUALSCREEN => 0,
        SM_CXVIRTUALSCREEN => 1920,
        SM_CYVIRTUALSCREEN => 1080,
        SM_CMONITORS => 1,
        _ => 0,
    };
    log_api!(emu, "index={index} value={result}");
    Ok(ApiExit::Return(result))
}

pub(super) const WINDOW_BACKGROUND: u32 = 0xff_ffff;

pub fn GetSysColor(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let index = call.arg_u32(emu, 0)?;
    let color = match index {
        COLOR_SCROLLBAR | COLOR_MENU | COLOR_BTNFACE | COLOR_MENUBAR => 0xd4d0c8,
        COLOR_BACKGROUND => 0x004e98,
        COLOR_ACTIVECAPTION => 0x0a246a,
        COLOR_INACTIVECAPTION => 0xdbcdbf,
        COLOR_WINDOW | COLOR_HIGHLIGHTTEXT | COLOR_BTNHIGHLIGHT => WINDOW_BACKGROUND,
        COLOR_WINDOWFRAME => 0x646464,
        COLOR_MENUTEXT
        | COLOR_WINDOWTEXT
        | COLOR_CAPTIONTEXT
        | COLOR_BTNTEXT
        | COLOR_INACTIVECAPTIONTEXT
        | COLOR_INFOTEXT => 0,
        COLOR_ACTIVEBORDER => 0xb4b4b4,
        COLOR_INACTIVEBORDER => 0xfcf7f4,
        COLOR_APPWORKSPACE => 0xababab,
        COLOR_HIGHLIGHT | COLOR_MENUHILIGHT => 0xd77800,
        COLOR_BTNSHADOW => 0xa0a0a0,
        COLOR_GRAYTEXT => 0x6d6d6d,
        COLOR_3DDKSHADOW => 0x696969,
        COLOR_3DLIGHT => 0xe3e3e3,
        COLOR_INFOBK => 0xe1ffff,
        COLOR_HOTLIGHT => 0xcc6600,
        COLOR_GRADIENTACTIVECAPTION => 0xead1b9,
        COLOR_GRADIENTINACTIVECAPTION => 0xf2e4d7,
        _ => 0,
    };
    log_api!(emu, "index={index} color={color:#x}");
    Ok(ApiExit::Return(color as u64))
}
