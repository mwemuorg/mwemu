use super::bounded::{read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::unix::{MemoryError, memory};
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::winapi::catalog::windows_exports;

type Fault = (u64, MemoryAccess);

fn advance(address: u64, width: usize, access: MemoryAccess) -> Result<u64, Fault> {
    address.checked_add(width as u64).ok_or((address, access))
}

fn length(emu: &Emu, mut source: u64, width: usize) -> Result<u64, Fault> {
    let start = source;
    while read(emu, source, width)? != 0 {
        source = advance(source, width, MemoryAccess::Read)?;
    }
    Ok((source - start) / width as u64)
}

fn compare(
    emu: &Emu,
    mut left: u64,
    mut right: u64,
    count: u64,
    width: usize,
    fold: bool,
) -> Result<u64, Fault> {
    let fold_unit = |unit: u16| {
        if fold && unit <= 0x7f {
            u16::from((unit as u8).to_ascii_lowercase())
        } else {
            unit
        }
    };
    for _ in 0..count {
        let a = fold_unit(read(emu, left, width)?);
        let b = fold_unit(read(emu, right, width)?);
        if a != b || a == 0 {
            return Ok((i32::from(a) - i32::from(b)) as u32 as u64);
        }
        left = advance(left, width, MemoryAccess::Read)?;
        right = advance(right, width, MemoryAccess::Read)?;
    }
    Ok(0)
}

fn copy_units(
    emu: &mut Emu,
    destination: u64,
    mut source: u64,
    width: usize,
    count: Option<u64>,
    append: bool,
) -> Result<u64, Fault> {
    let mut out = destination;
    if append {
        while read(emu, out, width)? != 0 {
            out = advance(out, width, MemoryAccess::Read)?;
        }
    }
    let mut ended = false;
    for _ in 0..count.unwrap_or(u64::MAX) {
        let unit = if ended { 0 } else { read(emu, source, width)? };
        write(emu, out, unit, width)?;
        ended = unit == 0;
        if ended && (append || count.is_none()) {
            return Ok(destination);
        }
        out = advance(out, width, MemoryAccess::Write)?;
        if !ended {
            source = advance(source, width, MemoryAccess::Read)?;
        }
    }
    if append {
        write(emu, out, 0, width)?;
    }
    Ok(destination)
}

fn scan(emu: &Emu, mut source: u64, value: u8, count: u64) -> Result<u64, Fault> {
    for _ in 0..count {
        if read(emu, source, 1)? == u16::from(value) {
            return Ok(source);
        }
        source = advance(source, 1, MemoryAccess::Read)?;
    }
    Ok(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StringOp {
    Length,
    Copy,
    Append,
    Find,
    FindLast,
    Substring,
    CompareBytes,
    Scan,
    Compare,
    CompareFolded,
}

pub(crate) fn string_operation(
    emu: &mut Emu,
    call: WindowsAbi,
    operation: StringOp,
    wide: bool,
    arguments: usize,
) -> ApiResult {
    let a = call.arg(emu, 0)?;
    let b = if arguments >= 2 { call.arg(emu, 1)? } else { 0 };
    let count = if arguments == 3 {
        Some(call.arg(emu, 2)?)
    } else {
        None
    };
    let width = if wide { size_of::<u16>() } else { 1 };
    let byte_fault = |error: MemoryError| (error.address, MemoryAccess::Read);
    let result = match operation {
        StringOp::Length => length(emu, a, width),
        StringOp::Copy => copy_units(emu, a, b, width, count, false),
        StringOp::Append => copy_units(emu, a, b, width, count, true),
        StringOp::Find | StringOp::FindLast => {
            memory::find_character(emu, a, b as u8, operation == StringOp::FindLast)
                .map_err(byte_fault)
        }
        StringOp::Substring => memory::find_string(emu, a, b).map_err(byte_fault),
        StringOp::CompareBytes => memory::compare_bytes(emu, a, b, count.unwrap_or_default())
            .map(|n| u64::from(n as u32))
            .map_err(byte_fault),
        StringOp::Scan => scan(emu, a, b as u8, count.unwrap_or_default()),
        StringOp::Compare | StringOp::CompareFolded => compare(
            emu,
            a,
            b,
            count.unwrap_or(u64::MAX),
            width,
            operation == StringOp::CompareFolded,
        ),
    };
    match result {
        Ok(value) => return Ok(ApiExit::Return(value)),
        Err((address, access)) => {
            emu.memory_exception(
                ExceptionType::BadAddressDereferencing,
                address,
                width,
                access,
            );
        }
    }
    Ok(ApiExit::after_exception(emu))
}

pub(crate) fn compare_canonical(emu: &mut Emu, call: WindowsAbi, width: usize) -> ApiResult {
    let [left, right] = call.args(emu)?;
    log_api!(emu, "left={left:#x} right={right:#x}");
    match compare(emu, left, right, u64::MAX, width, false) {
        Ok(value) => Ok(ApiExit::Return(value)),
        Err((address, access)) => {
            emu.memory_exception(
                ExceptionType::BadAddressDereferencing,
                address,
                width,
                access,
            );
            Ok(ApiExit::after_exception(emu))
        }
    }
}

windows_exports! {
    Msvcrt, EXPORTS, {
        strlen => string_operation(StringOp::Length, false, 1) trace(),
        wcslen => string_operation(StringOp::Length, true, 1) trace(),
        strcpy => string_operation(StringOp::Copy, false, 2) trace(),
        wcscpy => string_operation(StringOp::Copy, true, 2) trace(),
        strcat => string_operation(StringOp::Append, false, 2) trace(),
        wcscat => string_operation(StringOp::Append, true, 2) trace(),
        strcmp => string_operation(StringOp::Compare, false, 2) trace(),
        wcscmp => string_operation(StringOp::Compare, true, 2) trace(),
        _stricmp => string_operation(StringOp::CompareFolded, false, 2) trace(),
        _strcmpi => string_operation(StringOp::CompareFolded, false, 2) trace(),
        _wcsicmp => string_operation(StringOp::CompareFolded, true, 2) trace(),
        strchr => string_operation(StringOp::Find, false, 2) trace(),
        strstr => string_operation(StringOp::Substring, false, 2) trace(),
        strncpy => string_operation(StringOp::Copy, false, 3) trace(),
        wcsncpy => string_operation(StringOp::Copy, true, 3) trace(),
        strncat => string_operation(StringOp::Append, false, 3) trace(),
        wcsncat => string_operation(StringOp::Append, true, 3) trace(),
        strncmp => string_operation(StringOp::Compare, false, 3) trace(),
        _strnicmp => string_operation(StringOp::CompareFolded, false, 3) trace(),
        _wcsnicmp => string_operation(StringOp::CompareFolded, true, 3) trace(),
        memcmp => string_operation(StringOp::CompareBytes, false, 3) trace(),
        memchr => string_operation(StringOp::Scan, false, 3) trace(),
    }
}
