use crate::winapi::catalog::windows_exports;
use crate::winapi::common::files;

windows_exports! {
    Ntdll, EXPORTS, {
        NtCreateFile => files::open_native_file(false),
        NtOpenFile => files::open_native_file(true),
        NtQueryInformationFile => files::native_query_file(),
        NtReadFile => files::nt_transfer_file(false),
        NtWriteFile => files::nt_transfer_file(true),
        RtlDosPathNameToNtPathName_U => files::native_path(),
    } unsupported {
        "NtSetInformationFile",
    }
}
