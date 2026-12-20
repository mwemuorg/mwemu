use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{descriptors, io_length, set_errno, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn fwrite(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let source = call.arg(emu, 0)?;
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
    if !emu.maps.can_access_range(source, total, Permission::READ) {
        return Ok(ApiExit::bad_address(emu));
    }
    let Some(fd) = with_stream(emu, runtime, file, |stream| stream.fd) else {
        set_errno(emu, runtime, EBADF);
        return Ok(ApiExit::Return(0));
    };
    let (written, error) = match descriptors::write_bytes(emu, runtime, fd, source, total) {
        Ok(count) => (count, (count < total).then_some(EIO)),
        Err(error) => (0, Some(error)),
    };
    if let Some(error) = error {
        with_stream(emu, runtime, file, |stream| stream.error = true);
        set_errno(emu, runtime, error);
    }
    log_api!(
        emu,
        "source={source:#x} size={size} count={count} file={file:#x} => {written}"
    );
    Ok(ApiExit::Return(written as u64 / size))
}
