//! Integer conversions for the narrow Windows CRT scanner.

use std::convert::Infallible;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::strconv::parse_integer;
use crate::emu::Emu;
use crate::winapi::common::strings::string_bytes;
use crate::windows::constants::crt::EOF;

struct Field {
    radix: u32,
    bytes: usize,
    width: usize,
    suppress: bool,
}

enum Token {
    Space,
    Literal(u8),
    Integer(Field),
}

fn whitespace(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == b'\x0b'
}

fn token(format: &mut &[u8]) -> Option<Token> {
    let (&byte, rest) = format.split_first()?;
    *format = rest;
    if whitespace(byte) {
        return Some(Token::Space);
    }
    if byte != b'%' {
        return Some(Token::Literal(byte));
    }
    if let Some(rest) = format.strip_prefix(b"%") {
        *format = rest;
        return Some(Token::Literal(b'%'));
    }
    let suppress = format.starts_with(b"*");
    if suppress {
        *format = &format[1..];
    }
    let mut width = None::<usize>;
    while let Some(&digit @ b'0'..=b'9') = format.first() {
        width = Some(
            width
                .unwrap_or(0)
                .checked_mul(10)?
                .checked_add((digit - b'0') as usize)?,
        );
        *format = &format[1..];
    }
    if width == Some(0) {
        return None;
    }
    // Windows long remains 32 bits for both guest ABIs.
    let bytes = if let Some(rest) = format
        .strip_prefix(b"ll")
        .or_else(|| format.strip_prefix(b"I64"))
    {
        *format = rest;
        size_of::<u64>()
    } else if let Some(rest) = format.strip_prefix(b"h") {
        *format = rest;
        size_of::<u16>()
    } else {
        if let Some(rest) = format
            .strip_prefix(b"l")
            .or_else(|| format.strip_prefix(b"I32"))
        {
            *format = rest;
        }
        size_of::<u32>()
    };
    let (&conversion, rest) = format.split_first()?;
    *format = rest;
    let radix = match conversion {
        b'i' => 0,
        b'o' => 8,
        b'd' | b'u' => 10,
        b'x' | b'X' => 16,
        _ => return None,
    };
    Some(Token::Integer(Field {
        radix,
        bytes,
        width: width.unwrap_or(usize::MAX),
        suppress,
    }))
}

pub(crate) fn sscanf(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [source, format] = call.args(emu)?;
    log_api!(emu, "input={source:#x} format={format:#x}");
    let Some(pattern) = string_bytes(emu, format, false, None) else {
        return Ok(ApiExit::bad_address(emu));
    };
    // Reject unsupported conversions before modifying any guest output.
    let mut rest = pattern.as_slice();
    while !rest.is_empty() {
        if token(&mut rest).is_none() {
            return Ok(ApiExit::Unsupported);
        }
    }
    let Some(input) = string_bytes(emu, source, false, None) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let mut input = input.as_slice();
    let mut format = pattern.as_slice();
    let mut assigned = 0;
    let mut converted = false;
    while let Some(item) = token(&mut format) {
        if !matches!(item, Token::Literal(_)) {
            let skip = input.iter().take_while(|&&byte| whitespace(byte)).count();
            input = &input[skip..];
        }
        if input.is_empty() && !matches!(item, Token::Space) {
            return Ok(ApiExit::Return(if converted {
                assigned as u64
            } else {
                EOF
            }));
        }
        let field = match item {
            Token::Literal(byte) => {
                let Some(rest) = input.strip_prefix(&[byte]) else {
                    break;
                };
                input = rest;
                continue;
            }
            Token::Integer(field) => field,
            Token::Space => continue,
        };
        let digits = &input[..input.len().min(field.width)];
        let read_digit =
            |index: u64| Ok::<_, Infallible>(digits.get(index as usize).copied().unwrap_or(0));
        let Ok(value) = parse_integer(read_digit, field.radix, true);
        if value.consumed == 0 {
            break;
        }
        input = &input[value.consumed as usize..];
        converted = true;
        if !field.suppress {
            let output = call.arg(emu, 2 + assigned)?;
            if !emu
                .maps
                .write_bytes(output, &value.bits.to_le_bytes()[..field.bytes])
            {
                return Ok(ApiExit::bad_address(emu));
            }
            assigned += 1;
        }
    }
    Ok(ApiExit::Return(assigned as u64))
}
