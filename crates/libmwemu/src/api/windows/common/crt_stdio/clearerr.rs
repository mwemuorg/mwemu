use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::with_stream;

pub(super) fn clearerr(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    log_api!(emu, "0x{:x}", file);
    with_stream(emu, runtime, file, |s| {
        s.eof = false;
        s.error = false;
    });
    Ok(ApiExit::Void)
}
