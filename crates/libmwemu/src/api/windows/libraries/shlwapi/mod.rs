use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::files;
use crate::winapi::common::process::is_wow64;
use crate::winapi::common::shell_strings;
use crate::winapi::common::shell_strings::Search;
use crate::winapi::environment_store::Encoding;
use crate::winapi::libraries::msvcrt::strings::compare_canonical;
use crate::windows::constants::shell::OS_WOW6432;

mod path_find_suffix_array;
mod path_is_content_type;

windows_exports! {
    Shlwapi, EXPORTS, {
        IsOS => is_os(),
        StrToIntA => to_int(Encoding::Ansi),
        StrToIntW => to_int(Encoding::Wide),
        StrChrA => shell_strings::search(Encoding::Ansi, false, Search::Character),
        StrChrW => shell_strings::search(Encoding::Wide, false, Search::Character),
        StrChrIA => shell_strings::search(Encoding::Ansi, true, Search::Character),
        StrChrIW => shell_strings::search(Encoding::Wide, true, Search::Character),
        StrStrA => shell_strings::search(Encoding::Ansi, false, Search::Substring),
        StrStrW => shell_strings::search(Encoding::Wide, false, Search::Substring),
        StrStrIA => shell_strings::search(Encoding::Ansi, true, Search::Substring),
        StrStrIW => shell_strings::search(Encoding::Wide, true, Search::Substring),
        StrPBrkA => shell_strings::search(Encoding::Ansi, false, Search::AnyOf),
        StrPBrkW => shell_strings::search(Encoding::Wide, false, Search::AnyOf),
        StrSpnA => shell_strings::search(Encoding::Ansi, false, Search::Span),
        StrSpnW => shell_strings::search(Encoding::Wide, false, Search::Span),
        StrCSpnA => shell_strings::search(Encoding::Ansi, false, Search::ComplementSpan),
        StrCSpnW => shell_strings::search(Encoding::Wide, false, Search::ComplementSpan),
        StrCSpnIA => shell_strings::search(Encoding::Ansi, true, Search::ComplementSpan),
        StrCSpnIW => shell_strings::search(Encoding::Wide, true, Search::ComplementSpan),
        StrRChrA => shell_strings::reverse_search(Encoding::Ansi, false, Search::Character),
        StrRChrW => shell_strings::reverse_search(Encoding::Wide, false, Search::Character),
        StrRChrIA => shell_strings::reverse_search(Encoding::Ansi, true, Search::Character),
        StrRChrIW => shell_strings::reverse_search(Encoding::Wide, true, Search::Character),
        StrRStrIA => shell_strings::reverse_search(Encoding::Ansi, true, Search::Substring),
        StrRStrIW => shell_strings::reverse_search(Encoding::Wide, true, Search::Substring),
        StrCmpCA => compare_canonical(1),
        StrCmpCW => compare_canonical(2),
        StrCmpNA => shell_strings::compare_bounded(Encoding::Ansi, false),
        StrCmpNW => shell_strings::compare_bounded(Encoding::Wide, false),
        StrCmpNIA => shell_strings::compare_bounded(Encoding::Ansi, true),
        StrCmpNIW => shell_strings::compare_bounded(Encoding::Wide, true),
        StrTrimA => shell_strings::trim(false),
        StrTrimW => shell_strings::trim(true),
        PathIsContentTypeA => path_is_content_type::invoke(false),
        PathIsContentTypeW => path_is_content_type::invoke(true),
        PathFindSuffixArrayW => path_find_suffix_array::invoke(true),
        PathFindSuffixArrayA => path_find_suffix_array::invoke(false),
        PathFileExistsA => files::query_attributes(false, files::FileQuery::Exists),
        PathFileExistsW => files::query_attributes(true, files::FileQuery::Exists),
    }
}

fn is_os(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let feature = call.arg_u32(emu, 0)?;
    log_api!(emu, "feature={feature}");
    match feature {
        OS_WOW6432 => Ok(ApiExit::Return(is_wow64(emu) as u64)),
        _ => Ok(ApiExit::Unsupported),
    }
}

fn to_int(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let Ok(units) = encoding.read(emu, source) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let (negative, digits) = match units.strip_prefix(&[b'-' as u16]) {
        Some(rest) => (true, rest),
        None => (false, units.as_slice()),
    };
    let mut value = 0u32;
    for &unit in digits {
        if !(b'0' as u16..=b'9' as u16).contains(&unit) {
            break;
        }
        value = value
            .wrapping_mul(10)
            .wrapping_add((unit - b'0' as u16) as u32);
    }
    if negative {
        value = value.wrapping_neg();
    }
    log_api!(emu, "source={source:#x} value={}", value as i32);
    Ok(ApiExit::Return(value as u64))
}
