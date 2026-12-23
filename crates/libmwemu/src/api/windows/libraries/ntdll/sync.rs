use crate::exception::handlers::Vectored;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::critical_section;
use crate::winapi::common::slist;
use crate::winapi::common::threads;
use crate::winapi::common::wait;
use crate::winapi::libraries::kernel32::sync::{LockAction, pointer_lock};

windows_exports! {
    Ntdll, EXPORTS, {
        RtlAcquireSRWLockExclusive => pointer_lock(LockAction::AcquireExclusive),
        RtlAcquireSRWLockShared => pointer_lock(LockAction::AcquireShared),
        RtlInitializeSRWLock => pointer_lock(LockAction::Initialize),
        RtlReleaseSRWLockExclusive => pointer_lock(LockAction::ReleaseExclusive),
        RtlReleaseSRWLockShared => pointer_lock(LockAction::ReleaseShared),
        RtlTryAcquireSRWLockExclusive => pointer_lock(LockAction::TryExclusive),
        RtlTryAcquireSRWLockShared => pointer_lock(LockAction::TryShared),
        RtlInitializeConditionVariable => pointer_lock(LockAction::Initialize),
        RtlWakeAddressSingle => wait::address_wait(wait::AddressAction::WakeOne),
        RtlWakeAddressAll => wait::address_wait(wait::AddressAction::WakeAll),
        RtlWakeConditionVariable => pointer_lock(LockAction::Wake),
        RtlWakeAllConditionVariable => pointer_lock(LockAction::WakeAll),
        RtlInitializeCriticalSection => critical_section::section(critical_section::Action::Initialize, true),
        RtlInitializeCriticalSectionAndSpinCount => critical_section::section(critical_section::Action::InitializeSpin, true),
        RtlInitializeCriticalSectionEx => critical_section::section(critical_section::Action::InitializeEx, true),
        RtlEnterCriticalSection => critical_section::section(critical_section::Action::Enter, true),
        EnterCriticalSection => critical_section::section(critical_section::Action::Enter, false),
        RtlLeaveCriticalSection => critical_section::section(critical_section::Action::Leave, true),
        LeaveCriticalSection => critical_section::section(critical_section::Action::Leave, false),
        RtlDeleteCriticalSection => critical_section::section(critical_section::Action::Delete, true),
        DeleteCriticalSection => critical_section::section(critical_section::Action::Delete, false),
        RtlAddVectoredExceptionHandler => threads::add_vectored(Vectored::Exception),
        RtlAddVectoredContinueHandler => threads::add_vectored(Vectored::Continue),
        RtlRemoveVectoredExceptionHandler => threads::remove_vectored(Vectored::Exception),
        RtlRemoveVectoredContinueHandler => threads::remove_vectored(Vectored::Continue),
        RtlTlsAlloc => threads::allocate_native_tls(),
        RtlTlsFree => threads::tls_operation(threads::TlsAction::Free, true),
        RtlTlsGetValue => threads::tls_operation(threads::TlsAction::Get, false),
        RtlTlsSetValue => threads::tls_operation(threads::TlsAction::Set, true),
        RtlInitializeSListHead => slist::initialize(),
        RtlFirstEntrySList => slist::access(slist::Action::First),
        RtlQueryDepthSList => slist::access(slist::Action::Depth),
        RtlInterlockedPushEntrySList => slist::access(slist::Action::Push),
        RtlInterlockedPopEntrySList => slist::access(slist::Action::Pop),
        RtlInterlockedFlushSList => slist::access(slist::Action::Flush),
    } unsupported {
        "RtlQueueWorkItem",
    }
}
