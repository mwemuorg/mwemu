use std::borrow::Cow;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::strings;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::nls::*;

pub(crate) fn WideCharToMultiByte(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code_page = call.arg_u32(emu, 0)?;
    let flags = call.arg_u32(emu, 1)?;
    let source = call.arg(emu, 2)?;
    let count = call.arg_i32(emu, 3)?;
    let target = call.arg(emu, 4)?;
    let capacity = call.arg_i32(emu, 5)?;
    let default_char = call.arg(emu, 6)?;
    let used_default = call.arg(emu, 7)?;
    log_api!(
        emu,
        "code_page={code_page} flags={flags:#x} source={source:#x} count={count} target={target:#x} capacity={capacity} default_char={default_char:#x} used_default={used_default:#x}"
    );

    let encoding = match code_page {
        CP_ACP | CP_THREAD_ACP | CP_WINDOWS_1252 => Some(Encoding::Ansi),
        CP_OEMCP | CP_IBM437 => Some(Encoding::Oem),
        _ if code_page as u64 == CP_UTF8 => None,
        _ => {
            return Ok(ApiExit::Unsupported);
        }
    };
    let result = (|| -> Result<u64, u64> {
        if source == 0
            || count == 0
            || count < -1
            || capacity < 0
            || capacity > 0 && (target == 0 || target == source)
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let utf8 = code_page as u64 == CP_UTF8;
        if utf8 && (default_char != 0 || used_default != 0) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if utf8 && flags & !WC_ERR_INVALID_CHARS != 0 {
            return Err(ERROR_INVALID_FLAGS);
        }

        let bytes = wide_input(emu, source, count)?;
        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair));
        let replacement = if default_char == 0 {
            b'?'
        } else {
            emu.maps.read_byte(default_char).ok_or(ERROR_NOACCESS)?
        };
        let (output, used) = encode(units, encoding, flags, replacement)?;
        let required = output.len() as u64;
        if capacity > 0 && (capacity as u64) < required {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if used_default != 0
            && !emu
                .maps
                .validate_write_range(used_default, size_of::<u32>() as u64)
        {
            return Err(ERROR_NOACCESS);
        }
        if capacity > 0
            && (!emu.maps.validate_write_range(target, required)
                || !emu.maps.write_bytes(target, &output))
        {
            return Err(ERROR_NOACCESS);
        }
        if used_default != 0 && !emu.maps.write_dword(used_default, used as u32) {
            return Err(ERROR_NOACCESS);
        }
        Ok(required)
    })();
    Ok(ApiExit::Return(result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    })))
}

fn wide_input(emu: &Emu, source: u64, count: i32) -> Result<Cow<'_, [u8]>, u64> {
    if count == -1 {
        let mut bytes = strings::string_bytes(emu, source, true, None).ok_or(ERROR_NOACCESS)?;
        bytes.extend_from_slice(&0u16.to_le_bytes());
        Ok(Cow::Owned(bytes))
    } else {
        let size = count as u64 * size_of::<u16>() as u64;
        if size > emu.maps.max_alloc_size {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        emu.maps
            .try_read_bytes(source, size as usize)
            .ok_or(ERROR_NOACCESS)
    }
}

fn encode(
    units: impl Iterator<Item = u16>,
    single_byte: Option<Encoding>,
    flags: u32,
    replacement: u8,
) -> Result<(Vec<u8>, bool), u64> {
    let mut used = false;
    let mut output = Vec::new();
    for decoded in char::decode_utf16(units) {
        if let Some(encoding) = single_byte {
            let byte = decoded
                .ok()
                .and_then(|ch| encoding.encode_byte(ch))
                .unwrap_or_else(|| {
                    used = true;
                    replacement
                });
            output.try_reserve(1).map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
            output.push(byte);
        } else {
            let ch = match decoded {
                Ok(ch) => ch,
                Err(_) if flags == WC_ERR_INVALID_CHARS => {
                    return Err(ERROR_NO_UNICODE_TRANSLATION);
                }
                Err(_) => char::REPLACEMENT_CHARACTER,
            };
            output
                .try_reserve(ch.len_utf8())
                .map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
            output.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
    Ok((output, used))
}
