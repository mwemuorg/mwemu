use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::nls::EN_US_LOCALE;

pub(crate) fn GetThreadUILanguage(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "=> 0x{:x}", EN_US_LOCALE);
    Ok(ApiExit::Return(u64::from(EN_US_LOCALE)))
}

pub(crate) fn SetThreadUILanguage(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let requested = call.arg_u16(emu, 0)?;
    log_api!(emu, "0x{:x}", requested);
    if requested != 0 && u32::from(requested) != EN_US_LOCALE {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(u64::from(EN_US_LOCALE)))
}
