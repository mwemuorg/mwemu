use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{
    crt::{Runtime, record_errno},
    memory::{pointer_size, read_pointer, write_pointer},
};
use crate::windows::constants::crt::{EINVAL, ENOMEM};

fn tokenize(emu: &mut Emu, call: WindowsAbi, secure: bool, runtime: Runtime) -> ApiResult {
    let text = call.arg(emu, 0)?;
    let delimiters = call.arg(emu, 1)?;
    let context = if secure {
        call.arg(emu, 2)?
    } else {
        let name = format!("{}_strtok_{}", runtime.library(), emu.current_thread().id);
        if let Some(map) = emu.maps.get_map_by_name(&name) {
            map.get_base()
        } else {
            let width = pointer_size(emu);
            let Some(cell) = emu.maps.alloc(width).filter(|&address| {
                emu.maps
                    .create_map(&name, address, width, Permission::READ_WRITE)
                    .is_ok()
            }) else {
                if record_errno(emu, runtime, ENOMEM) {
                    return Ok(ApiExit::Return(0));
                }
                return Ok(ApiExit::after_exception(emu));
            };
            cell
        }
    };
    log_api!(emu);
    if delimiters == 0 || context == 0 {
        if record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::Return(0));
        }
        return Ok(ApiExit::after_exception(emu));
    }
    let cursor = if text != 0 {
        Some(text)
    } else {
        read_pointer(emu, context)
    };
    let Some(cursor) = cursor else {
        return Ok(ApiExit::bad_address(emu));
    };
    if cursor == 0 {
        if secure && !record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::after_exception(emu));
        }
        return Ok(ApiExit::Return(0));
    }
    let mut run = || -> Option<u64> {
        let mut set = [false; 256];
        let mut source = delimiters;
        loop {
            let byte = emu.maps.read_byte(source)?;
            if byte == 0 {
                break;
            }
            set[usize::from(byte)] = true;
            source = source.checked_add(1)?;
        }
        let mut pos = cursor;
        let mut start = None;
        loop {
            let byte = emu.maps.read_byte(pos)?;
            if byte == 0 {
                return write_pointer(emu, context, pos).then_some(start.unwrap_or(0));
            }
            if set[usize::from(byte)] {
                if let Some(start) = start {
                    let next = pos.checked_add(1)?;
                    if !emu.maps.validate_write_range(context, pointer_size(emu))
                        || !emu.maps.write_byte(pos, 0)
                        || !write_pointer(emu, context, next)
                    {
                        return None;
                    }
                    return Some(start);
                }
            } else if start.is_none() {
                start = Some(pos);
            }
            pos = pos.checked_add(1)?;
        }
    };
    if let Some(token) = run() {
        return Ok(ApiExit::Return(token));
    }
    Ok(ApiExit::bad_address(emu))
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        strtok => tokenize(false, Runtime::from(library)),
        strtok_s => tokenize(true, Runtime::from(library)),
    }
}
