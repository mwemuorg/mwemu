use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, stream_handle, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn fgetc(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let Some(handle) = stream_handle(emu, runtime, file) else {
        set_errno(emu, runtime, EINVAL);
        return Ok(ApiExit::Return(EOF));
    };
    let mut byte = [0u8; 1];
    let read = emu
        .handle_management
        .get_mut_file_handle(handle)
        .and_then(|fh| fh.read(&mut byte).ok());
    log_api!(emu, "0x{:x} = {:?}", file, read.map(|_| byte[0]));
    match read {
        Some(1) => Ok(ApiExit::Return(byte[0] as u64)),
        Some(0) => {
            with_stream(emu, runtime, file, |stream| stream.eof = true);
            Ok(ApiExit::Return(EOF))
        }
        _ => {
            with_stream(emu, runtime, file, |stream| stream.error = true);
            set_errno(emu, runtime, EIO);
            Ok(ApiExit::Return(EOF))
        }
    }
}

// The emulated standard input is empty; these exports have no FILE* argument.
pub(super) fn read_stdin(emu: &mut emu::Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "=> EOF");
    Ok(ApiExit::Return(EOF))
}
