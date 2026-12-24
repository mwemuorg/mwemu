use crate::winapi::catalog::windows_exports;
use crate::winapi::common::resources;
use crate::winapi::common::strings;
use crate::winapi::environment_store::Encoding;
use crate::winapi::libraries::user32::char_conversion;
use crate::winapi::libraries::user32::input_text;

windows_exports! {
    User32, EXPORTS, {
        CharLowerBuffW => input_text::change_case(true, false, true),
        CharLowerBuffA => input_text::change_case(false, false, true),
        CharUpperBuffW => input_text::change_case(true, true, true),
        CharUpperBuffA => input_text::change_case(false, true, true),
        CharLowerA => input_text::change_case(false, false, false),
        CharLowerW => input_text::change_case(true, false, false),
        CharToOemA => char_conversion::convert(Encoding::Ansi, Encoding::Oem, false),
        CharToOemBuffA => char_conversion::convert(Encoding::Ansi, Encoding::Oem, true),
        CharToOemBuffW => char_conversion::convert(Encoding::Wide, Encoding::Oem, true),
        CharToOemW => char_conversion::convert(Encoding::Wide, Encoding::Oem, false),
        CharUpperA => input_text::change_case(false, true, false),
        CharUpperW => input_text::change_case(true, true, false),
        OemToCharA => char_conversion::convert(Encoding::Oem, Encoding::Ansi, false),
        OemToCharBuffA => char_conversion::convert(Encoding::Oem, Encoding::Ansi, true),
        OemToCharBuffW => char_conversion::convert(Encoding::Oem, Encoding::Wide, true),
        OemToCharW => char_conversion::convert(Encoding::Oem, Encoding::Wide, false),
        ToAscii => input_text::keyboard_text(false, false),
        ToAsciiEx => input_text::keyboard_text(false, true),
        ToUnicode => input_text::keyboard_text(true, false),
        ToUnicodeEx => input_text::keyboard_text(true, true),
        wsprintfA => strings::wsprintf(false),
        wsprintfW => strings::wsprintf(true),
        wvsprintfA => strings::wvsprintf(false),
        wvsprintfW => strings::wvsprintf(true),
        LoadStringA => resources::load_string(false),
        LoadStringW => resources::load_string(true),
    } unsupported {
        "GetKBCodePage",
        "GetTabbedTextExtentA",
        "GetTabbedTextExtentW",
        "MBToWCSEx",
        "MBToWCSExt",
        "MB_GetString",
        "TabbedTextOutA",
        "TabbedTextOutW",
        "WCSToMBEx",
        "WINNLSEnableIME",
        "WINNLSGetEnableStatus",
        "WINNLSGetIMEHotkey",
    }
}
