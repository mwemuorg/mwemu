use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn fflush(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let ok = file == 0 || with_stream(emu, runtime, file, |s| s.fd >= 0) == Some(true);
    if !ok {
        set_errno(emu, runtime, EBADF);
    }
    log_api!(emu, "0x{:x}", file);
    Ok(ApiExit::Return(if ok { 0 } else { EOF }))
}
