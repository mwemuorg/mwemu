use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_array;
use crate::windows::constants::errors::*;
use crate::windows::constants::system::*;
use crate::windows::constants::time::SYSTEMTIME_BYTES;
use crate::windows::structures::{Structure, SystemTime};
use chrono::TimeDelta;

const TIME_ZONE_NAME_UNITS: usize = 32;
const TIME_ZONE_INFORMATION_BYTES: usize =
    3 * size_of::<i32>() + 2 * (TIME_ZONE_NAME_UNITS * size_of::<u16>() + SYSTEMTIME_BYTES);

pub(crate) fn convert_file_time(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = (|| {
        if input == 0 || output == 0 || input == output {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let bytes = read_array::<{ size_of::<u64>() }>(emu, input).ok_or(ERROR_NOACCESS)?;
        // The modeled local zone is UTC with no daylight-saving adjustment.
        if !emu.maps.write_bytes(output, &bytes) {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(emu, "input={input:#x} output={output:#x} => {result:?}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

fn utc_information() -> Vec<u8> {
    let mut data = Vec::with_capacity(TIME_ZONE_INFORMATION_BYTES);
    data.extend_from_slice(&0i32.to_le_bytes());
    for _ in 0..2 {
        let mut name = [0; TIME_ZONE_NAME_UNITS * size_of::<u16>()];
        for (word, code_unit) in name
            .as_chunks_mut::<{ size_of::<u16>() }>()
            .0
            .iter_mut()
            .zip("UTC".encode_utf16())
        {
            word.copy_from_slice(&code_unit.to_le_bytes());
        }
        data.extend_from_slice(&name);
        data.extend_from_slice(&[0; SYSTEMTIME_BYTES]);
        data.extend_from_slice(&0i32.to_le_bytes());
    }
    data
}

pub(crate) fn GetTimeZoneInformation(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let data = utc_information();
    let result = if output == 0 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        TIME_ZONE_ID_INVALID
    } else if !emu.maps.write_bytes(output, &data) {
        emu.set_last_error(ERROR_NOACCESS);
        TIME_ZONE_ID_INVALID
    } else {
        TIME_ZONE_ID_UNKNOWN
    };
    log_api!(emu, "output={output:#x} => {result}");
    Ok(ApiExit::Return(result as u64))
}

pub(crate) fn year(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let year = call.arg_u16(emu, 0)?;
    let dynamic = call.arg(emu, 1)?;
    let output = call.arg(emu, 2)?;
    log_api!(
        emu,
        "year={year} dynamic_zone={dynamic:#x} output={output:#x}"
    );
    if dynamic != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let success = if output == 0 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        false
    } else if !emu
        .maps
        .validate_write_range(output, TIME_ZONE_INFORMATION_BYTES as u64)
        || !emu.maps.write_bytes(output, &utc_information())
    {
        emu.set_last_error(ERROR_NOACCESS);
        false
    } else {
        true
    };
    Ok(ApiExit::Return(u64::from(success)))
}

pub(crate) enum Conversion {
    ToLocal,
    ToUtc,
}

pub(crate) fn convert_system_time(
    emu: &mut Emu,
    call: WindowsAbi,
    direction: Conversion,
) -> ApiResult {
    let [zone, input, output] = call.args(emu)?;
    log_api!(emu, "zone={zone:#x} input={input:#x} output={output:#x}");
    let mut bias = 0;
    if zone != 0 {
        let Some(bytes) = read_array::<TIME_ZONE_INFORMATION_BYTES>(emu, zone) else {
            emu.set_last_error(ERROR_NOACCESS);
            return Ok(ApiExit::Return(0));
        };
        const STANDARD_MONTH: usize =
            size_of::<u32>() + TIME_ZONE_NAME_UNITS * size_of::<u16>() + size_of::<u16>();
        const DAYLIGHT_MONTH: usize = STANDARD_MONTH
            + SYSTEMTIME_BYTES
            + size_of::<u32>()
            + TIME_ZONE_NAME_UNITS * size_of::<u16>();
        if bytes[STANDARD_MONTH..STANDARD_MONTH + 2] != [0, 0]
            || bytes[DAYLIGHT_MONTH..DAYLIGHT_MONTH + 2] != [0, 0]
        {
            return Ok(ApiExit::Unsupported);
        }
        bias = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    let converted = (|| {
        if input == 0 || output == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let source = SystemTime::load(input, &emu.maps).map_err(|_| ERROR_NOACCESS)?;
        let offset = TimeDelta::minutes(bias as i64);
        let date = source
            .datetime()
            .and_then(|dt| match direction {
                Conversion::ToUtc => dt.checked_add_signed(offset),
                Conversion::ToLocal => dt.checked_sub_signed(offset),
            })
            .ok_or(ERROR_INVALID_PARAMETER)?;
        let result = SystemTime::from_datetime(date);
        if result.file_time().is_none() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        result
            .save(output, &mut emu.maps)
            .map_err(|_| ERROR_NOACCESS)?;
        Ok(())
    })();
    if let Err(error) = converted {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(converted.is_ok())))
}
