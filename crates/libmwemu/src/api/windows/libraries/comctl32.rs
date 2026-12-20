use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::windows::constants::controls::*;

const INITCOMMONCONTROLSEX_SIZE: u32 = 2 * size_of::<u32>() as u32;
const SUPPORTED_CLASSES: u32 = ICC_WIN95_CLASSES
    | ICC_DATE_CLASSES
    | ICC_USEREX_CLASSES
    | ICC_COOL_CLASSES
    | ICC_INTERNET_CLASSES
    | ICC_PAGESCROLLER_CLASS
    | ICC_NATIVEFNTCTL_CLASS
    | ICC_STANDARD_CLASSES
    | ICC_LINK_CLASS;

fn InitCommonControls(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The bounded UI model makes its control classes available without registration.
    log_api!(emu);
    Ok(ApiExit::Void)
}

fn InitCommonControlsEx(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let size = emu.maps.read_dword(input);
    let flags = input
        .checked_add(size_of::<u32>() as u64)
        .and_then(|address| emu.maps.read_dword(address));
    let valid = size == Some(INITCOMMONCONTROLSEX_SIZE)
        && flags.is_some_and(|flags| flags & !SUPPORTED_CLASSES == 0);
    log_api!(emu, "input={input:#x} flags={flags:?} => {valid}");
    Ok(ApiExit::Return(valid as u64))
}

windows_exports! {
    ComCtl32, EXPORTS, {
        InitCommonControlsEx => InitCommonControlsEx(),
        InitCommonControls => InitCommonControls(),
    }
}
