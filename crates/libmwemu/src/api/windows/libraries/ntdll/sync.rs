use crate::winapi::catalog::windows_exports;
use crate::winapi::common::critical_section;
use crate::winapi::common::ntdll::RtlInitializeSListHead;
use crate::winapi::common::threads;

windows_exports! {
    Ntdll, EXPORTS, {
        RtlInitializeCriticalSection => critical_section::section(critical_section::Action::Initialize, true),
        RtlInitializeCriticalSectionAndSpinCount => critical_section::section(critical_section::Action::InitializeSpin, true),
        RtlInitializeCriticalSectionEx => critical_section::section(critical_section::Action::InitializeEx, true),
        RtlEnterCriticalSection => critical_section::section(critical_section::Action::Enter, true),
        EnterCriticalSection => critical_section::section(critical_section::Action::Enter, false),
        RtlLeaveCriticalSection => critical_section::section(critical_section::Action::Leave, true),
        LeaveCriticalSection => critical_section::section(critical_section::Action::Leave, false),
        RtlDeleteCriticalSection => critical_section::section(critical_section::Action::Delete, true),
        DeleteCriticalSection => critical_section::section(critical_section::Action::Delete, false),
        RtlAddVectoredExceptionHandler => threads::vectored(true),
        RtlRemoveVectoredExceptionHandler => threads::vectored(false),
        RtlTlsAlloc => threads::allocate_native_tls(),
        RtlTlsFree => threads::tls_operation(threads::TlsAction::Free, true),
        RtlTlsGetValue => threads::tls_operation(threads::TlsAction::Get, false),
        RtlTlsSetValue => threads::tls_operation(threads::TlsAction::Set, true),
        RtlInitializeSListHead => self::RtlInitializeSListHead(),
    } unsupported {
        "RtlQueueWorkItem",
    }
}
