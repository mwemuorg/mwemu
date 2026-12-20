use crate::api::windows::libraries::advapi32;
use crate::syscall::windows::syscall64::query_system_information;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::ntdll;
use crate::winapi::common::threads;
use crate::winapi::libraries::advapi32::access_mask;
use crate::winapi::libraries::advapi32::acl;
use crate::winapi::libraries::kernel32::file_time::nt_performance;

windows_exports! {
    Ntdll, EXPORTS, {
        NtManageHotPatch => ntdll::manage_hot_patch(),
        RtlMapGenericMask => advapi32::MapGenericMask(),
        RtlAreAllAccessesGranted => access_mask::granted(true),
        RtlAreAnyAccessesGranted => access_mask::granted(false),
        NtGetContextThread => threads::nt_get_context_thread(),
        RtlExitUserThread => threads::exit_thread(),
        NtGetTickCount => ntdll::native_tick(),
        NtQueryPerformanceCounter => nt_performance(),
        RtlGetVersion => ntdll::version_info(true, true),
        RtlExitUserProcess => threads::terminate_process(),
        RtlSetUnhandledExceptionFilter => ntdll::set_exception_filter(),
        NtTerminateThread => threads::nt_terminate_thread(),
        RtlRestoreLastWin32Error => ntdll::restore_last_error(),
        RestoreLastError => ntdll::restore_last_error(),
        RtlEncodePointer => ntdll::pointer_round_trip(),
        RtlDecodePointer => ntdll::pointer_round_trip(),
        RtlVectoredExceptionHandler => threads::vectored(true),
        RtlCreateAcl => acl::create_api(acl::ReturnType::NtStatus),
        RtlQueryInformationAcl => acl::query_api(acl::ReturnType::NtStatus),
        RtlGetAce => acl::ace_api(acl::ReturnType::NtStatus),
        NtQuerySystemInformation => query_system_information(),
        RtlDecompressBuffer => ntdll::RtlDecompressBuffer(),
        VerSetConditionMask => ntdll::version_condition_mask(),
    }
}
