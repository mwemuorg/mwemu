use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;

pub(crate) fn GetAsyncKeyState(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let vkey = call.arg_u32(emu, 0)?;
    log_api!(emu, "vKey=0x{:x}", vkey);
    Ok(ApiExit::Return(0))
}
