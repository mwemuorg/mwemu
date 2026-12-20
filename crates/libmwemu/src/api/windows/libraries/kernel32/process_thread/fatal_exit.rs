use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn FatalExit(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code = call.arg_i32(emu, 0)?;
    log_api!(emu, "code={}", code);

    emu.stop();
    Ok(ApiExit::Void)
}
