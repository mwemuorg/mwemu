use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::policy;

pub(crate) fn enumerate(emu: &mut Emu, call: WindowsAbi, api: &str, children: bool) -> ApiResult {
    let parent = if children { call.arg(emu, 0)? } else { 0 };
    let callback = call.arg(emu, usize::from(children))?;
    let application_data = call.arg(emu, usize::from(children) + 1)?;
    log_api!(
        emu,
        "parent={parent:#x} callback={callback:#x} application_data={application_data:#x}"
    );
    if callback == 0 {
        return Ok(ApiExit::Return(0));
    }
    for hwnd in emu.guest_windows.enumerate(parent) {
        if !emu.guest_windows.contains(hwnd) {
            continue;
        }
        let Some(more) =
            policy::invoke_callback(emu, "user32", api, callback, [hwnd, application_data])
        else {
            return Ok(ApiExit::Stopped);
        };
        if more as u32 == 0 {
            return Ok(ApiExit::Return(0));
        }
    }
    Ok(ApiExit::Return(1))
}
