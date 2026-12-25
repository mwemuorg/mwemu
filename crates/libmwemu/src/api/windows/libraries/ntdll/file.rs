use crate::winapi::catalog::windows_exports;
use crate::winapi::common::files;

windows_exports! {
    Ntdll, EXPORTS, {
        NtCreateFile => files::open_native_file(false),
        NtOpenFile => files::open_native_file(true),
        NtQueryAttributesFile => files::native_query_attributes(),
        NtQueryDirectoryFile => files::native_query_directory(false),
        NtQueryDirectoryFileEx => files::native_query_directory(true),
        NtQueryInformationFile => files::native_query_file(),
        NtReadFile => files::nt_transfer_file(false),
        NtWriteFile => files::nt_transfer_file(true),
        RtlDosPathNameToNtPathName_U => files::native_path(),
        NtSetInformationFile => files::native_set_file(),
    }
}
