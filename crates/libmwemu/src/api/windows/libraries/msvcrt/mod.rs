use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt::{self, Runtime};

pub mod io;
pub mod math;
pub mod runtime;
pub mod strings;

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        _wrename => io::rename(Runtime::from(library)),
        strftime => runtime::strftime(Runtime::from(library)),
        mbstowcs => strings::convert(false, Runtime::from(library), true),
        _mbstowcs_l => strings::convert(true, Runtime::from(library), true),
        wcstombs => strings::convert(false, Runtime::from(library), false),
        _wcstombs_l => strings::convert(true, Runtime::from(library), false),
        clock => runtime::clock(),
        time => runtime::time_for_crt(Runtime::from(library)),
        _time32 => runtime::seconds(true),
        _time64 => runtime::seconds(false),
        abort => runtime::abort(),
    }
}

windows_exports! {
    Msvcrt, LEGACY, {
        DestroyTypeInfo as "??1type_info@@UAE@XZ" => runtime::__1type_info__UAE_XZ(),
        CopyException as "??0exception@@QAE@ABV0@@Z" => runtime::__0exception__QAE_ABV0__Z(),
        OperatorNew32 as "??2@YAPAXI@Z" => crt::malloc() trace("size", true),
        OperatorNew64 as "??2@YAPEAX_K@Z" => crt::malloc() trace("size", true),
        OperatorDelete32 as "??3@YAXPAX@Z" => crt::free() trace("address", false),
        OperatorDelete64 as "??3@YAXPEAX@Z" => crt::free() trace("address", false),
        system => runtime::system(),
        _amsg_exit => runtime::_amsg_exit(),
        _putch => io::putch(),
        StrCmpCA => strings::compare_canonical(1),
        str => strings::str(),
    }
}

windows_exports! {
    Msvcrt, X86, {
        _EH_prolog => runtime::eh_prolog(),
    }
}

windows_exports! {
    Msvcrt, X87, {
        _ftol => crt::float_to_integer(),
        _ftol2 => crt::float_to_integer(),
        _ftol2_sse => crt::float_to_integer(),
    }
}
