use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{modules::native_module, object_manager};

windows_exports! {
    Ntdll, EXPORTS, {
        NtOpenDirectoryObject => object_manager::open(false),
        NtOpenSymbolicLinkObject => object_manager::open(true),
        NtQuerySymbolicLinkObject => object_manager::query_link(),
        LdrLoadDll => native_module(false),
        LdrLoadDll_gul => native_module(false),
        LdrGetDllHandleEx => native_module(true),
    }
}
