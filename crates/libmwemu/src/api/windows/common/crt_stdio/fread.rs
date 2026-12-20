use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{io_length, read_into, set_errno};
use crate::windows::constants::crt::*;

pub(super) fn fread(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    let file = call.arg(emu, 3)?;
    let Some(total) = io_length(emu, size, count) else {
        set_errno(emu, runtime, EINVAL);
        return Ok(ApiExit::Return(0));
    };
    if total == 0 {
        return Ok(ApiExit::Return(0));
    }
    if !emu
        .maps
        .can_access_range(destination, total, Permission::WRITE)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    let read = read_into(emu, runtime, file, destination, total);
    log_api!(
        emu,
        "destination={destination:#x} size={size} count={count} file={file:#x} => {read:?}"
    );
    match read {
        Some(bytes) => Ok(ApiExit::Return(bytes as u64 / size)),
        None => {
            set_errno(emu, runtime, EBADF);
            Ok(ApiExit::Return(0))
        }
    }
}
