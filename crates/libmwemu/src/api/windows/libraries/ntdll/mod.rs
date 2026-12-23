use crate::api::windows::common::{fls, heap, memory, process, threads};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::process::PlatformQuery;
use crate::winapi::libraries::user32::messages;
use crate::winapi::winapi32;

pub(crate) mod file;
pub(crate) mod loader;
pub(crate) mod misc;
pub(crate) mod string;
pub(crate) mod sync;

windows_exports! {
    Ntdll, EXPORTS, |library, api| {
        RtlFlsGetValue2 => fls::dispatch(library.name(), fls::FlsAction::GetWithoutLastError),
        NtdllDefWindowProc_A => messages::default_message(api, false, true),
        NtdllDefWindowProc_W => messages::default_message(api, true, true),
        RtlGetProcessHeaps => heap::process_heaps(true),
        NtFlushInstructionCache => memory::nt_flush_cache(),
        RtlGetCurrentPeb => threads::current_peb(),
        RtlCaptureContext => threads::capture_context(),
        CheckRemoteDebuggerPresent => process::query_platform(PlatformQuery::Debugger),
    } unsupported {
        "RtlAddFunctionTable",
        "RtlDeleteFunctionTable",
        "RtlInstallFunctionTableCallback",
        "RtlLookupFunctionEntry",
    }
}

windows_exports! {
    Ntdll, X86, {
        RtlUnwind32 as "RtlUnwind" => winapi32::ntdll::RtlUnwind(),
    }
}
