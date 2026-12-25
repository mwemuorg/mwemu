use std::{cmp::Ordering, str::from_utf8};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::read_guest_bytes;
use crate::winapi::common::{
    shell_strings::{SortMode, compare_units, source_units},
    strings,
};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::nls::*;
use crate::windows::structures::{CpInfo, Structure};

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocaleQuery {
    DefaultId,
    DefaultName,
    FromId,
    FromName,
    Validate,
}

fn valid_locale(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let locale = call.arg_u32(emu, 0)?;
    let flags = call.arg_u32(emu, 1)?;
    let valid = matches!(flags, LCID_INSTALLED | LCID_SUPPORTED)
        && (locale == EN_US_LOCALE || locale as u64 == LOCALE_INVARIANT);
    log_api!(emu, "locale={locale:#x} flags={flags:#x} valid={valid}");
    Ok(ApiExit::Return(valid.into()))
}

fn query_locale(emu: &mut Emu, call: WindowsAbi, query: LocaleQuery) -> ApiResult {
    let name = "en-US";
    let result = match query {
        LocaleQuery::DefaultId => Ok(u64::from(EN_US_LOCALE)),
        LocaleQuery::DefaultName | LocaleQuery::FromId => {
            let convert = query == LocaleQuery::FromId;
            if convert {
                let id = call.arg_u32(emu, 0)?;
                let flags = call.arg_u32(emu, 3)?;
                if ![
                    u64::from(EN_US_LOCALE),
                    LOCALE_USER_DEFAULT,
                    LOCALE_SYSTEM_DEFAULT,
                ]
                .contains(&u64::from(id))
                    || flags != 0
                {
                    return Ok(ApiExit::Unsupported);
                }
            }
            let index = usize::from(convert);
            let dest = call.arg(emu, index)?;
            let capacity = call.arg_i32(emu, index + 1)?;
            let bytes = Encoding::Wide.terminated(&name.encode_utf16().collect::<Vec<_>>());
            let required = (bytes.len() / 2) as i32;

            if convert && capacity == 0 {
                Ok(required as u64)
            } else if capacity < 0 || dest == 0 {
                Err(ERROR_INVALID_PARAMETER)
            } else if capacity < required {
                Err(ERROR_INSUFFICIENT_BUFFER)
            } else if !emu.maps.validate_write_range(dest, bytes.len() as u64)
                || !emu.maps.write_bytes(dest, &bytes)
            {
                Err(ERROR_NOACCESS)
            } else {
                Ok(required as u64)
            }
        }
        LocaleQuery::FromName | LocaleQuery::Validate => {
            let address = call.arg(emu, 0)?;
            let convert = query == LocaleQuery::FromName;
            let flags = if convert { call.arg_u32(emu, 1)? } else { 0 };
            let supported = address == 0 && convert
                || Encoding::Wide
                    .read(emu, address)
                    .ok()
                    .is_some_and(|v| String::from_utf16_lossy(&v).eq_ignore_ascii_case(name));
            if flags != 0 || !supported {
                return Ok(ApiExit::Unsupported);
            }
            Ok(if convert { u64::from(EN_US_LOCALE) } else { 1 })
        }
    };
    let value = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    log_api!(emu, "=> {value:#x}");
    Ok(ApiExit::Return(value))
}

const MAX_PROCESS_UI_LANGUAGES: usize = 5;

// The guest NLS profile currently exposes US English and its neutral language.
const UI_LANGUAGES: [(u16, &str, &str); 2] = [
    (EN_US_LOCALE as u16, "0409", "en-US"),
    (LANG_ENGLISH, "0009", "en"),
];

