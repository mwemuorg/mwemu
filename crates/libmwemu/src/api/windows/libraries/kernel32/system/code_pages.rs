use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::nls::{CP_IBM437, CP_WINDOWS_1252};

pub(crate) fn GetACP(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(CP_WINDOWS_1252 as u64))
}

pub(crate) fn GetOEMCP(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(CP_IBM437 as u64))
}
