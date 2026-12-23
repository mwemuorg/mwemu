use std::cmp::Ordering;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, Timelike};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::read_array;
use crate::winapi::common::strings::write_text;
use crate::winapi::common::wait;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::nls::{
    DATE_SHORTDATE, EN_US_LOCALE, LOCALE_SYSTEM_DEFAULT, LOCALE_USER_DEFAULT,
};
use crate::windows::constants::time::*;
use crate::windows::structures::{Structure, SystemTime};
use crate::windows::time::{guest_file_time, performance_count};

fn read_file_time(emu: &Emu, input: u64) -> Result<u64, u64> {
    if input == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    read_array(emu, input)
        .map(u64::from_le_bytes)
        .ok_or(ERROR_NOACCESS)
}

fn write_time(emu: &mut Emu, output: u64, bytes: &[u8]) -> Result<(), u64> {
    if output == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    emu.maps
        .write_bytes(output, bytes)
        .then_some(())
        .ok_or(ERROR_NOACCESS)
}

fn return_conversion(emu: &mut Emu, result: Result<(), u64>) -> ApiResult {
    log_api!(emu, "=> {result:?}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

pub(crate) fn FileTimeToSystemTime(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = (|| {
        let value = read_file_time(emu, input)?;
        let date = SystemTime::from_file_time(value).ok_or(ERROR_INVALID_PARAMETER)?;
        if output == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        date.save(output, &mut emu.maps).map_err(|_| ERROR_NOACCESS)
    })();
    return_conversion(emu, result)
}

pub(crate) fn SystemTimeToFileTime(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = (|| {
        if input == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let date = SystemTime::load(input, &emu.maps).map_err(|_| ERROR_NOACCESS)?;
        let value = date.file_time().ok_or(ERROR_INVALID_PARAMETER)?;
        write_time(emu, output, &value.to_le_bytes())
    })();
    return_conversion(emu, result)
}

pub(crate) fn FileTimeToDosDateTime(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let date_output = call.arg(emu, 1)?;
    let time_output = call.arg(emu, 2)?;
    let result = (|| {
        let value = read_file_time(emu, input)?;
        // FAT timestamps round upward to the next two-second boundary, including subsecond ticks.
        let rounded = value
            .checked_add(DOS_TIME_TICKS - 1)
            .ok_or(ERROR_INVALID_PARAMETER)?
            / DOS_TIME_TICKS
            * DOS_TIME_TICKS;
        let date = SystemTime::from_file_time(rounded)
            .and_then(|value| value.datetime())
            .ok_or(ERROR_INVALID_PARAMETER)?;
        if !(DOS_YEAR_START..=DOS_YEAR_END).contains(&date.year()) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if date_output == 0 || time_output == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !emu
            .maps
            .validate_write_range(date_output, size_of::<u16>() as u64)
            || !emu
                .maps
                .validate_write_range(time_output, size_of::<u16>() as u64)
        {
            return Err(ERROR_NOACCESS);
        }
        let fat_date = ((date.year() - DOS_YEAR_START) as u16) << DOS_DATE_YEAR_SHIFT
            | (date.month() as u16) << DOS_DATE_MONTH_SHIFT
            | date.day() as u16;
        let fat_time = (date.hour() as u16) << DOS_TIME_HOUR_SHIFT
            | (date.minute() as u16) << DOS_TIME_MINUTE_SHIFT
            | (date.second() / 2) as u16;
        write_time(emu, date_output, &fat_date.to_le_bytes())?;
        write_time(emu, time_output, &fat_time.to_le_bytes())
    })();
    return_conversion(emu, result)
}

pub(crate) fn DosDateTimeToFileTime(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let date = call.arg_u16(emu, 0)?;
    let time = call.arg_u16(emu, 1)?;
    let output = call.arg(emu, 2)?;
    let result = (|| {
        let year = DOS_YEAR_START + (date >> DOS_DATE_YEAR_SHIFT) as i32;
        let month = ((date >> DOS_DATE_MONTH_SHIFT) & DOS_DATE_MONTH_MASK) as u32;
        let day = (date & DOS_DATE_DAY_MASK) as u32;
        let hour = (time >> DOS_TIME_HOUR_SHIFT) as u32;
        let minute = ((time >> DOS_TIME_MINUTE_SHIFT) & DOS_TIME_MINUTE_MASK) as u32;
        let second = (time & DOS_TIME_SECOND_MASK) as u32 * 2;
        let date = NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|date| date.and_hms_opt(hour, minute, second))
            .ok_or(ERROR_INVALID_PARAMETER)?;
        let value = SystemTime::from_datetime(date)
            .file_time()
            .ok_or(ERROR_INVALID_PARAMETER)?;
        write_time(emu, output, &value.to_le_bytes())
    })();
    return_conversion(emu, result)
}

pub(crate) fn CompareFileTime(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    log_api!(emu, "left={left:#x} right={right:#x}");
    let (Ok(left), Ok(right)) = (read_file_time(emu, left), read_file_time(emu, right)) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let result = match left.cmp(&right) {
        Ordering::Less => -1i32,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    };
    Ok(ApiExit::Return(result as u32 as u64))
}

pub(crate) fn clock_output(emu: &mut Emu, call: WindowsAbi, structure: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let value = guest_file_time(emu);
    let written = if structure {
        SystemTime::from_file_time(value)
            .is_some_and(|time| time.save(address, &mut emu.maps).is_ok())
    } else {
        emu.maps.write_bytes(address, &value.to_le_bytes())
    };
    log_api!(emu, "output={address:#x}");
    if !written {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Void)
}

pub(crate) fn nt_performance(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [counter, frequency] = call.args(emu)?;
    let size = size_of::<u64>() as u64;
    let status = if counter == 0 {
        STATUS_INVALID_PARAMETER
    } else if !emu.maps.validate_write_range(counter, size)
        || (frequency != 0 && !emu.maps.validate_write_range(frequency, size))
    {
        STATUS_ACCESS_VIOLATION
    } else {
        let ticks = performance_count(emu);
        emu.maps.write_qword(counter, ticks);
        if frequency != 0 {
            emu.maps.write_qword(frequency, FILETIME_TICKS_PER_SECOND);
        }
        STATUS_SUCCESS
    };
    log_api!(emu, "counter={counter:#x} frequency={frequency:#x}");
    Ok(ApiExit::Return(status))
}

pub(crate) fn win_performance(emu: &mut Emu, call: WindowsAbi, frequency: bool) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let value = if frequency {
        FILETIME_TICKS_PER_SECOND
    } else {
        performance_count(emu)
    };
    log_api!(emu, "out={ptr:#x}");
    let ok = ptr != 0
        && emu.maps.validate_write_range(ptr, size_of::<u64>() as u64)
        && emu.maps.write_qword(ptr, value);
    if !ok {
        emu.set_last_error(ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(u64::from(ok)))
}

pub(crate) fn native_delay(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let alertable = call.arg_u8(emu, 0)? != 0;
    let pointer = call.arg(emu, 1)?;
    let status = if let Some(raw) = emu.maps.read_qword(pointer) {
        let interval = raw as i64;
        if alertable {
            let timeout = wait::timeout_ms(emu, interval);
            match wait::alertable_delay(emu, Some(timeout)) {
                Ok(Some(status)) => return Ok(ApiExit::Return(status)),
                Ok(None) => {}
                Err(wait::WaitError::Interrupted) => return Ok(ApiExit::Stopped),
                Err(_) => return Ok(ApiExit::Unsupported),
            }
            return Ok(ApiExit::Void);
        }
        let duration = if interval < 0 {
            interval.unsigned_abs()
        } else {
            raw.saturating_sub(guest_file_time(emu))
        };
        let delay = Duration::new(
            duration / FILETIME_TICKS_PER_SECOND,
            (duration % FILETIME_TICKS_PER_SECOND) as u32 * NANOSECONDS_PER_FILETIME_TICK,
        );
        if !delay.is_zero() {
            emu.sleep_guest_thread(delay);
        }
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    };
    log_api!(emu, "interval={pointer:#x} status={status:#x}");
    Ok(ApiExit::Return(status))
}

pub(crate) fn interrupt_time(emu: &mut Emu, call: WindowsAbi, returns_status: bool) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let time = performance_count(emu);
    let written =
        ptr != 0 && emu.maps.validate_write_range(ptr, 8) && emu.maps.write_qword(ptr, time);
    log_api!(emu, "=> {time}");
    if returns_status {
        if !written {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
        }
        return Ok(ApiExit::Return(u64::from(written)));
    } else if !written {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Void)
}

