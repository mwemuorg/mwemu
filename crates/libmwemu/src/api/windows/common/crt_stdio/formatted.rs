use crate::api::abi::windows::WindowsAbi;
use crate::api::abi::windows::{ArgumentError, CallingConvention::Cdecl, WindowsAbi::WinApi};
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::crt_stdio::{descriptors, set_errno, with_stream};
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::windows::constants::crt::*;

enum FormatError {
    Address,
    Argument(ArgumentError),
    Unsupported,
    Limit,
}

const MAX_FORMAT_BYTES: usize = 1 << 20;

const COMMON_PRINTF_OPTIONS: u64 =
    _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;

trait FormatUnit: Copy + From<u8> + Into<u16> {
    fn read(emu: &Emu, address: u64) -> Option<Self>;
    fn character(value: u64) -> Self;
    fn encode(output: Vec<Self>) -> Vec<u8>;
}

impl FormatUnit for u8 {
    fn read(emu: &Emu, address: u64) -> Option<Self> {
        emu.maps.read_byte(address)
    }

    fn character(value: u64) -> Self {
        value as u8
    }

    fn encode(output: Vec<Self>) -> Vec<u8> {
        output
    }
}

impl FormatUnit for u16 {
    fn read(emu: &Emu, address: u64) -> Option<Self> {
        emu.maps.read_word(address)
    }

    fn character(value: u64) -> Self {
        value as u16
    }

    fn encode(output: Vec<Self>) -> Vec<u8> {
        output.into_iter().flat_map(u16::to_le_bytes).collect()
    }
}

fn string<T: FormatUnit>(emu: &Emu, start: u64, limit: usize) -> Result<Vec<T>, FormatError> {
    let mut data = Vec::new();
    for i in 0..=limit {
        let offset = (i * size_of::<T>()) as u64;
        let address = start.checked_add(offset).ok_or(FormatError::Address)?;
        let unit = T::read(emu, address).ok_or(FormatError::Address)?;
        if unit.into() == 0 {
            return Ok(data);
        }
        if i == limit {
            return Err(FormatError::Limit);
        }
        data.push(unit);
    }
    Err(FormatError::Limit)
}

enum Arguments {
    Stack(usize),
    List(u64),
}

impl Arguments {
    fn next(&mut self, emu: &Emu) -> Result<u64, FormatError> {
        match self {
            Self::Stack(index) => {
                let value = WinApi(Cdecl)
                    .arg(emu, *index)
                    .map_err(FormatError::Argument)?;
                *index += 1;
                Ok(value)
            }
            Self::List(cursor) => {
                let value = read_pointer(emu, *cursor).ok_or(FormatError::Address)?;
                *cursor = cursor
                    .checked_add(pointer_size(emu))
                    .ok_or(FormatError::Address)?;
                Ok(value)
            }
        }
    }
}