pub(crate) fn set_process_languages(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [flags, mut address, count] = call.args(emu)?;
    let flags = flags as u32;
    log_api!(
        emu,
        "flags={flags:#x} languages={address:#x} count={count:#x}"
    );
    if !matches!(flags, 0 | MUI_LANGUAGE_NAME | MUI_LANGUAGE_ID) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let mut languages = Vec::new();
    if address != 0 {
        for _ in 0..MAX_PROCESS_UI_LANGUAGES {
            let Ok(units) = Encoding::Wide.read(emu, address) else {
                return Ok(ApiExit::bad_address(emu));
            };
            if units.is_empty() {
                break;
            }
            let Ok(value) = String::from_utf16(&units) else {
                emu.set_last_error(ERROR_INVALID_PARAMETER);
                return Ok(ApiExit::Return(0));
            };
            let Some(&(id, _, _)) = UI_LANGUAGES.iter().find(|(_, hex, name)| {
                value.eq_ignore_ascii_case(if flags == MUI_LANGUAGE_ID { hex } else { name })
            }) else {
                return Ok(ApiExit::Unsupported);
            };
            if !languages.contains(&id) {
                languages.push(id);
            }
            let width = ((units.len() + 1) * size_of::<u16>()) as u64;
            let Some(next) = address.checked_add(width) else {
                return Ok(ApiExit::bad_address(emu));
            };
            address = next;
        }
    }
    if count != 0 && !languages.is_empty() && !emu.maps.write_dword(count, languages.len() as u32) {
        return Ok(ApiExit::bad_address(emu));
    }
    emu.guest_windows.user.process_ui_languages = languages;
    Ok(ApiExit::Return(1))
}

pub(crate) fn process_languages(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    if !matches!(flags, 0 | MUI_LANGUAGE_NAME | MUI_LANGUAGE_ID) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let mut names = Vec::new();
    for lang in &emu.guest_windows.user.process_ui_languages {
        let Some(&(_, hex, name)) = UI_LANGUAGES.iter().find(|(id, _, _)| id == lang) else {
            return Ok(ApiExit::Unsupported);
        };
        names.push(if flags == MUI_LANGUAGE_ID { hex } else { name });
    }
    write_languages(emu, call, flags, &names.join("\0"), names.len() as u32)
}

pub(crate) fn preferred_languages(emu: &mut Emu, call: WindowsAbi, thread: bool) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    let merge_flags = MUI_MERGE_USER_FALLBACK | MUI_MERGE_SYSTEM_FALLBACK;
    let merge = if thread { flags & merge_flags } else { 0 };
    if merge == MUI_MERGE_SYSTEM_FALLBACK {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let include_neutral = merge == merge_flags;
    let text = match flags & !merge {
        0 | MUI_LANGUAGE_NAME if include_neutral => "en-US\0en",
        MUI_LANGUAGE_ID if include_neutral => "0409\x000009",
        0 | MUI_LANGUAGE_NAME => "en-US",
        MUI_LANGUAGE_ID => "0409",
        _ => {
            return Ok(ApiExit::Unsupported);
        }
    };
    write_languages(emu, call, flags, text, if include_neutral { 2 } else { 1 })
}

