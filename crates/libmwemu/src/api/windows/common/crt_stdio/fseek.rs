use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, stream_handle, with_stream};
use crate::windows::constants::crt::*;
use std::io::SeekFrom;

pub(super) fn fseek(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    runtime: Runtime,
    offset64: bool,
) -> ApiResult {
    let offset = if offset64 {
        call.arg_i64(emu, 1)?
    } else {
        call.arg_i32(emu, 1)? as i64
    };
    let file = call.arg(emu, 0)?;
    let origin = call.arg_u32(
        emu,
        if offset64 && !emu.cfg.arch.is_64bits() {
            3
        } else {
            2
        },
    )? as u64;
    let target = match origin {
        SEEK_SET if offset >= 0 => Some(SeekFrom::Start(offset as u64)),
        SEEK_CUR => Some(SeekFrom::Current(offset)),
        SEEK_END => Some(SeekFrom::End(offset)),
        _ => None,
    };
    let pos = match (stream_handle(emu, runtime, file), target) {
        (Some(handle), Some(target)) => emu
            .handle_management
            .get_mut_file_handle(handle)
            .and_then(|fh| fh.seek(target).ok()),
        _ => None,
    };
    log_api!(emu, "0x{:x} {} {} = {:?}", file, offset, origin, pos);
    if pos.is_some() {
        with_stream(emu, runtime, file, |s| s.eof = false);
        Ok(ApiExit::Return(0))
    } else {
        set_errno(emu, runtime, EINVAL);
        Ok(ApiExit::Return(EOF))
    }
}
