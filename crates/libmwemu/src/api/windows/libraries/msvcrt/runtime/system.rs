use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;

pub(crate) fn system(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let cmd_ptr = call.arg(emu, 0)?;
    let cmd = emu.maps.read_string(cmd_ptr);
    log_api!(emu, "'{}'", cmd);
    Ok(ApiExit::Return(0))
}
