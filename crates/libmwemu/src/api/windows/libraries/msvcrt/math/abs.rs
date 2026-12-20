use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(super) fn abs(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let val = call.arg_i32(emu, 0)?;
    let result = val.unsigned_abs();
    log_api!(emu, "value={val} => {result}");
    Ok(ApiExit::Return(result as u64))
}
