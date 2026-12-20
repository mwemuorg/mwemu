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

fn string(emu: &Emu, start: u64, limit: usize) -> Result<Vec<u8>, FormatError> {
    let mut data = Vec::new();
    for i in 0..=limit {
        let address = start.checked_add(i as u64).ok_or(FormatError::Address)?;
        match emu.maps.read_byte(address).ok_or(FormatError::Address)? {
            0 => return Ok(data),
            _ if i == limit => return Err(FormatError::Limit),
            byte => data.push(byte),
        }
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

fn render(emu: &Emu, format: u64, mut args: Arguments) -> Result<Vec<u8>, FormatError> {
    let bytes = string(emu, format, MAX_FORMAT_BYTES)?;
    let mut out = Vec::new();
    let mut chars = bytes.into_iter();
    while let Some(byte) = chars.next() {
        if out.len() >= MAX_FORMAT_BYTES {
            return Err(FormatError::Limit);
        }
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let spec = chars.next().ok_or(FormatError::Unsupported)?;
        if spec == b'%' {
            out.push(b'%');
            continue;
        }
        if !matches!(
            spec,
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'c' | b's' | b'p'
        ) {
            return Err(FormatError::Unsupported);
        }
        let value = args.next(emu)?;
        let number = value as u32;
        match spec {
            b'd' | b'i' => out.extend((number as i32).to_string().bytes()),
            b'u' => out.extend(number.to_string().bytes()),
            b'x' => out.extend(format!("{number:x}").bytes()),
            b'X' => out.extend(format!("{number:X}").bytes()),
            b'o' => out.extend(format!("{number:o}").bytes()),
            b'c' => out.push(value as u8),
            b's' => out.extend(string(emu, value, MAX_FORMAT_BYTES - out.len())?),
            b'p' => {
                let width = pointer_size(emu) as usize * 2;
                out.extend(format!("{value:0width$X}").bytes());
            }
            _ => return Err(FormatError::Unsupported),
        }
        if out.len() > MAX_FORMAT_BYTES {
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

pub(crate) fn print(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    target: PrintTarget,
    va_list: bool,
) -> ApiResult {
    let common = target == PrintTarget::Common;
    let explicit = target != PrintTarget::Stdout;
    let start = if common {
        if emu.cfg.arch.is_64bits() { 1 } else { 2 }
    } else {
        0
    };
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
        let supported_options =
            _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;
        if options & !supported_options != 0 || locale != 0 {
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
        match render(emu, fmt, args) {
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
    let mut output = match render(emu, format, arguments) {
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