fn write_languages(
    emu: &mut Emu,
    call: WindowsAbi,
    flags: u32,
    text: &str,
    total: u32,
) -> ApiResult {
    let count = call.arg(emu, 1)?;
    let out = call.arg(emu, 2)?;
    let size = call.arg(emu, 3)?;
    let mut bytes = Encoding::Wide.terminated(&text.encode_utf16().collect::<Vec<_>>());
    bytes.extend([0, 0]);
    let required = (bytes.len() / 2) as u32;
    let result = (|| {
        let capacity = emu.maps.read_dword(size).ok_or(ERROR_NOACCESS)?;
        if count == 0
            || size == 0
            || !emu.maps.validate_write_range(count, 4)
            || !emu.maps.validate_write_range(size, 4)
        {
            return Err(ERROR_NOACCESS);
        }
        if out != 0
            && capacity >= required
            && !emu.maps.validate_write_range(out, bytes.len() as u64)
        {
            return Err(ERROR_NOACCESS);
        }
        emu.maps.write_dword(size, required);
        if total != 0 {
            emu.maps.write_dword(count, total);
        }
        if out == 0 && capacity == 0 {
            return Ok(());
        }
        if capacity < required {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if out == 0 || !emu.maps.write_bytes(out, &bytes) {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(emu, "flags={flags:#x}");
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn ascii_ctype1(byte: u8) -> u16 {
    let category = match byte {
        b'A'..=b'Z' => C1_ALPHA | C1_UPPER,
        b'a'..=b'z' => C1_ALPHA | C1_LOWER,
        b'0'..=b'9' => C1_DIGIT,
        b' ' => C1_BLANK | C1_SPACE,
        b'\t' => C1_CNTRL | C1_SPACE | C1_BLANK,
        b'\n'..=b'\r' => C1_CNTRL | C1_SPACE,
        0..=31 | 127 => C1_CNTRL,
        _ => C1_PUNCT,
    };
    C1_DEFINED
        | category
        | if byte.is_ascii_hexdigit() {
            C1_XDIGIT
        } else {
            0
        }
}

fn ascii_ctype2(byte: u8) -> u16 {
    match byte {
        b'A'..=b'Z' | b'a'..=b'z' => C2_LEFTTORIGHT,
        b'0'..=b'9' => C2_EUROPENUMBER,
        b'+' | b'-' => C2_EUROPESEPARATOR,
        b'#' | b'$' | b'%' => C2_EUROPETERMINATOR,
        b',' | b'.' | b'/' | b':' => C2_COMMONSEPARATOR,
        b'\n' | b'\r' | 28..=30 => C2_BLOCKSEPARATOR,
        b'\t' | 11 | 31 => C2_SEGMENTSEPARATOR,
        b' ' | 12 => C2_WHITESPACE,
        0..=31 | 127 => C2_NOTAPPLICABLE,
        _ => C2_OTHERNEUTRAL,
    }
}

fn latin_ctype1(unit: u16) -> Option<u16> {
    let category = match char::from_u32(unit as u32)? {
        c if c.is_ascii() => return Some(ascii_ctype1(c as u8)),
        '\u{85}' => C1_CNTRL | C1_SPACE,
        '\u{80}'..='\u{9f}' => C1_CNTRL,
        '\u{a0}' => C1_BLANK | C1_SPACE,
        '\u{ad}' => C1_PUNCT | C1_CNTRL,
        '²' | '³' | '¹' => C1_PUNCT | C1_DIGIT,
        'ª' | 'µ' | 'º' => C1_PUNCT | C1_ALPHA | C1_LOWER,
        'À'..='Ö' | 'Ø'..='Þ' | 'Œ' | 'Š' | 'Ÿ' | 'Ž' => C1_ALPHA | C1_UPPER,
        'ß'..='ö' | 'ø'..='ÿ' | 'œ' | 'š' | 'ž' | 'ƒ' => C1_ALPHA | C1_LOWER,
        'ˆ' | '˜' | '€' | '™' => 0,
        '¡'..='ÿ' | '–'..='—' | '‘'..='‚' | '“'..='„' | '†'..='•' | '…' | '‰' | '‹' | '›' => {
            C1_PUNCT
        }
        _ => return None,
    };
    Some(C1_DEFINED | category)
}

fn ascii_ctype3(byte: u8) -> u16 {
    match byte {
        b'A'..=b'Z' | b'a'..=b'z' => C3_HALFWIDTH | C3_ALPHA,
        b'0'..=b'9' => C3_HALFWIDTH,
        b'\t'..=b'\r' => C3_SYMBOL,
        0..=31 | 127 => 0,
        b'\'' | b'-' => C3_HALFWIDTH | C3_LEXICAL,
        b'^' | b'`' => C3_HALFWIDTH | C3_LEXICAL | C3_SYMBOL | C3_DIACRITIC,
        b'"' | b'$' | b'/' | b'=' | b'@' | b'\\' | b'_' | b'~' => {
            C3_HALFWIDTH | C3_LEXICAL | C3_SYMBOL
        }
        _ => C3_HALFWIDTH | C3_SYMBOL,
    }
}

fn get_character_types(emu: &mut Emu, call: WindowsAbi, wide: bool, first: usize) -> ApiResult {
    let locale = if first != 0 { call.arg_u32(emu, 0)? } else { 0 };
    let info_type = call.arg_u32(emu, first)?;
    let source = call.arg(emu, first + 1)?;
    let count = call.arg_i32(emu, first + 2)?;
    let types = call.arg(emu, first + 3)?;
    log_api!(
        emu,
        "locale={locale:#x} info_type={info_type} source={source:#x} count={count} character_types={types:#x}"
    );
    let result = (|| {
        if count == 0 || types == 0 || types == source {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !matches!(info_type, CT_CTYPE1 | CT_CTYPE2 | CT_CTYPE3) {
            return Err(ERROR_INVALID_FLAGS);
        }
        let mut units = source_units(emu, source, count.max(-1), wide)?;
        if count < 0 {
            units.push(0);
        }
        let mut bytes = Vec::with_capacity(units.len() * size_of::<u16>());
        for unit in units {
            let value = match info_type {
                CT_CTYPE1 => latin_ctype1(unit),
                CT_CTYPE2 if unit <= 0x7f => Some(ascii_ctype2(unit as u8)),
                CT_CTYPE3 if unit <= 0x7f => Some(ascii_ctype3(unit as u8)),
                _ => None,
            };
            let Some(value) = value else {
                return Ok(false);
            };
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        if !emu.maps.validate_write_range(types, bytes.len() as u64) {
            return Err(ERROR_NOACCESS);
        }
        emu.maps
            .write_bytes(types, &bytes)
            .then_some(true)
            .ok_or(ERROR_NOACCESS)
    })();
    match result {
        Ok(false) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(error) => emu.set_last_error(error),
        Ok(true) => {}
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn collation_result(order: Ordering) -> u64 {
    match order {
        Ordering::Less => CSTR_LESS_THAN,
        Ordering::Equal => CSTR_EQUAL,
        Ordering::Greater => CSTR_GREATER_THAN,
    }
}

fn compare_strings(emu: &mut Emu, call: WindowsAbi, wide: bool, ordinal: bool) -> ApiResult {
    let first = if ordinal { 0 } else { 2 };
    let locale = if ordinal { 0 } else { call.arg_u32(emu, 0)? };
    let flags = call.arg_u32(emu, if ordinal { 4 } else { 1 })?;
    let left = call.arg(emu, first)?;
    let left_count = call.arg_i32(emu, first + 1)?;
    let right = call.arg(emu, first + 2)?;
    let right_count = call.arg_i32(emu, first + 3)?;
    log_api!(
        emu,
        "locale={locale:#x} flags={flags:#x} left={left:#x} left_count={left_count} right={right:#x} right_count={right_count}"
    );
    let result = (|| {
        if ordinal && flags > 1 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !ordinal
            && (![
                0,
                LOCALE_USER_DEFAULT,
                LOCALE_SYSTEM_DEFAULT,
                u64::from(EN_US_LOCALE),
                LOCALE_INVARIANT,
            ]
            .contains(&u64::from(locale))
                || flags & !(NORM_IGNORECASE | SORT_STRINGSORT) != 0)
        {
            return Ok(None);
        }
        let length = |count: i32| if ordinal { count } else { count.max(-1) };
        let left = source_units(emu, left, length(left_count), wide)?;
        let right = source_units(emu, right, length(right_count), wide)?;
        let ignore_case = flags & NORM_IGNORECASE != 0;
        let mode = if ordinal {
            SortMode::Ordinal
        } else if flags & SORT_STRINGSORT != 0 {
            SortMode::String
        } else {
            SortMode::Word
        };
        let Some(order) = compare_units(&left, &right, mode, ignore_case) else {
            return Ok(None);
        };
        Ok(Some(collation_result(order)))
    })();
    let value = match result {
        Ok(Some(value)) => value,
        Ok(None) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn locale_info(emu: &mut Emu, call: WindowsAbi, wide: bool, ex: bool) -> ApiResult {
    let locale = call.arg(emu, 0)?;
    let kind = u64::from(call.arg_u32(emu, 1)?);
    let output = call.arg(emu, 2)?;
    let capacity = call.arg_i32(emu, 3)?;
    let supported = if ex {
        locale == 0
            || Encoding::Wide
                .read(emu, locale)
                .is_ok_and(|n| String::from_utf16_lossy(&n).eq_ignore_ascii_case("en-US"))
    } else {
        [
            LOCALE_USER_DEFAULT,
            LOCALE_SYSTEM_DEFAULT,
            u64::from(EN_US_LOCALE),
            0,
        ]
        .contains(&locale)
    };
    log_api!(
        emu,
        "locale={locale:#x} type={kind:#x} output={output:#x} capacity={capacity}"
    );
    if !supported {
        return Ok(ApiExit::Unsupported);
    }
    let value = if kind == LOCALE_SNAME {
        Some("en-US")
    } else {
        strings::locale_info_value(kind)
    };
    let result = if let Some(text) = value {
        strings::write_text(emu, output, capacity, text, wide)
    } else if kind & LOCALE_RETURN_NUMBER != 0 && kind as u16 != 0 {
        return Ok(ApiExit::Unsupported);
    } else {
        emu.set_last_error(ERROR_INVALID_FLAGS);
        0
    };
    Ok(ApiExit::Return(result))
}

pub(crate) fn multi_byte_to_wide(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code_page = call.arg_u32(emu, 0)?;
    let flags = call.arg_u32(emu, 1)?;
    let source = call.arg(emu, 2)?;
    let length = call.arg_i32(emu, 3)?;
    let output = call.arg(emu, 4)?;
    let capacity = call.arg_i32(emu, 5)?;
    log_api!(
        emu,
        "code_page={code_page} flags={flags:#x} source={source:#x} length={length} output={output:#x} capacity={capacity}"
    );
    let result = (|| {
        if source == 0
            || length == 0
            || length < -1
            || capacity < 0
            || capacity > 0 && (output == 0 || output == source)
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !matches!(
            code_page,
            CP_ACP | CP_THREAD_ACP | CP_WINDOWS_1252 | CP_OEMCP | CP_IBM437
        ) && u64::from(code_page) != CP_UTF8
        {
            return Ok(None);
        }
        if u64::from(code_page) == CP_UTF8 {
            if flags & !MB_ERR_INVALID_CHARS != 0 {
                return Err(ERROR_INVALID_FLAGS);
            }
        } else if flags & !(MB_PRECOMPOSED | MB_ERR_INVALID_CHARS) != 0 {
            return Ok(None);
        }
        let bytes = if length == -1 {
            let mut bytes =
                strings::string_bytes(emu, source, false, None).ok_or(ERROR_NOACCESS)?;
            bytes.push(0);
            bytes
        } else {
            if length as u64 > emu.maps.max_alloc_size {
                return Err(ERROR_NOT_ENOUGH_MEMORY);
            }
            read_guest_bytes(emu, source, length as usize).ok_or(ERROR_NOACCESS)?
        };
        let units: Vec<u16> = if u64::from(code_page) == CP_UTF8 {
            if flags == MB_ERR_INVALID_CHARS {
                from_utf8(&bytes)
                    .map_err(|_| ERROR_NO_UNICODE_TRANSLATION)?
                    .encode_utf16()
                    .collect()
            } else {
                String::from_utf8_lossy(&bytes).encode_utf16().collect()
            }
        } else {
            let encoding = if matches!(code_page, CP_OEMCP | CP_IBM437) {
                Encoding::Oem
            } else {
                Encoding::Ansi
            };
            bytes.into_iter().map(|b| encoding.decode_byte(b)).collect()
        };
        let n = units.len() as u64;
        if capacity == 0 {
            return Ok(Some(n));
        }
        if (capacity as u64) < n {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        let bytes = Encoding::Wide.encode(&units);
        if !emu.maps.validate_write_range(output, bytes.len() as u64)
            || !emu.maps.write_bytes(output, &bytes)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(Some(n))
    })();
    let value = match result {
        Ok(Some(n)) => n,
        Ok(None) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    Ok(ApiExit::Return(value))
}

fn code_page_information(emu: &mut Emu, call: WindowsAbi, query: bool) -> ApiResult {
    let page = call.arg_u32(emu, 0)?;

    let output = if query { call.arg(emu, 1)? } else { 0 };
    let mut info = CpInfo::default();
    let supported = match page {
        CP_ACP | CP_THREAD_ACP | CP_MACCP | CP_OEMCP => query,
        CP_IBM437 | CP_WINDOWS_1252 => true,
        CP_SHIFT_JIS | CP_GBK | CP_KOREAN | CP_BIG5 | CP_JOHAB => {
            let ranges: &[u8] = match page {
                CP_SHIFT_JIS => &[0x81, 0x9f, 0xe0, 0xfc],
                CP_JOHAB => &[0x84, 0xd3, 0xd8, 0xde, 0xe0, 0xf9],
                _ => &[0x81, 0xfe],
            };
            info.max_char_size = 2;
            info.lead_byte[..ranges.len()].copy_from_slice(ranges);
            true
        }
        n if u64::from(n) == CP_UTF8 => {
            info.max_char_size = 4;
            true
        }
        n if u64::from(n) == CP_UTF7 => {
            info.max_char_size = 5;
            true
        }
        _ => false,
    };
    let mut success = supported;
    if query {
        if !supported || output == 0 {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            success = false;
        } else if info.save(output, &mut emu.maps).is_err() {
            emu.set_last_error(ERROR_NOACCESS);
            success = false;
        }
    }
    log_api!(emu, "code_page={page} supported={supported}");
    Ok(ApiExit::Return(u64::from(success)))
}

pub(crate) fn thread_locale(emu: &mut Emu, call: WindowsAbi, get: bool) -> ApiResult {
    if get {
        log_api!(emu, "locale={EN_US_LOCALE:#x}");
        return Ok(ApiExit::Return(u64::from(EN_US_LOCALE)));
    }
    let locale = call.arg_u32(emu, 0)?;
    log_api!(emu, "locale={locale:#x}");
    if locale != EN_US_LOCALE
        && u64::from(locale) != LOCALE_USER_DEFAULT
        && u64::from(locale) != LOCALE_SYSTEM_DEFAULT
    {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(1))
}

windows_exports! {
    Kernel32, SYSTEM, {
        GetCPInfo => code_page_information(true),
        IsValidCodePage => code_page_information(false),
        GetStringTypeA => get_character_types(false, 1),
        GetStringTypeW => get_character_types(true, 0),
        GetStringTypeExA => get_character_types(false, 1),
        GetStringTypeExW => get_character_types(true, 1),
        CompareStringA => compare_strings(false, false),
        CompareStringW => compare_strings(true, false),
        CompareStringOrdinal => compare_strings(true, true),
        GetSystemDefaultLCID => query_locale(LocaleQuery::DefaultId),
        GetUserDefaultLCID => query_locale(LocaleQuery::DefaultId),
        GetSystemDefaultUILanguage => query_locale(LocaleQuery::DefaultId),
        GetUserDefaultLangID => query_locale(LocaleQuery::DefaultId),
        GetUserDefaultUILanguage => query_locale(LocaleQuery::DefaultId),
        GetSystemDefaultLangID => query_locale(LocaleQuery::DefaultId),
        GetUserDefaultLocaleName => query_locale(LocaleQuery::DefaultName),
        GetSystemDefaultLocaleName => query_locale(LocaleQuery::DefaultName),
        LCIDToLocaleName => query_locale(LocaleQuery::FromId),
        LocaleNameToLCID => query_locale(LocaleQuery::FromName),
        IsValidLocale => valid_locale(),
        IsValidLocaleName => query_locale(LocaleQuery::Validate),
    }
}
