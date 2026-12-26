use super::bounded::{read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::strconv::parse_integer_with_limit;
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{
    crt::{Runtime, record_errno},
    memory::write_pointer,
};
use crate::windows::constants::crt::{EINVAL, ERANGE};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberFormat {
    Decimal,
    Signed,
    Unsigned,
    Signed64,
    Unsigned64,
}

fn number(
    emu: &mut Emu,
    call: WindowsAbi,
    format: NumberFormat,
    wide: bool,
    runtime: Runtime,
) -> ApiResult {
    let start = call.arg(emu, 0)?;
    let explicit_base = format != NumberFormat::Decimal;
    let unsigned = matches!(format, NumberFormat::Unsigned | NumberFormat::Unsigned64);
    let long_long = matches!(format, NumberFormat::Signed64 | NumberFormat::Unsigned64);
    let max = if long_long { u64::MAX } else { u32::MAX as u64 };
    let (end, base) = if explicit_base {
        (call.arg(emu, 1)?, call.arg_u32(emu, 2)?)
    } else {
        (0, 10)
    };
    log_api!(emu, "source={start:#x} base={base}");
    let width = if wide { size_of::<u16>() } else { 1 };
    let value = if start == 0 || (base != 0 && !(2..=36).contains(&base)) {
        if !record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::after_exception(emu));
        }
        Default::default()
    } else {
        let read_unit = |index: u64| {
            let address = index
                .checked_mul(width as u64)
                .and_then(|offset| start.checked_add(offset))
                .ok_or(start)?;
            read(emu, address, width)
                .map(|v| u8::try_from(v).unwrap_or(0))
                .map_err(|fault| fault.0)
        };
        match parse_integer_with_limit(read_unit, base, unsigned, max) {
            Ok(integer) => integer,
            Err(address) => {
                emu.memory_exception(
                    ExceptionType::BadAddressDereferencing,
                    address,
                    width,
                    MemoryAccess::Read,
                );
                return Ok(ApiExit::after_exception(emu));
            }
        }
    };
    if end != 0 && !write_pointer(emu, end, start + value.consumed * width as u64) {
        return Ok(ApiExit::bad_address(emu));
    }
    if value.overflow && !record_errno(emu, runtime, ERANGE) {
        return Ok(ApiExit::after_exception(emu));
    }
    Ok(if long_long {
        ApiExit::Return64(value.bits)
    } else {
        ApiExit::Return(value.bits & max)
    })
}

fn digits(emu: &mut Emu, call: WindowsAbi, wide: bool, runtime: Runtime) -> ApiResult {
    let input = call.arg_i32(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let radix = call.arg_u32(emu, 2)?;
    let width = if wide { 2 } else { 1 };
    log_api!(emu, "value={input} radix={radix}");
    if output == 0 || !(2..=36).contains(&radix) {
        if record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::Return(0));
        }
        return Ok(ApiExit::after_exception(emu));
    }
    let signed = input < 0 && radix == 10;
    let mut n = if signed {
        input.unsigned_abs()
    } else {
        input as u32
    };
    let mut buffer = Vec::new();
    loop {
        buffer.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % radix) as usize]);
        n /= radix;
        if n == 0 {
            break;
        }
    }
    if signed {
        buffer.push(b'-');
    }
    for (index, b) in buffer.into_iter().rev().chain([0]).enumerate() {
        let Some(address) = output.checked_add((index * width) as u64) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if write(emu, address, u16::from(b), width).is_err() {
            emu.memory_exception(
                ExceptionType::BadAddressDereferencing,
                address,
                width,
                MemoryAccess::Write,
            );
            return Ok(ApiExit::after_exception(emu));
        }
    }
    Ok(ApiExit::Return(output))
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        atoi => number(NumberFormat::Decimal, false, Runtime::from(library)),
        atol => number(NumberFormat::Decimal, false, Runtime::from(library)),
        _wtoi => number(NumberFormat::Decimal, true, Runtime::from(library)),
        _wtol => number(NumberFormat::Decimal, true, Runtime::from(library)),
        strtol => number(NumberFormat::Signed, false, Runtime::from(library)),
        strtoul => number(NumberFormat::Unsigned, false, Runtime::from(library)),
        wcstol => number(NumberFormat::Signed, true, Runtime::from(library)),
        wcstoul => number(NumberFormat::Unsigned, true, Runtime::from(library)),
        _strtoi64 => number(NumberFormat::Signed64, false, Runtime::from(library)),
        _strtoui64 => number(NumberFormat::Unsigned64, false, Runtime::from(library)),
        _wcstoi64 => number(NumberFormat::Signed64, true, Runtime::from(library)),
        _wcstoui64 => number(NumberFormat::Unsigned64, true, Runtime::from(library)),
        _itoa => digits(false, Runtime::from(library)),
        _itow => digits(true, Runtime::from(library)),
    }
}
