use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::time::{FILETIME_TICKS_PER_SECOND, UNIX_EPOCH_AS_FILETIME};
use crate::windows::time::guest_file_time;

pub(crate) fn clock(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let ticks = i32::try_from(emu.tick).unwrap_or(-1);
    Ok(ApiExit::Return(u64::from(ticks as u32)))
}

pub(crate) fn seconds(emu: &mut Emu, call: WindowsAbi, narrow: bool) -> ApiResult {
    let out = call.arg(emu, 0)?;
    let seconds = (guest_file_time(emu) - UNIX_EPOCH_AS_FILETIME) / FILETIME_TICKS_PER_SECOND;
    if narrow {
        let value = i32::try_from(seconds).unwrap_or(-1);
        if out != 0 && !emu.maps.write_bytes(out, &value.to_le_bytes()) {
            return Ok(ApiExit::bad_address(emu));
        }
        Ok(ApiExit::Return(value as u32 as u64))
    } else {
        if out != 0 && !emu.maps.write_bytes(out, &seconds.to_le_bytes()) {
            return Ok(ApiExit::bad_address(emu));
        }
        Ok(ApiExit::Return64(seconds))
    }
}
