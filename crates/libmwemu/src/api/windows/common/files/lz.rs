//! Legacy Windows file expansion using the same handles as _lopen and _lcreat.

use super::legacy::{OF_ACCESS_MASK, OF_SHARE_MASK, open_path};
use super::{absolute_guest_path, file};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

const LZERROR_BADINHANDLE: i32 = -1;
const LZERROR_BADOUTHANDLE: i32 = -2;
const LZERROR_READ: i32 = -3;
const LZERROR_WRITE: i32 = -4;
const LZERROR_GLOBALLOC: i32 = -5;
const LZERROR_BADVALUE: i32 = -7;
const LZERROR_UNKNOWNALG: i32 = -8;

const OF_CREATE: u32 = 0x1000;
const OFSTRUCT_ERROR: usize = 2;
const OFSTRUCT_PATH: usize = 8;
const OFSTRUCT_SIZE: usize = OFSTRUCT_PATH + 128;

fn open(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [path, info, mode] = call.args(emu)?;
    let mode = mode as u16 as u32;
    log_api!(emu, "path={path:#x} info={info:#x} mode={mode:#x}");
    if mode & !(OF_CREATE | OF_ACCESS_MASK | OF_SHARE_MASK) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    if info == 0 || !emu.maps.validate_write_range(info, OFSTRUCT_SIZE as u64) {
        return Ok(ApiExit::Return(LZERROR_BADVALUE as u32 as u64));
    }
    let mut record = [0; OFSTRUCT_SIZE];
    record[0] = OFSTRUCT_SIZE as u8;
    let result = absolute_guest_path(emu, path, wide).and_then(|name| {
        let oem = Encoding::Oem.encode(&name.encode_utf16().collect::<Vec<_>>());
        if oem.len() >= record.len() - OFSTRUCT_PATH {
            return Err(ERROR_FILENAME_EXCED_RANGE);
        }
        record[OFSTRUCT_PATH..OFSTRUCT_PATH + oem.len()].copy_from_slice(&oem);
        open_path(emu, name, mode, mode & OF_CREATE != 0)
    });
    let handle = result.unwrap_or_else(|error| {
        record[OFSTRUCT_ERROR..OFSTRUCT_ERROR + 2].copy_from_slice(&(error as u16).to_le_bytes());
        LZERROR_BADINHANDLE as u32 as u64
    });
    if !emu.maps.write_bytes(info, &record) {
        if result.is_ok() {
            emu.handle_management.close_handle(handle);
        }
        return Ok(ApiExit::Return(LZERROR_BADVALUE as u32 as u64));
    }
    Ok(ApiExit::Return(handle))
}

fn close(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg_u32(emu, 0)? as u64;
    log_api!(emu, "handle={handle:#x}");
    if emu.handle_management.file_handle(handle).is_some() {
        emu.handle_management.close_handle(handle);
    }
    Ok(ApiExit::Void)
}

const SZDD_MAGIC: &[u8] = b"SZDD\x88\xf0\x27\x33";
const WINDOW_SIZE: usize = 4096;
const FIRST_WRITE: usize = WINDOW_SIZE - 16;

fn expand(bytes: Vec<u8>, limit: usize) -> Result<Vec<u8>, i32> {
    let Some(header) = bytes.strip_prefix(SZDD_MAGIC) else {
        return Ok(bytes);
    };
    let Some((&[algorithm, _], body)) = header.split_first_chunk::<2>() else {
        return Err(LZERROR_READ);
    };
    if algorithm != b'A' {
        return Err(LZERROR_UNKNOWNALG);
    }
    let (size, data) = body.split_first_chunk::<4>().ok_or(LZERROR_READ)?;
    let size = u32::from_le_bytes(*size) as usize;
    if size > limit {
        return Err(LZERROR_GLOBALLOC);
    }
    let mut input = data.iter().copied();
    let mut next = || input.next().ok_or(LZERROR_READ);
    let mut window = [b' '; WINDOW_SIZE];
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| LZERROR_GLOBALLOC)?;
    while output.len() < size {
        let flags = next()?;
        for bit in 0..8 {
            if output.len() == size {
                break;
            }
            if flags & (1 << bit) != 0 {
                let byte = next()?;
                window[(FIRST_WRITE + output.len()) % WINDOW_SIZE] = byte;
                output.push(byte);
                continue;
            }
            let low = next()? as usize;
            let high = next()? as usize;
            let start = low | ((high & 0xf0) << 4);
            let count = (high & 0x0f) + 3;
            if count > size - output.len() {
                return Err(LZERROR_READ);
            }
            // Matches may refer to bytes written earlier in this same match.
            for index in start..start + count {
                let byte = window[index % WINDOW_SIZE];
                window[(FIRST_WRITE + output.len()) % WINDOW_SIZE] = byte;
                output.push(byte);
            }
        }
    }
    Ok(output)
}

fn copy_contents(emu: &mut Emu, src: u64, dst: u64) -> Result<i32, i32> {
    let limit = emu.maps.max_alloc_size.min(i32::MAX as u64) as usize;
    let source = file(emu, src).map_err(|_| LZERROR_BADINHANDLE)?;
    let remaining = source
        .length()
        .map_err(|_| LZERROR_READ)?
        .saturating_sub(source.get_position());
    if remaining > limit as u64 {
        return Err(LZERROR_GLOBALLOC);
    }
    let len = remaining as usize;
    file(emu, dst).map_err(|_| LZERROR_BADOUTHANDLE)?;
    emu.handle_management
        .check_file_locks(src, None, len, false)
        .map_err(|_| LZERROR_READ)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| LZERROR_GLOBALLOC)?;
    bytes.resize(len, 0);
    let source = file(emu, src).map_err(|_| LZERROR_BADINHANDLE)?;
    let mut unread = bytes.as_mut_slice();
    while !unread.is_empty() {
        let n = source.read(unread).map_err(|_| LZERROR_READ)?;
        if n == 0 {
            return Err(LZERROR_READ);
        }
        unread = &mut unread[n..];
    }
    let output = expand(bytes, limit)?;
    emu.handle_management
        .check_file_locks(dst, None, output.len(), true)
        .map_err(|_| LZERROR_WRITE)?;
    let dest = file(emu, dst).map_err(|_| LZERROR_BADOUTHANDLE)?;
    let mut unwritten = output.as_slice();
    while !unwritten.is_empty() {
        let n = dest.write(unwritten).map_err(|_| LZERROR_WRITE)?;
        if n == 0 {
            return Err(LZERROR_WRITE);
        }
        unwritten = &unwritten[n..];
    }
    Ok(output.len() as i32)
}

fn copy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let src = call.arg_u32(emu, 0)? as u64;
    let dst = call.arg_u32(emu, 1)? as u64;
    let count = match copy_contents(emu, src, dst) {
        Ok(value) | Err(value) => value,
    };
    log_api!(emu, "src={src:#x} dst={dst:#x} => {count}");
    Ok(ApiExit::Return(count as u32 as u64))
}

windows_exports! {
    Lz32, EXPORTS, {
        LZOpenFileA => open(false),
        LZOpenFileW => open(true),
        LZCopy => copy(),
        LZClose => close(),
    }
}
