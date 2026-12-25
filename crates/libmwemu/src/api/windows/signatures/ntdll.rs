use super::{Contract, Layout, NtApi};

contracts! {
    Ntdll frames {
        NtGetTickCount | RtlDllShutdownInProgress | RtlGetCurrentPeb | RtlGetLastNtStatus => Layout::stdcall(0),
        DeleteCriticalSection | EnterCriticalSection | LeaveCriticalSection | RestoreLastError
        | RtlNtStatusToDosError | RtlNtStatusToDosErrorNoTeb
        | RtlUpcaseUnicodeChar | RtlDowncaseUnicodeChar
        | RtlCaptureContext | RtlDecodePointer | RtlDeleteCriticalSection
        | RtlDeleteFunctionTable | RtlDeleteGrowableFunctionTable | RtlEncodePointer | RtlEnterCriticalSection
        | RtlExitUserProcess | RtlExitUserThread | RtlFlsGetValue2 | RtlFormatCurrentUserKeyPath
        | RtlFreeAnsiString | RtlFreeUnicodeString | RtlGetVersion | RtlInitializeCriticalSection
        | RtlAcquireSRWLockExclusive | RtlAcquireSRWLockShared | RtlInitializeSRWLock
        | RtlReleaseSRWLockExclusive | RtlReleaseSRWLockShared
        | RtlTryAcquireSRWLockExclusive | RtlTryAcquireSRWLockShared
        | RtlWakeAddressAll | RtlWakeAddressSingle
        | RtlInitializeConditionVariable | RtlWakeConditionVariable | RtlWakeAllConditionVariable
        | RtlFirstEntrySList | RtlInitializeSListHead | RtlInterlockedFlushSList
        | RtlInterlockedPopEntrySList | RtlQueryDepthSList | RtlLeaveCriticalSection | RtlRaiseException
        | RtlQueryPerformanceCounter | RtlRemoveVectoredContinueHandler | RtlRemoveVectoredExceptionHandler | RtlRestoreLastWin32Error
        | RtlRandom | RtlRandomEx | RtlUniform
        | RtlSetUnhandledExceptionFilter | RtlTlsAlloc | RtlTlsFree | RtlTlsGetValue => Layout::stdcall(1),
        CheckRemoteDebuggerPresent | EtwEventUnregister | RtlAddVectoredContinueHandler | RtlAddVectoredExceptionHandler | RtlAreAllAccessesGranted
        | RtlAreAnyAccessesGranted | RtlDispatchException | RtlGetProcessHeaps
        | RtlGrowFunctionTable | RtlInitAnsiString | RtlInitAnsiStringEx | RtlInitString | RtlInitUTF8String
        | RtlInitUnicodeString | RtlInitUnicodeStringEx
        | RtlInitializeCriticalSectionAndSpinCount | RtlInterlockedPushEntrySList | RtlMapGenericMask | RtlOpenCurrentUser
        | RtlSecureZeroMemory | RtlTlsSetValue | RtlVectoredExceptionHandler | RtlZeroMemory
        | ZeroMemory => Layout::stdcall(2),
        CopyMemory | CopyMemoryNonTemporal | EtwEventEnabled | FillMemory | MoveMemory
        | RtlCompareUnicodeString | RtlEqualUnicodeString
        | RtlAddFunctionTable | RtlCompareMemory | RtlComputeCrc32 | RtlCopyMemory | RtlCreateAcl | RtlFillMemory
        | RtlGetAce | RtlInitializeCriticalSectionEx | RtlLookupFunctionEntry | RtlMoveMemory => Layout::stdcall(3),
        EtwEventRegister | LdrLoadDll | LdrLoadDll_gul | NtdllDefWindowProc_A | NtdllDefWindowProc_W
        | RtlDosPathNameToNtPathName_U | RtlQueryInformationAcl
        | RtlUnwind | RtlUnwind32 | VerSetConditionMask | __C_specific_handler => Layout::stdcall(4),
        EtwEventSetInformation | LdrGetDllHandleEx => Layout::stdcall(5),
        RtlAddGrowableFunctionTable | RtlDecompressBuffer | RtlInstallFunctionTableCallback | RtlUnwindEx => Layout::stdcall(6),
        RtlVirtualUnwind => Layout::stdcall(8),
        _stricmp | sscanf | strcat | stricmp | strlen => Layout::CRT,
        NtCreateFile => NtApi::NtCreateFile.import(),
        NtFlushInstructionCache => NtApi::NtFlushInstructionCache.import(),
        NtGetContextThread => NtApi::NtGetContextThread.import(),
        NtManageHotPatch => NtApi::NtManageHotPatch.import(),
        NtOpenDirectoryObject => NtApi::NtOpenDirectoryObject.import(),
        NtOpenFile => NtApi::NtOpenFile.import(),
        NtOpenSymbolicLinkObject => NtApi::NtOpenSymbolicLinkObject.import(),
        NtQuerySymbolicLinkObject => NtApi::NtQuerySymbolicLinkObject.import(),
        NtQueryAttributesFile => NtApi::NtQueryAttributesFile.import(),
        NtQueryDirectoryFile => NtApi::NtQueryDirectoryFile.import(),
        NtQueryDirectoryFileEx => NtApi::NtQueryDirectoryFileEx.import(),
        NtQueryInformationFile => NtApi::NtQueryInformationFile.import(),
        NtSetInformationFile => NtApi::NtSetInformationFile.import(),
        NtQueryPerformanceCounter => NtApi::NtQueryPerformanceCounter.import(),
        NtQuerySystemInformation => NtApi::NtQuerySystemInformation.import(),
        NtReadFile => NtApi::NtReadFile.import(),
        NtTerminateThread => NtApi::NtTerminateThread.import(),
        NtWriteFile => NtApi::NtWriteFile.import(),
    }
}
