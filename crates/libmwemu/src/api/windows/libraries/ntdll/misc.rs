use crate::exception::handlers::Vectored;
use crate::syscall::windows::ntapi::system::query_system_information;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::nt_status;
use crate::winapi::common::ntdll;
use crate::winapi::common::security::{access_mask, acl};
use crate::winapi::common::threads;
use crate::winapi::libraries::kernel32::file_time::{nt_performance, win_performance};

windows_exports! {
    Ntdll, EXPORTS, {
        NtManageHotPatch => ntdll::manage_hot_patch(),
        RtlMapGenericMask => access_mask::map_generic_mask(),
        RtlAreAllAccessesGranted => access_mask::granted(true),
        RtlAreAnyAccessesGranted => access_mask::granted(false),
        NtGetContextThread => threads::nt_get_context_thread(),
        RtlExitUserThread => threads::exit_thread(),
        NtGetTickCount => ntdll::native_tick(),
        RtlDllShutdownInProgress => ntdll::dll_shutdown_in_progress(),
        RtlRandom => ntdll::random(false),
        RtlRandomEx => ntdll::random(false),
        RtlUniform => ntdll::random(true),
        NtQueryPerformanceCounter => nt_performance(),
        RtlQueryPerformanceCounter => win_performance(false),
        RtlNtStatusToDosError => nt_status::to_win32(),
        RtlNtStatusToDosErrorNoTeb => nt_status::to_win32_no_teb(),
        RtlGetLastNtStatus => nt_status::last_status(),
        RtlGetVersion => ntdll::version_info(true, true),
        RtlExitUserProcess => threads::terminate_process(),
        RtlSetUnhandledExceptionFilter => ntdll::set_exception_filter(),
        NtTerminateThread => threads::nt_terminate_thread(),
        RtlRestoreLastWin32Error => ntdll::restore_last_error(),
        RestoreLastError => ntdll::restore_last_error(),
        RtlEncodePointer => ntdll::pointer_round_trip(),
        RtlDecodePointer => ntdll::pointer_round_trip(),
        RtlVectoredExceptionHandler => threads::add_vectored(Vectored::Exception),
        RtlCreateAcl => acl::initialize_acl(acl::ReturnType::NtStatus),
        RtlQueryInformationAcl => acl::query_acl_information(acl::ReturnType::NtStatus),
        RtlGetAce => acl::get_ace_by_index(acl::ReturnType::NtStatus),
        NtQuerySystemInformation => query_system_information(),
        RtlDecompressBuffer => ntdll::RtlDecompressBuffer(),
        VerSetConditionMask => ntdll::version_condition_mask(),
    }
}
