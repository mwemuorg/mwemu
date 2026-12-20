use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;

pub(crate) fn _amsg_exit(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let code = call.arg_u32(emu, 0)?;
    log_api!(emu, "code={}", code);
    emu.stop();
    Ok(ApiExit::Stopped)
}
