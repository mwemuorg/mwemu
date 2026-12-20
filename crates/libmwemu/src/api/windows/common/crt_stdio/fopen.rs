use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{open, read_text, set_errno};
use crate::windows::constants::crt::*;

pub(super) fn fopen(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    shared: bool,
    wide: bool,
) -> ApiResult {
    let path = call.arg(emu, 0)?;
    let mode = call.arg(emu, 1)?;
    // The file-root model does not enforce interprocess CRT share modes.
    if shared {
        let _sharing = call.arg_i32(emu, 2)?;
    }
    let path = read_text(emu, path, wide);
    let mode = read_text(emu, mode, wide);
    let result = path
        .as_deref()
        .zip(mode.as_deref())
        .ok_or(EINVAL)
        .and_then(|(path, mode)| open(emu, runtime, path, mode));
    log_api!(emu, "path={path:?} mode={mode:?} => {result:?}");
    match result {
        Ok(stream) => Ok(ApiExit::Return(stream)),
        Err(error) => {
            set_errno(emu, runtime, error);
            Ok(ApiExit::Return(0))
        }
    }
}
