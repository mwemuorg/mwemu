use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{open, read_text, set_errno};
use crate::windows::constants::crt::*;

use crate::winapi::common::memory;

pub(super) fn fopen_s(emu: &mut Emu, call: WindowsAbi, runtime: Runtime, wide: bool) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let path = call.arg(emu, 1)?;
    let mode = call.arg(emu, 2)?;
    if output == 0 {
        set_errno(emu, runtime, EINVAL);
        return Ok(ApiExit::Return(EINVAL as u64));
    }
    if !memory::writable_pointer(emu, output) {
        return Ok(ApiExit::bad_address(emu));
    }
    let path = read_text(emu, path, wide);
    let mode = read_text(emu, mode, wide);
    let result = path
        .as_deref()
        .zip(mode.as_deref())
        .ok_or(EINVAL)
        .and_then(|(path, mode)| open(emu, runtime, path, mode));
    log_api!(
        emu,
        "output={output:#x} path={path:?} mode={mode:?} => {result:?}"
    );
    let (stream, error) = match result {
        Ok(stream) => (stream, 0),
        Err(error) => {
            set_errno(emu, runtime, error);
            (0, error)
        }
    };
    let bytes = stream.to_le_bytes();
    if !emu
        .maps
        .write_bytes(output, &bytes[..memory::pointer_size(emu) as usize])
    {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(error as u64))
}
