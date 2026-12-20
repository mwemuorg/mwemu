use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::windows::constants::controls::*;

fn IsAppThemed(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(1))
}

fn IsThemeActive(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(1))
}

fn GetThemeAppProperties(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // Preserve the existing fixed profile; theme mutation/rendering is not modeled.
    log_api!(emu);
    Ok(ApiExit::Return(STAP_ALLOW_NONCLIENT as u64))
}

windows_exports! {
    UxTheme, EXPORTS, {
        IsAppThemed => IsAppThemed(),
        IsThemeActive => IsThemeActive(),
        GetThemeAppProperties => GetThemeAppProperties(),
    }
}
