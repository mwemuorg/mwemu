use std::borrow::Cow;

use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::winapi::common::strings;
use crate::winapi::policy::api_try;
use crate::windows::constants::errors::*;

pub fn WideCharToMultiByte(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let code_page = api_try!(emu, call.arg_u32(emu, 0));
    let flags = api_try!(emu, call.arg_u32(emu, 1));
    let source = api_try!(emu, call.arg(emu, 2));
    let count = api_try!(emu, call.arg_i32(emu, 3));
    let target = api_try!(emu, call.arg(emu, 4));
    let capacity = api_try!(emu, call.arg_i32(emu, 5));
    let default_char = api_try!(emu, call.arg(emu, 6));
    let used_default = api_try!(emu, call.arg(emu, 7));
    log_red!(
        emu,
        "kernel32!WideCharToMultiByte code_page={code_page} flags={flags:#x} source={source:#x} count={count} target={target:#x} capacity={capacity} default_char={default_char:#x} used_default={used_default:#x}"
    );

    let result = convert(emu, source, count, target, capacity).unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    call.set_return(emu, result);
    call.cleanup_args(emu, 8);
}

fn convert(emu: &mut Emu, source: u64, count: i32, target: u64, capacity: i32) -> Result<u64, u64> {
    if source == 0 || count == 0 || count < -1 || capacity < 0 || (capacity > 0 && target == 0) {
        return Err(ERROR_INVALID_PARAMETER);
    }

    let input = if count == -1 {
        let mut bytes = strings::string_bytes(emu, source, true, None).ok_or(ERROR_NOACCESS)?;
        bytes.extend_from_slice(&0u16.to_le_bytes());
        Cow::Owned(bytes)
    } else {
        emu.maps
            .try_read_bytes(source, count as usize * size_of::<u16>())
            .ok_or(ERROR_NOACCESS)?
    };

    // The x86 model emits one byte per UTF-16 code unit.
    let units = input.chunks_exact(size_of::<u16>());
    let required = units.len() as u64;
    if capacity == 0 {
        return Ok(required);
    }
    if (capacity as u64) < required {
        return Err(ERROR_INSUFFICIENT_BUFFER);
    }
    if !emu.maps.validate_write_range(target, required) {
        return Err(ERROR_NOACCESS);
    }

    let mut output = Vec::new();
    output
        .try_reserve_exact(units.len())
        .map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    for unit in units {
        let value = u16::from_le_bytes([unit[0], unit[1]]);
        output.push(u8::try_from(value).unwrap_or(b'?'));
    }
    if !emu.maps.write_bytes(target, &output) {
        return Err(ERROR_NOACCESS);
    }
    Ok(required)
}
