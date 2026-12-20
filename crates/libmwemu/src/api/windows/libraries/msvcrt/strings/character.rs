use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;

// This model uses the default C locale; locale-specific tables remain unsupported.
fn change_case(emu: &mut Emu, call: WindowsAbi, wide: bool, upper: bool) -> ApiResult {
    let value = if wide {
        call.arg_u16(emu, 0)? as u32
    } else {
        call.arg_u32(emu, 0)?
    };
    let result = match u8::try_from(value) {
        Ok(byte) if upper => byte.to_ascii_uppercase() as u32,
        Ok(byte) => byte.to_ascii_lowercase() as u32,
        Err(_) => value,
    };
    log_api!(emu, "value={value:#x} => {result:#x}");
    Ok(ApiExit::Return(result as u64))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharacterClass {
    Alphabetic,
    Digit,
    Space,
    Alphanumeric,
    Punctuation,
    Uppercase,
    Lowercase,
    HexDigit,
}

fn classify_character(emu: &mut Emu, call: WindowsAbi, class: CharacterClass) -> ApiResult {
    let value = call.arg_i32(emu, 0)?;
    let result = u8::try_from(value).is_ok_and(|byte| match class {
        CharacterClass::Alphabetic => byte.is_ascii_alphabetic(),
        CharacterClass::Digit => byte.is_ascii_digit(),
        CharacterClass::Space => byte.is_ascii_whitespace() || byte == b'\x0b',
        CharacterClass::Alphanumeric => byte.is_ascii_alphanumeric(),
        CharacterClass::Punctuation => byte.is_ascii_punctuation(),
        CharacterClass::Uppercase => byte.is_ascii_uppercase(),
        CharacterClass::Lowercase => byte.is_ascii_lowercase(),
        CharacterClass::HexDigit => byte.is_ascii_hexdigit(),
    });
    log_api!(emu, "value={value:#x} => {result}");
    Ok(ApiExit::Return(result as u64))
}

windows_exports! {
    Msvcrt, EXPORTS, {
        tolower => change_case(false, false),
        toupper => change_case(false, true),
        towlower => change_case(true, false),
        towupper => change_case(true, true),
        isalpha => classify_character(CharacterClass::Alphabetic),
        isdigit => classify_character(CharacterClass::Digit),
        isspace => classify_character(CharacterClass::Space),
        isalnum => classify_character(CharacterClass::Alphanumeric),
        ispunct => classify_character(CharacterClass::Punctuation),
        isupper => classify_character(CharacterClass::Uppercase),
        islower => classify_character(CharacterClass::Lowercase),
        isxdigit => classify_character(CharacterClass::HexDigit),
    }
}
