use crate::winapi::catalog::windows_exports;
use crate::winapi::common::modules::native_module;

windows_exports! {
    Ntdll, EXPORTS, {
        LdrLoadDll => native_module(false),
        LdrLoadDll_gul => native_module(false),
        LdrGetDllHandleEx => native_module(true),
    }
}
