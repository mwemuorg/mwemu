use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{Stream, set_errno, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn stream_flag(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    runtime: Runtime,
    flag: fn(&Stream) -> bool,
) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let set = with_stream(emu, runtime, file, |s| flag(s));
    log_api!(emu, "0x{:x} = {:?}", file, set);
    if set.is_none() {
        set_errno(emu, runtime, EINVAL);
    }
    Ok(ApiExit::Return(set.unwrap_or(false) as u64))
}
