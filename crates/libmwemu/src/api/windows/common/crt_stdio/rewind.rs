use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{stream_handle, with_stream};
use std::io::SeekFrom;

pub(super) fn rewind(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    log_api!(emu, "0x{:x}", file);
    if let Some(handle) = stream_handle(emu, runtime, file)
        && let Some(fh) = emu.handle_management.get_mut_file_handle(handle)
    {
        let _ = fh.seek(SeekFrom::Start(0));
    }
    with_stream(emu, runtime, file, |s| {
        s.eof = false;
        s.error = false;
    });
    Ok(ApiExit::Void)
}
