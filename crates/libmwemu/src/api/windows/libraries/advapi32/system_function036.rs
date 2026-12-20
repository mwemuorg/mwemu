use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn system_random(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let buffer = call.arg(emu, 0)?;
    let length = call.arg_u32(emu, 1)?;
    let ok = emu.fill_random(buffer, length.into());
    log_api!(emu, "buffer={buffer:#x} length={length} result={ok}");
    Ok(ApiExit::Return(ok.into()))
}
