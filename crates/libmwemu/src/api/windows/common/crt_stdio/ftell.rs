use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, stream_handle};
use crate::windows::constants::crt::*;

pub(super) fn ftell(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    runtime: Runtime,
    long: bool,
) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let pos = stream_handle(emu, runtime, file).and_then(|handle| {
        emu.handle_management
            .get_mut_file_handle(handle)
            .map(|fh| fh.get_position())
    });
    log_api!(emu, "0x{:x} = {:?}", file, pos);
    match pos {
        Some(pos) if long && pos > i32::MAX as u64 => {
            set_errno(emu, runtime, EINVAL);
            Ok(ApiExit::Return(EOF))
        }
        Some(pos) if long => Ok(ApiExit::Return(pos)),
        Some(pos) => Ok(ApiExit::Return64(pos)),
        None => {
            set_errno(emu, runtime, EINVAL);
            if long {
                Ok(ApiExit::Return(EOF))
            } else {
                Ok(ApiExit::Return64(u64::MAX))
            }
        }
    }
}
