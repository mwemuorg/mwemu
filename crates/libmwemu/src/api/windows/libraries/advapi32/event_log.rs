use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::winapi::common::security::read_sid;
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::process::INVALID_HANDLE_VALUE_64;

const EVENTLOG_FULL_INFO: u32 = 0;
const FULL_INFORMATION_BYTES: u32 = size_of::<u32>() as u32;
const WNODE_HISTORICAL_CONTEXT: u64 = 8;

pub(crate) fn open_log(emu: &mut Emu, call: WindowsAbi, wide: bool, source: bool) -> ApiResult {
    let [server, name] = call.args(emu)?;
    let enc = Encoding::from_wide(wide);
    log_api!(
        emu,
        "server={} source={}",
        input_string(emu, server, enc),
        input_string(emu, name, enc)
    );
    if server != 0 && !matches!(enc.read(emu,server), Ok(value) if value.is_empty()) {
        return Ok(ApiExit::Unsupported);
    }
    let result = enc.read(emu, name).and_then(|value| {
        if value.is_empty() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        // Unregistered event sources write to the guest Application log.
        let application =
            source || String::from_utf16_lossy(&value).eq_ignore_ascii_case("Application");
        Ok(emu.handle_management.open_event_log(source, application))
    });
    let handle = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(handle))
}

pub(crate) fn close_log(emu: &mut Emu, call: WindowsAbi, source: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "event_log={handle:#x}");
    let ok = emu.handle_management.close_event_log(handle, source);
    if !ok {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    }
    Ok(ApiExit::Return(ok.into()))
}

pub fn GetEventLogInformation(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [event_log, level, buffer, size, needed] = call.args(emu)?;
    log_api!(
        emu,
        "event_log={event_log:#x} info_level={level} buffer={buffer:#x} buffer_size={size} bytes_needed={needed:#x}"
    );
    let error = if level as u32 != EVENTLOG_FULL_INFO {
        Some(ERROR_INVALID_LEVEL)
    } else if needed == 0
        || !emu
            .maps
            .validate_write_range(needed, FULL_INFORMATION_BYTES.into())
        || !emu.maps.write_dword(needed, FULL_INFORMATION_BYTES)
    {
        Some(ERROR_NOACCESS)
    } else if !emu.handle_management.is_event_log(event_log) {
        Some(ERROR_INVALID_HANDLE)
    } else if (size as u32) < FULL_INFORMATION_BYTES {
        Some(ERROR_INSUFFICIENT_BUFFER)
    } else if buffer == 0
        || !emu
            .maps
            .validate_write_range(buffer, FULL_INFORMATION_BYTES.into())
        || !emu.maps.write_dword(buffer, 0)
    {
        Some(ERROR_NOACCESS)
    } else {
        None
    };
    if let Some(e) = error {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(error.is_none().into()))
}

pub(crate) fn GetTraceLoggerHandle(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let buffer = call.arg(emu, 0)?;
    log_api!(emu, "buffer={buffer:#x}");
    let handle = (buffer != 0)
        .then_some(buffer)
        .and_then(|address| address.checked_add(WNODE_HISTORICAL_CONTEXT))
        .and_then(|context| emu.maps.read_qword(context));
    let handle = handle.unwrap_or_else(|| {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        INVALID_HANDLE_VALUE_64
    });
    Ok(ApiExit::Return64(handle))
}

pub fn EventProviderEnabled(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let provider = call.arg_u64(emu, 0)?;
    let level_slot = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let level = call.arg_u8(emu, level_slot)?;
    let keyword = call.arg_u64(emu, level_slot + 1)?;
    log_api!(
        emu,
        "provider={provider:#x} level={level} keyword={keyword:#x}"
    );
    // The guest has no active ETW sessions.
    Ok(ApiExit::Return(0))
}

pub(crate) fn report(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    const MAX_DATA: usize = 0xf000;
    const MAX_STRING_UNITS: usize = 31_839;
    let [
        handle,
        kind,
        category,
        event,
        sid,
        count,
        size,
        strings,
        data,
    ] = call.args(emu)?;
    let count = count as u16;
    let size = size as u32 as usize;
    log_api!(
        emu,
        "source={handle:#x} type={} category={} event_id={:#x} sid={sid:#x} strings={strings:#x} count={count} data={data:#x} size={size}",
        kind as u16,
        category as u16,
        event as u32
    );
    let result = (|| {
        if !emu.handle_management.is_event_log(handle) {
            return Err(ERROR_INVALID_HANDLE);
        }
        if size > MAX_DATA {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if sid != 0 && read_sid(emu, sid).is_none() {
            return Err(ERROR_INVALID_SID);
        }
        if size != 0 && (data == 0 || !emu.maps.can_access_range(data, size, Permission::READ)) {
            return Err(ERROR_NOACCESS);
        }
        let encoding = Encoding::from_wide(wide);
        let mut units = 0;
        for i in 0..count {
            let at = strings
                .checked_add(i as u64 * pointer_size(emu))
                .ok_or(ERROR_NOACCESS)?;
            let address = read_pointer(emu, at)
                .filter(|&p| p != 0)
                .ok_or(ERROR_NOACCESS)?;
            let text = encoding.read(emu, address)?;
            units += text.len() + 1;
            if text.len() > MAX_STRING_UNITS || units > u16::MAX as usize {
                return Err(ERROR_INVALID_PARAMETER);
            }
        }
        if !emu.handle_management.report_event(handle) {
            return Err(ERROR_INVALID_HANDLE);
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

pub fn GetNumberOfEventLogRecords(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [event_log, count] = call.args(emu)?;
    log_api!(emu, "event_log={event_log:#x} count={count:#x}");
    let Some(records) = emu.handle_management.event_count(event_log) else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    let error = if count == 0
        || !emu.maps.validate_write_range(count, 4)
        || !emu.maps.write_dword(count, records)
    {
        Some(ERROR_NOACCESS)
    } else {
        None
    };
    if let Some(error) = error {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(error.is_none())))
}
