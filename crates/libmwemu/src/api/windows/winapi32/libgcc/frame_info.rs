use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn frame_info(emu: &mut Emu, call: WindowsAbi, register: bool) -> ApiResult {
    let begin = call.arg(emu, 0)?;
    if register {
        let object = call.arg(emu, 1)?;
        log_api!(emu, "begin={begin:#x} object={object:#x}");
    } else {
        log_api!(emu, "begin={begin:#x}");
    }
    if begin != 0 {
        match emu.maps.read_dword(begin) {
            Some(0) => {}
            Some(_) => {
                return Ok(ApiExit::Unsupported);
            }
            None => {
                return Ok(ApiExit::bad_address(emu));
            }
        }
    }
    Ok(if register {
        ApiExit::Void
    } else {
        ApiExit::Return(0)
    })
}
