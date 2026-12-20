use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{fd_handle, set_errno};
use crate::windows::constants::crt::*;

pub(super) fn filelength(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    runtime: Runtime,
    long: bool,
) -> ApiResult {
    let fd = call.arg_i32(emu, 0)?;
    let len = fd_handle(emu, runtime, fd).and_then(|handle| {
        emu.handle_management
            .get_mut_file_handle(handle)
            .and_then(|fh| fh.length().ok())
    });
    log_api!(emu, "fd {} = {:?}", fd, len);
    match len {
        Some(len) if long && len > i32::MAX as u64 => {
            set_errno(emu, runtime, EINVAL);
            Ok(ApiExit::Return(EOF))
        }
        Some(len) if long => Ok(ApiExit::Return(len)),
        Some(len) => Ok(ApiExit::Return64(len)),
        None => {
            set_errno(emu, runtime, EBADF);
            if long {
                Ok(ApiExit::Return(EOF))
            } else {
                Ok(ApiExit::Return64(u64::MAX))
            }
        }
    }
}
