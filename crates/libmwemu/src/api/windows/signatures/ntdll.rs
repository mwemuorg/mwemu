use super::{Contract, Layout, NtApi};

contracts! {
    Ntdll frames {
        NtGetTickCount => Layout::stdcall(0),
        DeleteCriticalSection | EnterCriticalSection | LeaveCriticalSection | RestoreLastError
        | RtlCaptureContext | RtlDecodePointer | RtlDeleteCriticalSection
        | RtlDeleteFunctionTable | RtlEncodePointer | RtlEnterCriticalSection
        | RtlExitUserProcess | RtlExitUserThread | RtlFormatCurrentUserKeyPath
        | RtlFreeAnsiString | RtlFreeUnicodeString | RtlGetVersion | RtlInitializeCriticalSection
        | RtlInitializeSListHead | RtlLeaveCriticalSection | RtlRaiseException
        | RtlRemoveVectoredExceptionHandler | RtlRestoreLastWin32Error
        | RtlSetUnhandledExceptionFilter | RtlTlsAlloc | RtlTlsFree | RtlTlsGetValue => Layout::stdcall(1),
        CheckRemoteDebuggerPresent | RtlAddVectoredExceptionHandler | RtlAreAllAccessesGranted
        | RtlAreAnyAccessesGranted | RtlDispatchException | RtlGetProcessHeaps
        | RtlInitAnsiString | RtlInitAnsiStringEx | RtlInitString | RtlInitUTF8String
        | RtlInitUnicodeString | RtlInitUnicodeStringEx
        | RtlInitializeCriticalSectionAndSpinCount | RtlMapGenericMask | RtlOpenCurrentUser
        | RtlSecureZeroMemory | RtlTlsSetValue | RtlVectoredExceptionHandler | RtlZeroMemory
        | ZeroMemory => Layout::stdcall(2),
        CopyMemory | CopyMemoryNonTemporal | EtwEventEnabled | FillMemory | MoveMemory
        | RtlAddFunctionTable | RtlCompareMemory | RtlCopyMemory | RtlCreateAcl | RtlFillMemory
        | RtlGetAce | RtlInitializeCriticalSectionEx | RtlLookupFunctionEntry | RtlMoveMemory => Layout::stdcall(3),
        LdrLoadDll | LdrLoadDll_gul | RtlDosPathNameToNtPathName_U | RtlQueryInformationAcl
        | RtlUnwind | RtlUnwind32 | VerSetConditionMask | __C_specific_handler => Layout::stdcall(4),
        LdrGetDllHandleEx => Layout::stdcall(5),
        RtlDecompressBuffer | RtlUnwindEx => Layout::stdcall(6),
        RtlVirtualUnwind => Layout::stdcall(8),
        _stricmp | strcat | stricmp | strlen => Layout::CRT,
        NtCreateFile => NtApi::NtCreateFile.import(),
        NtFlushInstructionCache => NtApi::NtFlushInstructionCache.import(),
        NtGetContextThread => NtApi::NtGetContextThread.import(),
        NtManageHotPatch => NtApi::NtManageHotPatch.import(),
        NtOpenFile => NtApi::NtOpenFile.import(),
        NtQueryInformationFile => NtApi::NtQueryInformationFile.import(),
        NtQueryPerformanceCounter => NtApi::NtQueryPerformanceCounter.import(),
        NtQuerySystemInformation => NtApi::NtQuerySystemInformation.import(),
        NtReadFile => NtApi::NtReadFile.import(),
        NtTerminateThread => NtApi::NtTerminateThread.import(),
        NtWriteFile => NtApi::NtWriteFile.import(),
    }
}