fn render<T: FormatUnit>(
    emu: &Emu,
    format: u64,
    mut args: Arguments,
) -> Result<Vec<T>, FormatError> {
    let limit = MAX_FORMAT_BYTES / size_of::<T>();
    let units = string::<T>(emu, format, limit)?;
    let mut out = Vec::new();
    let mut chars = units.into_iter();
    while let Some(unit) = chars.next() {
        if out.len() >= limit {
            return Err(FormatError::Limit);
        }
        if unit.into() != b'%' as u16 {
            out.push(unit);
            continue;
        }
        let mut next_specifier = || {
            chars
                .next()
                .and_then(|c| u8::try_from(c.into()).ok())
                .ok_or(FormatError::Unsupported)
        };
        let spec = next_specifier()?;
        if spec == b'%' {
            out.push(T::from(b'%'));
            continue;
        }
        let zero_pad = spec == b'0';
        let mut width = 0usize;
        let mut spec = spec;
        while spec.is_ascii_digit() {
            width = width * 10 + (spec - b'0') as usize;
            if width > limit - out.len() {
                return Err(FormatError::Limit);
            }
            spec = next_specifier()?;
        }
        let pointer_integer = spec == b'z';
        let spec = if pointer_integer {
            match next_specifier()? {
                unsigned @ (b'u' | b'x' | b'X' | b'o') => unsigned,
                _ => return Err(FormatError::Unsupported),
            }
        } else {
            spec
        };
        let spec = if spec == b'l' && size_of::<T>() == size_of::<u16>() {
            match next_specifier()? {
                wide @ (b's' | b'c') => wide,
                _ => return Err(FormatError::Unsupported),
            }
        } else {
            spec
        };
        if matches!(spec, b'c' | b's' | b'p') && width == 0 && !zero_pad {
            let value = args.next(emu)?;
            match spec {
                b'c' => out.push(T::character(value)),
                b's' => out.extend(string::<T>(emu, value, limit - out.len())?),
                _ => {
                    let digits = pointer_size(emu) as usize * 2;
                    out.extend(format!("{value:0digits$X}").bytes().map(T::from));
                }
            }
        } else {
            if !matches!(spec, b'd' | b'i' | b'u' | b'x' | b'X' | b'o') {
                return Err(FormatError::Unsupported);
            }
            let value = args.next(emu)?;
            let number = if pointer_integer {
                value
            } else {
                value & u32::MAX as u64
            };
            let digits = match spec {
                b'd' | b'i' => (number as i32).to_string(),
                b'x' => format!("{number:x}"),
                b'X' => format!("{number:X}"),
                b'o' => format!("{number:o}"),
                _ => number.to_string(),
            };
            let padding = width.saturating_sub(digits.len());
            let mut digits = digits.as_str();
            if zero_pad && let Some(magnitude) = digits.strip_prefix('-') {
                out.push(T::from(b'-'));
                digits = magnitude;
            }
            let fill = if zero_pad { b'0' } else { b' ' };
            out.resize(out.len() + padding, T::from(fill));
            out.extend(digits.bytes().map(T::from));
        }
        if out.len() > limit {
            return Err(FormatError::Limit);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintTarget {
    Stdout,
    Stream,
    Common,
}

fn options_slots(emu: &Emu) -> usize {
    size_of::<u64>() / pointer_size(emu) as usize
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CommonBuffer {
    Plain,
    Secure,
    CountedSecure,
}

pub(super) fn wide_buffer(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    mode: CommonBuffer,
) -> ApiResult {
    common_buffer::<u16>(emu, call, runtime, mode)
}

pub(super) fn narrow_buffer(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    mode: CommonBuffer,
) -> ApiResult {
    common_buffer::<u8>(emu, call, runtime, mode)
}

fn common_buffer<T: FormatUnit>(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    mode: CommonBuffer,
) -> ApiResult {
    let secure = mode != CommonBuffer::Plain;
    let wide = size_of::<T>() == size_of::<u16>();
    const TRUNCATED: i32 = -2;

    let start = options_slots(emu);
    let options = call.arg_u64(emu, 0)?;
    let destination = call.arg(emu, start)?;
    let capacity = call.arg(emu, start + 1)?;
    let mut next = start + 2;
    let count = if mode == CommonBuffer::CountedSecure {
        let count = call.arg(emu, next)?;
        next += 1;
        if !emu.cfg.arch.is_64bits() && count == u32::MAX as u64 {
            _TRUNCATE
        } else {
            count
        }
    } else {
        _TRUNCATE
    };
    let format = call.arg(emu, next)?;
    let locale = call.arg(emu, next + 1)?;
    let list = call.arg(emu, next + 2)?;
    log_api!(
        emu,
        "destination={destination:#x} capacity={capacity} format={format:#x}"
    );
    let standard = !secure && options & _CRT_INTERNAL_PRINTF_STANDARD_SNPRINTF_BEHAVIOR != 0;
    let allowed = if secure {
        COMMON_PRINTF_OPTIONS
    } else {
        COMMON_PRINTF_OPTIONS | _CRT_INTERNAL_PRINTF_STANDARD_SNPRINTF_BEHAVIOR
    };
    // Only the legacy wide mode reads %s and %c as UTF-16.
    if !matches!(runtime, Runtime::Ucrt)
        || options & !allowed != 0
        || (wide && options & _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS == 0)
        || locale != 0
        || (capacity == 0 && !standard)
    {
        return Ok(ApiExit::Unsupported);
    }
    let mut output = match render::<T>(emu, format, Arguments::List(list)) {
        Ok(data) => data,
        Err(FormatError::Argument(error)) => return Err(error),
        Err(FormatError::Address) => return Ok(ApiExit::bad_address(emu)),
        Err(FormatError::Limit | FormatError::Unsupported) => return Ok(ApiExit::Unsupported),
    };
    let length = output.len() as u64;
    if capacity == 0 {
        return Ok(ApiExit::Return(length));
    }
    let limit = count.min(capacity - 1);
    let result = if length <= limit {
        length
    } else if mode == CommonBuffer::Secure || (count != _TRUNCATE && count >= capacity) {
        // A secure write without a truncation allowance requires the invalid-parameter handler.
        return Ok(ApiExit::Unsupported);
    } else {
        output.truncate(limit as usize);
        if standard {
            length
        } else if secure {
            EOF
        } else {
            TRUNCATED.cast_unsigned() as u64
        }
    };
    output.push(T::from(0));
    let bytes = T::encode(output);
    if destination == 0
        || !emu
            .maps
            .validate_write_range(destination, bytes.len() as u64)
        || !emu.maps.write_bytes(destination, &bytes)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(result))
}

pub(crate) fn print(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    target: PrintTarget,
    va_list: bool,
) -> ApiResult {
    let common = target == PrintTarget::Common;
    let explicit = target != PrintTarget::Stdout;
    let start = if common { options_slots(emu) } else { 0 };
    let stream = if explicit {
        Some(call.arg(emu, start)?)
    } else {
        None
    };
    let fmt_index = start + usize::from(explicit);
    let fmt = call.arg(emu, fmt_index)?;
    if common {
        let locale = call.arg(emu, fmt_index + 1)?;
        let options = call.arg_u64(emu, 0)?;
        // Neither option changes the supported narrow character and integer conversions.
        if options & !COMMON_PRINTF_OPTIONS != 0 || locale != 0 {
            return Ok(ApiExit::Unsupported);
        }
    }
    let first = fmt_index + 1 + usize::from(common);
    let args = if !va_list {
        Arguments::Stack(first)
    } else {
        Arguments::List(call.arg(emu, first)?)
    };
    let fd = match stream {
        Some(s) => with_stream(emu, runtime, s, |v| v.fd),
        None => Some(1),
    };
    log_api!(emu, "format={fmt:#x}");
    let result = if let Some(fd) = fd {
        match render::<u8>(emu, fmt, args) {
            Ok(bytes) => descriptors::write_slice(emu, runtime, fd, &bytes)
                .and_then(|n| if n == bytes.len() { Ok(n) } else { Err(EIO) }),
            Err(FormatError::Argument(error)) => return Err(error),
            Err(FormatError::Address) => {
                return Ok(ApiExit::bad_address(emu));
            }
            Err(FormatError::Limit | FormatError::Unsupported) => {
                return Ok(ApiExit::Unsupported);
            }
        }
    } else {
        Err(EBADF)
    };
    match result {
        Ok(n) => Ok(ApiExit::Return(n as u64)),
        Err(error) => {
            if let Some(s) = stream {
                with_stream(emu, runtime, s, |v| v.error = true);
            }
            set_errno(emu, runtime, error);
            Ok(ApiExit::Return(EOF))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferLimit {
    Unbounded,
    Bounded,
    Legacy,
}

pub(crate) fn buffer(
    emu: &mut Emu,
    call: WindowsAbi,
    limit: BufferLimit,
    va_list: bool,
) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let bounded = limit != BufferLimit::Unbounded;
    let legacy = limit == BufferLimit::Legacy;
    let capacity = if bounded {
        Some(call.arg(emu, 1)?)
    } else {
        None
    };
    let format_index = 1 + usize::from(bounded);
    let format = call.arg(emu, format_index)?;
    let first = format_index + 1;
    let arguments = if va_list {
        Arguments::List(call.arg(emu, first)?)
    } else {
        Arguments::Stack(first)
    };
    log_api!(
        emu,
        "destination={destination:#x} capacity={capacity:?} format={format:#x}"
    );
    let mut output = match render::<u8>(emu, format, arguments) {
        Ok(data) => data,
        Err(FormatError::Argument(error)) => return Err(error),
        Err(FormatError::Address) => {
            return Ok(ApiExit::bad_address(emu));
        }
        Err(FormatError::Limit | FormatError::Unsupported) => {
            return Ok(ApiExit::Unsupported);
        }
    };
    let length = output.len();
    let capacity = capacity.map_or(usize::MAX, |c| usize::try_from(c).unwrap_or(usize::MAX));
    if capacity != 0 {
        if legacy && length >= capacity {
            output.truncate(capacity);
        } else {
            output.truncate(capacity - 1);
            output.push(0);
        }
        if destination == 0
            || !emu
                .maps
                .validate_write_range(destination, output.len() as u64)
            || !emu.maps.write_bytes(destination, &output)
        {
            return Ok(ApiExit::bad_address(emu));
        }
    }
    let result = if legacy && length > capacity {
        EOF
    } else {
        length as u64
    };
    Ok(ApiExit::Return(result))
}
