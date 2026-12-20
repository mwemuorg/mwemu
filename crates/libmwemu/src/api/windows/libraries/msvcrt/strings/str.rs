use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;

pub(crate) fn str(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let s_ptr = call.arg(emu, 0)?;
    let s = emu.maps.read_string(s_ptr);
    log_api!(emu, "0x{:x} '{}'", s_ptr, s);

    Ok(ApiExit::Return(s_ptr))
}
