use super::bounded::{read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::strconv::parse_integer;
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::maps::{buffers::BufferKind, mem64::Permission};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::buffers;
use crate::winapi::common::crt::{Runtime, record_errno};
use crate::winapi::common::memory::read_guest_bytes;
use crate::windows::constants::crt::*;

fn length(emu: &Emu, address: u64, width: usize, capacity: u64) -> Result<Option<u64>, u64> {
    for i in 0..capacity {
        let at = i
            .checked_mul(width as u64)
            .and_then(|n| address.checked_add(n))
            .ok_or(address)?;
        if read(emu, at, width).map_err(|(at, _)| at)? == 0 {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

fn change_case(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    secure: bool,
    wide: bool,
    upper: bool,
) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let capacity = if secure { call.arg(emu, 1)? } else { u64::MAX };
    let width = if wide { 2 } else { 1 };
    log_api!(emu, "buffer={address:#x}");
    let result = (|| {
        if address == 0 || capacity == 0 {
            return Ok(EINVAL);
        }
        let Some(n) = length(emu, address, width, capacity).map_err(|a| (a, MemoryAccess::Read))?
        else {
            write(emu, address, 0, width)?;
            return Ok(EINVAL);
        };
        for i in 0..n {
            let at = address + i * width as u64;
            let value = read(emu, at, width)?;
            if let Ok(byte) = u8::try_from(value) {
                let next = if upper {
                    byte.to_ascii_uppercase()
                } else {
                    byte.to_ascii_lowercase()
                };
                if byte != next {
                    write(emu, at, u16::from(next), width)?;
                }
            }
        }
        Ok(0)
    })();
    match result {
        Ok(errno) => {
            if errno != 0 && !record_errno(emu, runtime, errno) {
                return Ok(ApiExit::after_exception(emu));
            }
            return Ok(ApiExit::Return(if secure { errno as u64 } else { address }));
        }
        Err((at, access)) => {
            emu.memory_exception(ExceptionType::BadAddressDereferencing, at, width, access)
        }
    }
    Ok(ApiExit::after_exception(emu))
}

fn duplicate(emu: &mut Emu, call: WindowsAbi, runtime: Runtime, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "source={address:#x}");
    if address == 0 {
        return Ok(ApiExit::Return(0));
    }
    let width = if wide { 2 } else { 1 };
    let n = match length(emu, address, width, u64::MAX) {
        Ok(Some(n)) => n,
        Ok(None) => {
            return Ok(ApiExit::Return(0));
        }
        Err(at) => {
            emu.memory_exception(
                ExceptionType::BadAddressDereferencing,
                at,
                width,
                MemoryAccess::Read,
            );
            return Ok(ApiExit::after_exception(emu));
        }
    };
    let size = (n + 1) * width as u64;
    let copy = buffers::allocate(emu, size, 16, 0, BufferKind::Crt);
    if let Some(out) = copy {
        if let Some(bytes) = read_guest_bytes(emu, address, size as usize)
            && emu.maps.write_bytes(out, &bytes)
        {
            return Ok(ApiExit::Return(out));
        }
        buffers::free(emu, out, BufferKind::Crt);
    }
    if record_errno(emu, runtime, ENOMEM) {
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::after_exception(emu))
}

fn decimal(emu: &mut Emu, call: WindowsAbi, runtime: Runtime, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let width = if wide { 2 } else { 1 };
    log_api!(emu, "source={address:#x}");
    if address == 0 {
        if record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::Return64(0));
        }
        return Ok(ApiExit::after_exception(emu));
    }
    let result = parse_integer(
        |i| {
            let at = i
                .checked_mul(width as u64)
                .and_then(|n| address.checked_add(n))
                .ok_or(address)?;
            read(emu, at, width)
                .map(|n| u8::try_from(n).unwrap_or(0))
                .map_err(|(a, _)| a)
        },
        10,
        false,
    );
    match result {
        Ok(number) => {
            if !number.overflow || record_errno(emu, runtime, ERANGE) {
                return Ok(ApiExit::Return64(number.bits));
            }
        }
        Err(at) => emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            at,
            width,
            MemoryAccess::Read,
        ),
    }
    Ok(ApiExit::after_exception(emu))
}

fn strerror(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let error = call.arg_i32(emu, 0)?;
    let message = match error {
        0 => "No error",
        ENOENT => "No such file or directory",
        EIO => "Input/output error",
        EBADF => "Bad file descriptor",
        ENOMEM => "Not enough space",
        EACCES => "Permission denied",
        EEXIST => "File exists",
        EINVAL => "Invalid argument",
        EMFILE => "Too many open files",
        ERANGE => "Result too large",
        _ => "Unknown error",
    };
    const MESSAGE_CAPACITY: u64 = 128;
    let name = format!("{}_strerror_{}", runtime.library(), emu.current_thread_id);
    let buffer = emu
        .maps
        .get_mem2(&name)
        .map(|map| map.get_base())
        .or_else(|| {
            let at = emu.maps.alloc(MESSAGE_CAPACITY)?;
            emu.maps
                .create_map(&name, at, MESSAGE_CAPACITY, Permission::READ_WRITE)
                .ok()?;
            Some(at)
        });
    log_api!(emu, "errno={error}");
    let address = buffer.filter(|&at| {
        emu.maps.write_bytes(at, message.as_bytes())
            && emu.maps.write_byte(at + message.len() as u64, 0)
    });
    Ok(ApiExit::Return(address.unwrap_or(0)))
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        _strlwr => change_case(Runtime::from(library), false, false, false),
        _strlwr_s => change_case(Runtime::from(library), true, false, false),
        _strupr => change_case(Runtime::from(library), false, false, true),
        _strupr_s => change_case(Runtime::from(library), true, false, true),
        _wcslwr => change_case(Runtime::from(library), false, true, false),
        _wcslwr_s => change_case(Runtime::from(library), true, true, false),
        _wcsupr => change_case(Runtime::from(library), false, true, true),
        _wcsupr_s => change_case(Runtime::from(library), true, true, true),
        strdup => duplicate(Runtime::from(library), false),
        _strdup => duplicate(Runtime::from(library), false),
        _mbsdup => duplicate(Runtime::from(library), false),
        _wcsdup => duplicate(Runtime::from(library), true),
        _atoi64 => decimal(Runtime::from(library), false),
        _wtoi64 => decimal(Runtime::from(library), true),
        strerror => strerror(Runtime::from(library)),
    }
}
