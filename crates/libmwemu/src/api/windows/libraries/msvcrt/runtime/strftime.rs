use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::{Runtime, record_errno};
use crate::winapi::common::memory::read_array;
use crate::windows::constants::crt::EINVAL;
use chrono::{NaiveDate, NaiveDateTime};
use std::fmt::Write;
use std::slice;

const TM_YEAR_BASE: i32 = 1900;

pub(crate) fn strftime(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let [destination, capacity, format, tm] = call.args(emu)?;
    log_api!(
        emu,
        "destination={destination:#x} capacity={capacity} format={format:#x} tm={tm:#x}"
    );
    if destination == 0 || capacity == 0 || format == 0 || tm == 0 {
        return Ok(invalid_time(emu, runtime));
    }
    let Some(fields) = read_array::<{ 6 * size_of::<i32>() }>(emu, tm) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let mut values = fields
        .as_chunks::<{ size_of::<i32>() }>()
        .0
        .iter()
        .map(|bytes| i32::from_le_bytes(*bytes));
    let time = guest_time(&mut values);
    let Some(time) = time else {
        return Ok(invalid_time(emu, runtime));
    };
    let mut cursor = format;
    let mut written = 0;
    let mut text = String::new();
    loop {
        let Some(byte) = next_byte(emu, &mut cursor) else {
            return Ok(ApiExit::bad_address(emu));
        };
        let bytes = if byte == b'%' {
            let Some(directive) = next_byte(emu, &mut cursor) else {
                return Ok(ApiExit::bad_address(emu));
            };
            text.clear();
            if !render(&mut text, time, directive) {
                return Ok(invalid_time(emu, runtime));
            }
            text.as_bytes()
        } else {
            slice::from_ref(&byte)
        };
        if bytes.len() as u64 > capacity - written {
            return Ok(ApiExit::Return(0));
        }
        let Some(address) = destination.checked_add(written) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if !emu.maps.write_bytes_slice(address, bytes) {
            return Ok(ApiExit::bad_address(emu));
        }
        if byte == 0 {
            return Ok(ApiExit::Return(written));
        }
        written += bytes.len() as u64;
        if written == capacity {
            return Ok(ApiExit::Return(0));
        }
    }
}

fn guest_time(fields: &mut impl Iterator<Item = i32>) -> Option<NaiveDateTime> {
    let second = fields.next()?.try_into().ok()?;
    let minute = fields.next()?.try_into().ok()?;
    let hour = fields.next()?.try_into().ok()?;
    let day = fields.next()?.try_into().ok()?;
    let month = fields.next()?.checked_add(1)?.try_into().ok()?;
    let year = fields.next()?.checked_add(TM_YEAR_BASE)?;
    NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)
}

fn next_byte(emu: &Emu, cursor: &mut u64) -> Option<u8> {
    let byte = emu.maps.read_byte(*cursor)?;
    *cursor = cursor.checked_add(1)?;
    Some(byte)
}

fn render(output: &mut String, time: NaiveDateTime, directive: u8) -> bool {
    let specifier = [b'%', directive];
    let format = match directive {
        b'c' => "%a %b %e %T %Y",
        b'x' => "%m/%d/%y",
        b'X' => "%T",
        byte if b"aAbBdeFgGhHIjmMnprRStTuUVwWyY%".contains(&byte) => {
            let Ok(format) = str::from_utf8(&specifier) else {
                return false;
            };
            format
        }
        _ => return false,
    };
    write!(output, "{}", time.format(format)).is_ok()
}

fn invalid_time(emu: &mut Emu, runtime: Runtime) -> ApiExit {
    if record_errno(emu, runtime, EINVAL) {
        ApiExit::Return(0)
    } else {
        ApiExit::after_exception(emu)
    }
}
