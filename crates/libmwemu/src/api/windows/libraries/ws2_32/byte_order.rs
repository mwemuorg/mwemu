use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn convert(emu: &mut Emu, call: WindowsAbi, short: bool) -> ApiResult {
    // Windows x86/x64 are little-endian regardless of the emulator host.
    let result = if short {
        call.arg_u16(emu, 0)?.swap_bytes() as u64
    } else {
        call.arg_u32(emu, 0)?.swap_bytes() as u64
    };
    log_api!(emu, "=> {result:#x}");
    Ok(ApiExit::Return(result))
}