fn format_date_or_time(
    emu: &mut Emu,
    call: WindowsAbi,
    wide: bool,
    date: bool,
    ex: bool,
) -> ApiResult {
    let [locale, flags, ptr, pattern, out, capacity] = call.args(emu)?;

    let calendar = if date && ex { call.arg(emu, 6)? } else { 0 };
    let locale_known = if ex {
        locale == 0
            || Encoding::Wide
                .read(emu, locale)
                .is_ok_and(|units| String::from_utf16_lossy(&units).eq_ignore_ascii_case("en-US"))
    } else {
        [
            LOCALE_USER_DEFAULT,
            LOCALE_SYSTEM_DEFAULT,
            u64::from(EN_US_LOCALE),
        ]
        .contains(&u64::from(locale as u32))
    };
    if !locale_known
        || pattern != 0
        || calendar != 0
        || !(flags as u32 == 0 || date && flags as u32 == DATE_SHORTDATE)
    {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        let SystemTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
            ..
        } = if ptr == 0 {
            SystemTime::from_file_time(guest_file_time(emu)).ok_or(ERROR_INVALID_PARAMETER)?
        } else {
            SystemTime::load(ptr, &emu.maps).map_err(|_| ERROR_NOACCESS)?
        };
        if date {
            NaiveDate::from_ymd_opt(i32::from(year), u32::from(month), u32::from(day))
                .ok_or(ERROR_INVALID_PARAMETER)?;
            Ok(format!("{month}/{day}/{year:04}"))
        } else {
            if hour >= 24 || minute >= 60 || second >= 60 {
                return Err(ERROR_INVALID_PARAMETER);
            }
            let marker = if hour < 12 { "AM" } else { "PM" };
            let hour = if hour.is_multiple_of(12) {
                12
            } else {
                hour % 12
            };
            Ok(format!("{hour}:{minute:02}:{second:02} {marker}"))
        }
    })();
    let length = match result {
        Ok(text) => write_text(emu, out, capacity as i32, &text, wide),
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    log_api!(emu, "result={length}");
    Ok(ApiExit::Return(length))
}

windows_exports! {
    Kernel32, SYSTEM, {
        GetDateFormatA => format_date_or_time(false, true, false),
        GetDateFormatW => format_date_or_time(true, true, false),
        GetDateFormatEx => format_date_or_time(true, true, true),
        GetTimeFormatA => format_date_or_time(false, false, false),
        GetTimeFormatW => format_date_or_time(true, false, false),
        GetTimeFormatEx => format_date_or_time(true, false, true),
    }
}
