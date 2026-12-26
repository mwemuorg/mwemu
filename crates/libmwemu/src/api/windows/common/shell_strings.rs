use std::cmp::{Ordering, Reverse};

use crc32fast::Hasher;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{
    pointer_size, read_guest_bytes, writable_pointer, write_pointer,
};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::nls::*;

fn folded(unit: u16, ignore_case: bool) -> u16 {
    if !ignore_case {
        return unit;
    }
    char::from_u32(u32::from(unit))
        .and_then(|ch| {
            let mut lower = ch.to_lowercase();
            let first = lower.next()?;
            (lower.next().is_none()).then_some(first)
        })
        .and_then(|ch| u16::try_from(u32::from(ch)).ok())
        .unwrap_or(unit)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortMode {
    Ordinal,
    Word,
    String,
}

fn supported_sort_unit(unit: u16) -> bool {
    matches!(unit, 0 | 9..=13 | 32..=126)
}

fn primary_weight(byte: u8) -> u8 {
    // en-US assigns primary weights to punctuation before digits and letters.
    const SYMBOLS: &[u8] = b"'- \t\n\x0b\x0c\r!\"#$%&()*,./:;?@[\\]^_`{|}~+<=>";
    if byte.is_ascii_alphanumeric() {
        byte.to_ascii_lowercase()
    } else {
        SYMBOLS
            .iter()
            .position(|&symbol| symbol == byte)
            .unwrap_or(SYMBOLS.len()) as u8
    }
}

pub(crate) fn compare_units(
    left: &[u16],
    right: &[u16],
    mode: SortMode,
    ignore_case: bool,
) -> Option<Ordering> {
    if left == right {
        return Some(Ordering::Equal);
    }
    if mode == SortMode::Ordinal {
        if !ignore_case {
            return Some(left.cmp(right));
        }
        if left.iter().chain(right).any(|&unit| unit > 0x7f) {
            return None;
        }
        let upper = |&unit: &u16| (unit as u8).to_ascii_uppercase();
        return Some(left.iter().map(upper).cmp(right.iter().map(upper)));
    }

    if !left.iter().chain(right).copied().all(supported_sort_unit) {
        return None;
    }
    let units = |&unit: &u16| (unit != 0).then_some(unit as u8);
    let deferred = |byte: u8| mode == SortMode::Word && matches!(byte, b'-' | b'\'');
    let primary = |&byte: &u8| !deferred(byte);
    let a = left.iter().filter_map(units);
    let b = right.iter().filter_map(units);
    let first = a.clone().filter(primary);
    let second = b.clone().filter(primary);
    let mut order = first
        .clone()
        .map(primary_weight)
        .cmp(second.clone().map(primary_weight));
    if order.is_eq() && !ignore_case {
        let upper = |byte: u8| byte.is_ascii_uppercase();
        order = first.map(upper).cmp(second.map(upper));
    }
    if order.is_eq() && mode == SortMode::Word {
        // Word sort breaks ties with apostrophes and hyphens, later positions first.
        let position = |(index, byte)| deferred(byte).then_some((Reverse(index), byte));
        order = a
            .enumerate()
            .filter_map(position)
            .cmp(b.enumerate().filter_map(position));
    }
    Some(order)
}

fn bounded(emu: &Emu, address: u64, count: u32, codec: Encoding) -> Option<Vec<u16>> {
    let mut text = Vec::new();
    for index in 0..count {
        let offset = index as u64 * codec.width() as u64;
        if offset >= emu.maps.max_alloc_size {
            return None;
        }
        let at = address.checked_add(offset)?;
        let unit = if codec.width() == 1 {
            codec.decode_byte(emu.maps.read_byte(at)?)
        } else {
            emu.maps.read_word(at)?
        };
        if unit == 0 {
            break;
        }
        text.push(unit);
    }
    Some(text)
}

pub(crate) fn compare_bounded(
    emu: &mut Emu,
    call: WindowsAbi,
    codec: Encoding,
    ignore: bool,
) -> ApiResult {
    let [left, right, count] = call.args(emu)?;
    let count = count as i32;
    let order = u32::try_from(count).ok().and_then(|limit| {
        let first = bounded(emu, left, limit, codec)?;
        let second = bounded(emu, right, limit, codec)?;
        compare_units(&first, &second, SortMode::Word, ignore)
    });
    log_api!(
        emu,
        "left={left:#x} right={right:#x} count={count} order={order:?}"
    );
    let Some(order) = order else {
        return Ok(ApiExit::Unsupported);
    };
    Ok(ApiExit::Return(order as i32 as u32 as u64))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Search {
    Character,
    Substring,
    AnyOf,
    Span,
    ComplementSpan,
}

pub(crate) fn reverse_search(
    emu: &mut Emu,
    call: WindowsAbi,
    codec: Encoding,
    ignore: bool,
    kind: Search,
) -> ApiResult {
    let [base, end, match_value] = call.args(emu)?;
    let index = codec.read(emu, base).ok().and_then(|text| {
        let bound = if end == 0 {
            text.len()
        } else {
            usize::try_from(end.checked_sub(base)? / codec.width() as u64)
                .ok()?
                .min(text.len())
        };
        if kind == Search::Character {
            let unit = if codec.width() == 1 {
                codec.decode_byte(match_value as u8)
            } else {
                match_value as u16
            };
            return text[..bound]
                .iter()
                .rposition(|&ch| folded(ch, ignore) == folded(unit, ignore));
        }
        let needle = codec.read(emu, match_value).ok()?;
        if needle.is_empty() {
            return None;
        }
        text.windows(needle.len()).take(bound).rposition(|part| {
            part.iter()
                .zip(&needle)
                .all(|(&a, &b)| folded(a, ignore) == folded(b, ignore))
        })
    });
    let result = index
        .and_then(|offset| base.checked_add(offset as u64 * codec.width() as u64))
        .unwrap_or(0);
    log_api!(
        emu,
        "start={base:#x} end={end:#x} match_value={match_value:#x} result={result:#x}"
    );
    Ok(ApiExit::Return(result))
}

pub(crate) fn search(
    emu: &mut Emu,
    call: WindowsAbi,
    codec: Encoding,
    ignore: bool,
    kind: Search,
) -> ApiResult {
    let [base, argument] = call.args(emu)?;
    let index = codec.read(emu, base).ok().and_then(|text| {
        if kind == Search::Character {
            let unit = if codec.width() == 1 {
                codec.decode_byte(argument as u8)
            } else {
                argument as u16
            };
            return text
                .iter()
                .position(|&c| folded(c, ignore) == folded(unit, ignore));
        }
        let needle = codec.read(emu, argument).ok()?;
        match kind {
            Search::Substring => {
                if needle.is_empty() {
                    None
                } else {
                    text.windows(needle.len()).position(|part| {
                        part.iter()
                            .zip(&needle)
                            .all(|(&a, &b)| folded(a, ignore) == folded(b, ignore))
                    })
                }
            }
            Search::AnyOf => text.iter().position(|c| needle.contains(c)),
            Search::Span => Some(text.iter().take_while(|c| needle.contains(c)).count()),
            Search::ComplementSpan => Some(
                text.iter()
                    .take_while(|&&c| {
                        !needle
                            .iter()
                            .any(|&v| folded(v, ignore) == folded(c, ignore))
                    })
                    .count(),
            ),
            Search::Character => None,
        }
    });
    let result = if matches!(kind, Search::Span | Search::ComplementSpan) {
        index.unwrap_or(0) as u64
    } else {
        index
            .and_then(|i| base.checked_add((i * codec.width()) as u64))
            .unwrap_or(0)
    };
    log_api!(emu, "=> {result:#x}");
    Ok(ApiExit::Return(result))
}

pub(crate) fn trim(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [base, chars] = call.args(emu)?;
    let codec = Encoding::from_wide(wide);
    let changed = codec
        .read(emu, base)
        .ok()
        .zip(codec.read(emu, chars).ok())
        .is_some_and(|(text, set)| {
            let start = text
                .iter()
                .position(|c| !set.contains(c))
                .unwrap_or(text.len());
            let end = text
                .iter()
                .rposition(|c| !set.contains(c))
                .map_or(start, |i| i + 1);
            if start == 0 && end == text.len() {
                return false;
            }
            let bytes = codec.terminated(&text[start..end]);
            emu.maps.validate_write_range(base, bytes.len() as u64)
                && emu.maps.write_bytes(base, &bytes)
        });
    log_api!(emu, "changed={changed}");
    Ok(ApiExit::Return(u64::from(changed)))
}

pub(super) fn map_unit_case(unit: u16, upper: bool) -> u16 {
    let Some(ch) = char::from_u32(u32::from(unit)) else {
        return unit;
    };
    let mapped = if upper {
        let mut iter = ch.to_uppercase();
        iter.next().filter(|_| iter.next().is_none())
    } else {
        let mut iter = ch.to_lowercase();
        iter.next().filter(|_| iter.next().is_none())
    };
    mapped
        .and_then(|v| u16::try_from(u32::from(v)).ok())
        .unwrap_or(unit)
}

fn map_character_case(
    emu: &mut Emu,
    call: WindowsAbi,
    wide: bool,
    upper: bool,
    counted: bool,
) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let codec = Encoding::from_wide(wide);

    let capacity = if counted {
        Some(call.arg_u32(emu, 1)?)
    } else {
        None
    };
    let result = (|| {
        if !counted && ptr <= u16::MAX as u64 {
            let unit = if wide {
                ptr as u16
            } else {
                codec.decode_byte(ptr as u8)
            };
            let mapped = map_unit_case(unit, upper);
            return Some(if wide {
                u64::from(mapped)
            } else {
                u64::from(*codec.encode(&[mapped]).first()?)
            });
        }
        let units = if let Some(count) = capacity {
            let len = (count as usize).checked_mul(codec.width())?;
            if len as u64 > emu.maps.max_alloc_size || (count != 0 && ptr == 0) {
                return None;
            }
            let bytes = read_guest_bytes(emu, ptr, len)?;
            if wide {
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect()
            } else {
                bytes.into_iter().map(|b| codec.decode_byte(b)).collect()
            }
        } else {
            codec.read(emu, ptr).ok()?
        };
        let mut bytes = Vec::with_capacity(units.len() * codec.width());
        for u in &units {
            let value = map_unit_case(*u, upper);
            // One input unit occupies one output unit, including unpaired surrogates.
            if wide {
                bytes.extend(value.to_le_bytes());
            } else {
                bytes.extend(codec.encode(&[value]));
            }
        }
        if !bytes.is_empty()
            && (!emu.maps.validate_write_range(ptr, bytes.len() as u64)
                || !emu.maps.write_bytes(ptr, &bytes))
        {
            return None;
        }
        Some(if counted { units.len() as u64 } else { ptr })
    })();
    log_api!(emu, "buffer={ptr:#x}");
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

fn wide_slice(emu: &Emu, ptr: u64, length: i32) -> Result<Vec<u16>, u64> {
    if ptr == 0 || length < -1 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if length == -1 {
        return Encoding::Wide.read(emu, ptr);
    }
    let bytes = (length as usize)
        .checked_mul(size_of::<u16>())
        .ok_or(ERROR_INVALID_PARAMETER)?;
    if bytes as u64 > emu.maps.max_alloc_size {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let raw = read_guest_bytes(emu, ptr, bytes).ok_or(ERROR_NOACCESS)?;
    Ok(raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect())
}

pub(crate) fn find_ordinal(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    let ptr = call.arg(emu, 1)?;
    let count = call.arg_i32(emu, 2)?;
    let needle = call.arg(emu, 3)?;
    let len = call.arg_i32(emu, 4)?;
    let ignore = call.arg_u32(emu, 5)? != 0;
    let result = (|| {
        if !matches!(
            flags,
            0 | FIND_FROMSTART | FIND_FROMEND | FIND_STARTSWITH | FIND_ENDSWITH
        ) {
            return Err(ERROR_INVALID_FLAGS);
        }
        let text = wide_slice(emu, ptr, count)?;
        let needle = wide_slice(emu, needle, len)?;
        let matches = |window: &[u16]| {
            window.iter().zip(&needle).all(|(&a, &b)| {
                if ignore {
                    map_unit_case(a, true) == map_unit_case(b, true)
                } else {
                    a == b
                }
            })
        };
        if needle.len() > text.len() {
            return Ok(None);
        }
        let last = text.len() - needle.len();
        if needle.is_empty() {
            return Ok(Some(if matches!(flags, FIND_FROMEND | FIND_ENDSWITH) {
                last
            } else {
                0
            }));
        }
        let mut windows = text.windows(needle.len());
        Ok(match flags {
            FIND_STARTSWITH => matches(&text[..needle.len()]).then_some(0),
            FIND_ENDSWITH => matches(&text[last..]).then_some(last),
            FIND_FROMEND => windows.rposition(matches),
            _ => windows.position(matches),
        })
    })();
    let value = match result {
        Ok(found) => {
            emu.set_last_error(ERROR_SUCCESS);
            found.map_or(u32::MAX, |i| i as u32)
        }
        Err(error) => {
            emu.set_last_error(error);
            u32::MAX
        }
    };
    log_api!(emu, "=> {value:#x}");
    Ok(ApiExit::Return(u64::from(value)))
}

// The guest profile has stable locale IDs. Use those as opaque sort tokens
// so the caller can reuse one without allocating a host object.
fn sort_token(emu: &Emu, name: u64) -> Option<u64> {
    if name == 0 {
        return Some(EN_US_LOCALE as u64);
    }
    let text = Encoding::Wide.read(emu, name).ok()?;
    if text.is_empty() {
        Some(LOCALE_INVARIANT)
    } else {
        String::from_utf16_lossy(&text)
            .eq_ignore_ascii_case("en-US")
            .then_some(EN_US_LOCALE as u64)
    }
}

fn query_sort_handle(emu: &mut Emu, locale: u64, dest: u64, capacity: i32) -> ApiResult {
    if dest == 0 || capacity != pointer_size(emu) as i32 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let Some(token) = sort_token(emu, locale) else {
        return Ok(ApiExit::Unsupported);
    };
    if !writable_pointer(emu, dest) || !write_pointer(emu, dest, token) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(token))
}

// Hash the same ASCII weights as compare_units. The value is local to
// this guest collation model and can differ from a host NLS version.
fn sort_hash(text: &[u16], ignore_case: bool) -> Option<u32> {
    let mut hasher = Hasher::new();
    for &unit in text {
        if unit == 0 {
            continue;
        }
        if !supported_sort_unit(unit) {
            return None;
        }
        let byte = unit as u8;
        let case = !ignore_case && byte.is_ascii_uppercase();
        hasher.update(&[primary_weight(byte), u8::from(case)]);
    }
    hasher.update(&[0]);
    Some(hasher.finalize())
}

fn write_sort_hash(emu: &mut Emu, dest: u64, text: &[u16], flags: u32) -> Result<Option<u64>, u64> {
    let Some(hash) = sort_hash(text, flags & NORM_IGNORECASE != 0) else {
        return Ok(None);
    };
    if !emu.maps.validate_write_range(dest, size_of::<u32>() as u64)
        || !emu.maps.write_dword(dest, hash)
    {
        return Err(ERROR_NOACCESS);
    }
    Ok(Some(hash as u64))
}

fn map_locale_string(emu: &mut Emu, call: WindowsAbi, wide: bool, ex: bool) -> ApiResult {
    let [locale, flags, src, count, dest, capacity] = call.args(emu)?;
    let flags = flags as u32;
    let count = count as i32;
    let capacity = capacity as i32;
    log_api!(
        emu,
        "locale={locale:#x} flags={flags:#x} source={src:#x} length={count} output={dest:#x} capacity={capacity}"
    );

    let supported = if ex {
        let version = call.arg(emu, 6)?;
        let reserved = call.arg(emu, 7)?;
        let sort = call.arg(emu, 8)?;
        if version != 0 || reserved != 0 {
            return Ok(ApiExit::Unsupported);
        }
        if flags & LCMAP_SORTHANDLE != 0 {
            if flags != LCMAP_SORTHANDLE || src != 0 || count != 0 || sort != 0 {
                emu.set_last_error(ERROR_INVALID_PARAMETER);
                return Ok(ApiExit::Return(0));
            }
            return query_sort_handle(emu, locale, dest, capacity);
        }
        if sort == 0 {
            sort_token(emu, locale).is_some()
        } else if locale == 0 && [LOCALE_INVARIANT, EN_US_LOCALE as u64].contains(&sort) {
            true
        } else {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            return Ok(ApiExit::Return(0));
        }
    } else {
        [
            0,
            LOCALE_INVARIANT,
            LOCALE_USER_DEFAULT,
            LOCALE_SYSTEM_DEFAULT,
            u64::from(EN_US_LOCALE),
        ]
        .contains(&locale)
    };
    // The guest en-US profile uses the same case pairs for both modes.
    let casing = flags & !LCMAP_LINGUISTIC_CASING;
    let hashing = ex && flags & !(NORM_IGNORECASE | SORT_STRINGSORT) == LCMAP_HASH;
    if !supported || (!hashing && !matches!(casing, LCMAP_UPPERCASE | LCMAP_LOWERCASE)) {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if count == 0 || capacity < 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if hashing && (dest == 0 || capacity != size_of::<u32>() as i32) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let mut text = source_units(emu, src, count.max(-1), wide)?;
        if hashing {
            return write_sort_hash(emu, dest, &text, flags);
        }
        if count < 0 {
            text.push(0);
        }
        let upper = casing == LCMAP_UPPERCASE;
        for unit in &mut text {
            if *unit > u8::MAX as u16 && !WINDOWS_1252_HIGH.contains(unit) {
                return Ok(None);
            }
            // Windows preserves the micro sign. In CP1252, uppercase Ƒ maps back to ƒ.
            if *unit != 'µ' as u16 && (wide || *unit != 'ƒ' as u16) {
                *unit = map_unit_case(*unit, upper);
            }
        }
        let required = text.len() as u64;
        if capacity == 0 {
            return Ok(Some(required));
        }
        if (capacity as u64) < required {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        let encoding = if wide { Encoding::Wide } else { Encoding::Ansi };
        let bytes = encoding.encode(&text);
        if dest == 0
            || !emu.maps.validate_write_range(dest, bytes.len() as u64)
            || !emu.maps.write_bytes(dest, &bytes)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(Some(required))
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

pub(crate) fn source_units(emu: &Emu, ptr: u64, count: i32, wide: bool) -> Result<Vec<u16>, u64> {
    if ptr == 0 || count < -1 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if wide {
        return wide_slice(emu, ptr, count);
    }
    if count < 0 {
        return Encoding::Ansi.read(emu, ptr);
    }
    if count as u64 > emu.maps.max_alloc_size {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let bytes = read_guest_bytes(emu, ptr, count as usize).ok_or(ERROR_NOACCESS)?;
    Ok(bytes
        .iter()
        .map(|&b| Encoding::Ansi.decode_byte(b))
        .collect())
}

windows_exports! {
    Kernel32, SYSTEM, {
        LCMapStringEx => map_locale_string(true, true),
        LCMapStringA => map_locale_string(false, false),
        LCMapStringW => map_locale_string(true, false),
    }
}

windows_exports! {
    Kernel32, BASE_ONLY, {
        StrRChrA => reverse_search(Encoding::Ansi, false, Search::Character),
        StrRChrW => reverse_search(Encoding::Wide, false, Search::Character),
        StrRChrIA => reverse_search(Encoding::Ansi, true, Search::Character),
        StrRChrIW => reverse_search(Encoding::Wide, true, Search::Character),
        StrRStrIA => reverse_search(Encoding::Ansi, true, Search::Substring),
        StrRStrIW => reverse_search(Encoding::Wide, true, Search::Substring),
        StrCmpNA => compare_bounded(Encoding::Ansi, false),
        StrCmpNW => compare_bounded(Encoding::Wide, false),
        StrCmpNIA => compare_bounded(Encoding::Ansi, true),
        StrCmpNIW => compare_bounded(Encoding::Wide, true),
        StrChrA => search(Encoding::Ansi, false, Search::Character),
        StrChrW => search(Encoding::Wide, false, Search::Character),
        StrChrIA => search(Encoding::Ansi, true, Search::Character),
        StrChrIW => search(Encoding::Wide, true, Search::Character),
        StrStrA => search(Encoding::Ansi, false, Search::Substring),
        StrStrW => search(Encoding::Wide, false, Search::Substring),
        StrStrIA => search(Encoding::Ansi, true, Search::Substring),
        StrStrIW => search(Encoding::Wide, true, Search::Substring),
        StrPBrkA => search(Encoding::Ansi, false, Search::AnyOf),
        StrPBrkW => search(Encoding::Wide, false, Search::AnyOf),
        StrSpnA => search(Encoding::Ansi, false, Search::Span),
        StrSpnW => search(Encoding::Wide, false, Search::Span),
        StrCSpnA => search(Encoding::Ansi, false, Search::ComplementSpan),
        StrCSpnW => search(Encoding::Wide, false, Search::ComplementSpan),
        StrCSpnIA => search(Encoding::Ansi, true, Search::ComplementSpan),
        StrCSpnIW => search(Encoding::Wide, true, Search::ComplementSpan),
        StrTrimA => trim(false),
        StrTrimW => trim(true),
        CharLowerA => map_character_case(false, false, false),
        CharLowerW => map_character_case(true, false, false),
        CharLowerBuffA => map_character_case(false, false, true),
        CharLowerBuffW => map_character_case(true, false, true),
        CharUpperA => map_character_case(false, true, false),
        CharUpperW => map_character_case(true, true, false),
        CharUpperBuffA => map_character_case(false, true, true),
        CharUpperBuffW => map_character_case(true, true, true),
    }
}
