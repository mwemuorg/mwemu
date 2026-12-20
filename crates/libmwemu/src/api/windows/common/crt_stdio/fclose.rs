use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::maps::buffers::BufferKind;
use crate::winapi::common::buffers;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{close_descriptor, set_errno};
use crate::windows::constants::crt::*;

pub(super) fn fclose(emu: &mut emu::Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let file = call.arg(emu, 0)?;
    let closed = close_stream(emu, runtime, file);
    log_api!(emu, "{file:#x} ok={closed}");
    if closed {
        Ok(ApiExit::Return(0))
    } else {
        set_errno(emu, runtime, EBADF);
        Ok(ApiExit::Return(EOF))
    }
}

pub(super) fn close_stream(emu: &mut emu::Emu, runtime: Runtime, file: u64) -> bool {
    let fd = {
        let state = runtime.io(emu);
        state
            .streams
            .iter()
            .position(|stream| stream.file == file)
            .map(|index| state.streams.remove(index).fd)
    };
    let closed = fd.is_some_and(|fd| close_descriptor(emu, runtime, fd));
    let base = runtime.io(emu).standard_base;
    let width = runtime.stream_layout(emu).0;
    let standard = base.is_some_and(|base| (base..base + 3 * width).contains(&file));
    if fd.is_some() && !standard {
        buffers::free(emu, file, BufferKind::Crt);
    }
    closed
}
