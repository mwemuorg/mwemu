use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{set_errno, stream_handle, with_stream};
use crate::windows::constants::crt::*;

pub(super) fn fgets(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let capacity = call.arg_i32(emu, 1)?;
    let file = call.arg(emu, 2)?;
    let Some(handle) =
        stream_handle(emu, runtime, file).filter(|_| destination != 0 && capacity > 0)
    else {
        set_errno(emu, runtime, EINVAL);
        return Ok(ApiExit::Return(0));
    };
    if !emu
        .maps
        .can_access_range(destination, capacity as usize, Permission::WRITE)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    let mut written = 0;
    let mut failed = false;
    while written + 1 < capacity as usize {
        let mut byte = [0];
        let result = emu
            .handle_management
            .get_mut_file_handle(handle)
            .map(|file| file.read(&mut byte));
        match result {
            Some(Ok(1)) => {
                if !emu.maps.write_byte(destination + written as u64, byte[0]) {
                    failed = true;
                    break;
                }
                written += 1;
                if byte[0] == b'\n' {
                    break;
                }
            }
            Some(Ok(_)) => {
                with_stream(emu, runtime, file, |stream| stream.eof = true);
                break;
            }
            _ => {
                failed = true;
                break;
            }
        }
    }
    if failed {
        with_stream(emu, runtime, file, |stream| stream.error = true);
        set_errno(emu, runtime, EIO);
    }
    let returns_line = !failed && (written != 0 || capacity == 1);
    if returns_line {
        emu.maps.write_byte(destination + written as u64, 0);
    }
    log_api!(
        emu,
        "destination={destination:#x} capacity={capacity} file={file:#x} => {written}"
    );
    Ok(ApiExit::Return(if returns_line { destination } else { 0 }))
}
