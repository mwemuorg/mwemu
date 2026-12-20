use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn fileno(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let fd = with_stream(emu, runtime, file, |s| s.fd);
    log_api!(emu, "0x{:x} = {:?}", file, fd);
    match fd {
        Some(fd) if fd >= 0 => Ok(ApiExit::Return(fd as u64)),
        _ => {
            set_errno(emu, runtime, EINVAL);
            Ok(ApiExit::Return(EOF))
        }
    }
}
