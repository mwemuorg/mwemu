use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt_stdio::scan;
use crate::winapi::common::ntdll;
use crate::winapi::libraries::msvcrt::strings::{StringOp, string_operation};

windows_exports! {
    Ntdll, EXPORTS, {
        stricmp => string_operation(StringOp::CompareFolded, false, 2),
        _stricmp => string_operation(StringOp::CompareFolded, false, 2),
        strlen => ntdll::byte_string(false),
        strcat => ntdll::byte_string(true),
        sscanf => scan::sscanf(),
    }
}
