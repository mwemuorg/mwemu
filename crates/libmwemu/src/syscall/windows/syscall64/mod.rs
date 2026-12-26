use std::collections::HashMap;
use std::sync::LazyLock;

use super::ntapi::{nls, system};
use crate::api::abi::windows::WindowsAbi::WinSyscall;
use crate::api::dispatch_api;
use crate::api::windows::common::{handles, wait};
use crate::api::windows::policy;
use crate::emu::Emu;
use crate::syscall::windows::{self, ntapi, win32k};
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::registry::native;
use crate::windows::constants::errors::*;
use crate::windows::constants::syscalls::*;
pub(super) use sync::next_handle;

mod alpc;
pub(crate) mod memory;
pub(crate) mod process;
mod sync;

pub(crate) use sync::trace_event;

/// Translate loaded ntdll service numbers to the static x64 handler identifiers.
pub fn build_syscall_translation_table(emu: &mut Emu) {
    static NUMBERS_BY_NAME: LazyLock<HashMap<&'static str, u64>> = LazyLock::new(|| {
        (0..=WIN64_NTWAITLOWEVENTPAIR)
            .filter_map(|number| Some((service(number)?.name(), number)))
            .collect()
    });
    let name_map = windows::index_syscall_names(emu);
    let map: HashMap<u64, u64> = name_map
        .iter()
        .filter_map(|(&number, name)| {
            NUMBERS_BY_NAME
                .get(name.as_str())
                .map(|&canonical| (number, canonical))
        })
        .collect();
    log::trace!(
        "syscall translation table built: {} entries (real_nr → canonical), {} names indexed (from loaded ntdll)",
        map.len(),
        name_map.len(),
    );
    emu.syscall_number_map = map;
    emu.syscall_name_by_real = name_map;
}

pub fn gateway(emu: &mut Emu) {
    let number = emu.regs().get_eax();
    if win32k::is_gui_service(number) {
        return win32k::gateway(emu, number, WinSyscall);
    }
    let name = emu.syscall_name_by_real.get(&number).cloned();
    let canonical = emu.syscall_number_map.get(&number).copied().or_else(|| {
        if let Some(name) = name.as_ref() {
            (service(number)?.name() == name).then_some(number)
        } else if emu.syscall_name_by_real.is_empty()
            && emu.cfg.winver.is_none()
            && emu.maps.get_map_by_name("ntdll.pe").is_none()
            && emu.export_indexes.get_by_name("ntdll").is_none()
        {
            // Preserve the original static profile when no guest ntdll is loaded.
            Some(number)
        } else {
            None
        }
    });
    let entry = canonical.and_then(service);
    let native = match entry {
        Some(Service::Native(api)) if name.as_deref().is_none_or(|n| n == api.name()) => Some(api),
        _ => name.as_deref().and_then(NtApi::resolve),
    };
    let name = name.unwrap_or_else(|| {
        canonical
            .map(what_syscall)
            .unwrap_or_else(|| format!("syscall 0x{number:x}"))
    });
    windows::dispatch(emu, "ntdll", number, &name, |emu| {
        if let Some(api) = native
            && (handles::dispatch_nt(api, emu, WinSyscall)
                || wait::dispatch_nt(api, emu, WinSyscall)
                || ntapi::dispatch(api, emu, WinSyscall))
        {
            return;
        }
        if let Some(canonical) = canonical {
            dispatch(emu, canonical);
        } else {
            policy::unsupported_with_abi(emu, "ntdll", &name, emu.pc(), WinSyscall);
        }
    });
}

fn dispatch(emu: &mut Emu, nr: u64) {
    match nr {
        WIN64_NTALLOCATEVIRTUALMEMORY => memory::nt_allocate_virtual_memory(emu),
        WIN64_NTALLOCATEVIRTUALMEMORYEX => memory::nt_allocate_virtual_memory_ex(emu),
        WIN64_NTFREEVIRTUALMEMORY => memory::nt_free_virtual_memory(emu),
        WIN64_NTPROTECTVIRTUALMEMORY => memory::nt_protect_virtual_memory(emu),
        WIN64_NTREADVIRTUALMEMORY => memory::nt_read_virtual_memory(emu),
        WIN64_NTWRITEVIRTUALMEMORY => memory::nt_write_virtual_memory(emu),
        WIN64_NTCREATESECTION => memory::nt_create_section(emu),
        WIN64_NTUNMAPVIEWOFSECTION => memory::nt_unmap_view_of_section(emu),
        WIN64_NTQUERYINFORMATIONPROCESS => process::nt_query_information_process(emu),
        WIN64_NTQUERYINFORMATIONTHREAD => process::nt_query_information_thread(emu),
        WIN64_NTOPENKEY => {
            dispatch_api!(emu, NtApi::NtOpenKey.layout(WinSyscall) => native::open_key(false))
        }
        WIN64_NTOPENKEYEX => {
            dispatch_api!(emu, NtApi::NtOpenKeyEx.layout(WinSyscall) => native::open_key(true))
        }
        WIN64_NTQUERYKEY => {
            dispatch_api!(emu, NtApi::NtQueryKey.layout(WinSyscall) => native::query_key())
        }
        WIN64_NTNOTIFYCHANGEKEY => {
            dispatch_api!(emu, NtApi::NtNotifyChangeKey.layout(WinSyscall) => native::notify_key())
        }
        WIN64_NTSETINFORMATIONKEY => {
            dispatch_api!(emu, NtApi::NtSetInformationKey.layout(WinSyscall) => native::set_key())
        }
        WIN64_NTQUERYVALUEKEY => {
            dispatch_api!(emu, NtApi::NtQueryValueKey.layout(WinSyscall) => native::query_value())
        }
        WIN64_NTQUERYDEBUGFILTERSTATE => system::nt_query_debug_filter_state(emu, WinSyscall),
        WIN64_NTRAISEEXCEPTION => process::nt_raise_exception(emu),
        WIN64_NTRAISEHARDERROR => process::nt_raise_hard_error(emu),
        WIN64_NTCONTINUE => process::nt_continue(emu),
        WIN64_NTCREATEPROFILEEX => process::nt_create_profile_ex(emu),
        WIN64_NTALPCCONNECTPORT => alpc::nt_alpc_connect_port(emu),
        WIN64_NTALPCSENDWAITRECEIVEPORT => alpc::nt_alpc_send_wait_receive_port(emu),
        // `NtInitializeNlsFiles`: map `locale.nls` so ntdll's
        // `RtlInitNlsTables` gets the real Unicode upcase/casing tables.
        // Without this, every byte→wide conversion in the loader yields zeros
        // and dependency lookups fail with `STATUS_DLL_NOT_FOUND`.
        WIN64_NTINITIALIZENLSFILES => nls::nt_initialize_nls_files(emu, WinSyscall),
        WIN64_NTAREMAPPEDFILESTHESAME => memory::nt_are_mapped_files_the_same(emu),
        WIN64_NTCONNECTPORT => alpc::nt_connect_port(emu),
        // `NtQuerySystemEnvironmentValueEx`: newer ntdll enumerates
        // UEFI variables during init. NOT_IMPLEMENTED and VARIABLE_NOT_FOUND
        // both cause a tight retry loop (~3K iterations). Return SUCCESS with
        // ValueLength=0 and ValueBuffer untouched so the caller treats it as
        // "the variable is empty" and moves on.
        WIN64_NTQUERYSYSTEMENVIRONMENTVALUEEX => {
            // NT syscall ABI: rcx=VarName, rdx=VendorGuid, r8=ValueBuffer,
            // r9=ValueLengthPtr, [rsp+0x28]=Attributes (out, optional).
            let value_len_ptr = emu.regs().r9;
            if value_len_ptr != 0 && emu.maps.is_mapped(value_len_ptr) {
                let _ = emu.maps.write_dword(value_len_ptr, 0);
            }
            log_orange!(
                emu,
                "syscall 0x{:x}: NtQuerySystemEnvironmentValueEx (stub → SUCCESS, len=0)",
                nr
            );
            emu.regs_mut().rax = STATUS_SUCCESS;
        }
        // `NtQueryQuotaInformationFile`: kernelbase's TLS-callback /
        // process-init path queries this for each loaded module. Returning
        // STATUS_NOT_IMPLEMENTED here causes ntdll to retry indefinitely
        // (we observed ~500K calls eating through the entire stack reserve).
        // STATUS_NOT_SUPPORTED tells the caller "this volume doesn't track
        // quotas" and is treated as a terminal, non-retryable answer.
        WIN64_NTQUERYQUOTAINFORMATIONFILE => {
            log_orange!(
                emu,
                "syscall 0x{:x}: NtQueryQuotaInformationFile (stub → NOT_SUPPORTED)",
                nr,
            );
            emu.regs_mut().rax = STATUS_NOT_SUPPORTED;
        }
        WIN64_NTCREATEWORKERFACTORY => {
            let handle_out = emu.regs().rcx;
            if handle_out == 0 || !emu.maps.is_mapped(handle_out) {
                emu.regs_mut().rax = STATUS_INVALID_PARAMETER;
            } else {
                let h = next_handle();
                let _ = emu.maps.write_qword(handle_out, h);
                log_orange!(
                    emu,
                    "syscall 0x{:x}: {} out=0x{:x} → handle 0x{:x} (stub → SUCCESS)",
                    nr,
                    what_syscall(nr),
                    handle_out,
                    h,
                );
                emu.regs_mut().rax = STATUS_SUCCESS;
            }
        }
        // Thread-pool worker-factory configuration / teardown. After creating a
        // worker factory the pool manager configures it
        // (`NtSetInformationWorkerFactory`: min/max threads, binding info) and,
        // on a probe path, tears it down (`NtShutdownWorkerFactory`). Neither
        // returns data we must synthesize; STATUS_SUCCESS lets the pool setup
        // run to completion instead of looping on STATUS_NOT_IMPLEMENTED.
        WIN64_NTSETINFORMATIONWORKERFACTORY | WIN64_NTSHUTDOWNWORKERFACTORY => {
            log_orange!(
                emu,
                "syscall 0x{:x}: {} (stub → SUCCESS)",
                nr,
                what_syscall(nr),
            );
            emu.regs_mut().rax = STATUS_SUCCESS;
        }
        WIN64_NTTRACECONTROL => sync::trace_control(emu),
        _ => {
            policy::unsupported_with_abi(emu, "ntdll", "", emu.pc(), WinSyscall);
        }
    }
}

/// Maps x64 NT syscall number to the `Nt…` export name (PascalCase).
#[derive(Clone, Copy)]
enum Service {
    Native(NtApi),
    Named(&'static str),
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Native(service) => service.name(),
            Self::Named(name) => name,
        }
    }
}

pub fn what_syscall(sys: u64) -> String {
    service(sys).map_or_else(
        || format!("NtSyscall_unknown(0x{sys:x})"),
        |entry| entry.name().into(),
    )
}

// The eight version-dependent or non-NTSTATUS entries have no shared prototype.
fn service(sys: u64) -> Option<Service> {
    use Service::{Named, Native};

    Some(match sys {
        WIN64_NTACCESSCHECK => Native(NtApi::NtAccessCheck),
        WIN64_NTWORKERFACTORYWORKERREADY => Native(NtApi::NtWorkerFactoryWorkerReady),
        WIN64_NTACCEPTCONNECTPORT => Native(NtApi::NtAcceptConnectPort),
        WIN64_NTMAPUSERPHYSICALPAGESSCATTER => Native(NtApi::NtMapUserPhysicalPagesScatter),
        WIN64_NTWAITFORSINGLEOBJECT => Native(NtApi::NtWaitForSingleObject),
        WIN64_NTCALLBACKRETURN => Native(NtApi::NtCallbackReturn),
        WIN64_NTREADFILE => Native(NtApi::NtReadFile),
        WIN64_NTDEVICEIOCONTROLFILE => Native(NtApi::NtDeviceIoControlFile),
        WIN64_NTWRITEFILE => Native(NtApi::NtWriteFile),
        WIN64_NTREMOVEIOCOMPLETION => Native(NtApi::NtRemoveIoCompletion),
        WIN64_NTRELEASESEMAPHORE => Native(NtApi::NtReleaseSemaphore),
        WIN64_NTREPLYWAITRECEIVEPORT => Native(NtApi::NtReplyWaitReceivePort),
        WIN64_NTREPLYPORT => Native(NtApi::NtReplyPort),
        WIN64_NTSETINFORMATIONTHREAD => Native(NtApi::NtSetInformationThread),
        WIN64_NTSETEVENT => Native(NtApi::NtSetEvent),
        WIN64_NTCLOSE => Native(NtApi::NtClose),
        WIN64_NTQUERYOBJECT => Native(NtApi::NtQueryObject),
        WIN64_NTQUERYINFORMATIONFILE => Native(NtApi::NtQueryInformationFile),
        WIN64_NTOPENKEY => Native(NtApi::NtOpenKey),
        WIN64_NTENUMERATEVALUEKEY => Native(NtApi::NtEnumerateValueKey),
        WIN64_NTFINDATOM => Native(NtApi::NtFindAtom),
        WIN64_NTQUERYDEFAULTLOCALE => Native(NtApi::NtQueryDefaultLocale),
        WIN64_NTQUERYKEY => Native(NtApi::NtQueryKey),
        WIN64_NTQUERYVALUEKEY => Native(NtApi::NtQueryValueKey),
        WIN64_NTALLOCATEVIRTUALMEMORY => Native(NtApi::NtAllocateVirtualMemory),
        WIN64_NTQUERYINFORMATIONPROCESS => Native(NtApi::NtQueryInformationProcess),
        WIN64_NTWAITFORMULTIPLEOBJECTS32 => Native(NtApi::NtWaitForMultipleObjects32),
        WIN64_NTWRITEFILEGATHER => Native(NtApi::NtWriteFileGather),
        WIN64_NTSETINFORMATIONPROCESS => Native(NtApi::NtSetInformationProcess),
        WIN64_NTCREATEKEY => Native(NtApi::NtCreateKey),
        WIN64_NTFREEVIRTUALMEMORY => Native(NtApi::NtFreeVirtualMemory),
        WIN64_NTIMPERSONATECLIENTOFPORT => Native(NtApi::NtImpersonateClientOfPort),
        WIN64_NTRELEASEMUTANT => Native(NtApi::NtReleaseMutant),
        WIN64_NTQUERYINFORMATIONTOKEN => Native(NtApi::NtQueryInformationToken),
        WIN64_NTREQUESTWAITREPLYPORT => Native(NtApi::NtRequestWaitReplyPort),
        WIN64_NTQUERYVIRTUALMEMORY => Native(NtApi::NtQueryVirtualMemory),
        WIN64_NTOPENTHREADTOKEN => Native(NtApi::NtOpenThreadToken),
        WIN64_NTQUERYINFORMATIONTHREAD => Native(NtApi::NtQueryInformationThread),
        WIN64_NTOPENPROCESS => Native(NtApi::NtOpenProcess),
        WIN64_NTSETINFORMATIONFILE => Native(NtApi::NtSetInformationFile),
        WIN64_NTMAPVIEWOFSECTION => Native(NtApi::NtMapViewOfSection),
        WIN64_NTACCESSCHECKANDAUDITALARM => Native(NtApi::NtAccessCheckAndAuditAlarm),
        WIN64_NTUNMAPVIEWOFSECTION => Native(NtApi::NtUnmapViewOfSection),
        WIN64_NTREPLYWAITRECEIVEPORTEX => Native(NtApi::NtReplyWaitReceivePortEx),
        WIN64_NTTERMINATEPROCESS => Native(NtApi::NtTerminateProcess),
        WIN64_NTSETEVENTBOOSTPRIORITY => Native(NtApi::NtSetEventBoostPriority),
        WIN64_NTREADFILESCATTER => Native(NtApi::NtReadFileScatter),
        WIN64_NTOPENTHREADTOKENEX => Native(NtApi::NtOpenThreadTokenEx),
        WIN64_NTOPENPROCESSTOKENEX => Native(NtApi::NtOpenProcessTokenEx),
        WIN64_NTQUERYPERFORMANCECOUNTER => Native(NtApi::NtQueryPerformanceCounter),
        WIN64_NTENUMERATEKEY => Native(NtApi::NtEnumerateKey),
        WIN64_NTOPENFILE => Native(NtApi::NtOpenFile),
        WIN64_NTDELAYEXECUTION => Native(NtApi::NtDelayExecution),
        WIN64_NTQUERYDIRECTORYFILE => Native(NtApi::NtQueryDirectoryFile),
        WIN64_NTQUERYSYSTEMINFORMATION => Native(NtApi::NtQuerySystemInformation),
        WIN64_NTOPENSECTION => Native(NtApi::NtOpenSection),
        WIN64_NTQUERYTIMER => Native(NtApi::NtQueryTimer),
        WIN64_NTFSCONTROLFILE => Native(NtApi::NtFsControlFile),
        WIN64_NTWRITEVIRTUALMEMORY => Native(NtApi::NtWriteVirtualMemory),
        WIN64_NTCLOSEOBJECTAUDITALARM => Native(NtApi::NtCloseObjectAuditAlarm),
        WIN64_NTDUPLICATEOBJECT => Native(NtApi::NtDuplicateObject),
        WIN64_NTQUERYATTRIBUTESFILE => Native(NtApi::NtQueryAttributesFile),
        WIN64_NTCLEAREVENT => Native(NtApi::NtClearEvent),
        WIN64_NTREADVIRTUALMEMORY => Native(NtApi::NtReadVirtualMemory),
        WIN64_NTOPENEVENT => Native(NtApi::NtOpenEvent),
        WIN64_NTADJUSTPRIVILEGESTOKEN => Native(NtApi::NtAdjustPrivilegesToken),
        WIN64_NTDUPLICATETOKEN => Native(NtApi::NtDuplicateToken),
        WIN64_NTCONTINUE => Native(NtApi::NtContinue),
        WIN64_NTQUERYDEFAULTUILANGUAGE => Native(NtApi::NtQueryDefaultUILanguage),
        WIN64_NTQUEUEAPCTHREAD => Native(NtApi::NtQueueApcThread),
        WIN64_NTYIELDEXECUTION => Native(NtApi::NtYieldExecution),
        WIN64_NTADDATOM => Native(NtApi::NtAddAtom),
        WIN64_NTCREATEEVENT => Native(NtApi::NtCreateEvent),
        WIN64_NTQUERYVOLUMEINFORMATIONFILE => Native(NtApi::NtQueryVolumeInformationFile),
        WIN64_NTCREATESECTION => Native(NtApi::NtCreateSection),
        WIN64_NTFLUSHBUFFERSFILE => Native(NtApi::NtFlushBuffersFile),
        WIN64_NTAPPHELPCACHECONTROL => Native(NtApi::NtApphelpCacheControl),
        WIN64_NTCREATEPROCESSEX => Native(NtApi::NtCreateProcessEx),
        WIN64_NTCREATETHREAD => Native(NtApi::NtCreateThread),
        WIN64_NTISPROCESSINJOB => Native(NtApi::NtIsProcessInJob),
        WIN64_NTPROTECTVIRTUALMEMORY => Native(NtApi::NtProtectVirtualMemory),
        WIN64_NTQUERYSECTION => Native(NtApi::NtQuerySection),
        WIN64_NTRESUMETHREAD => Native(NtApi::NtResumeThread),
        WIN64_NTTERMINATETHREAD => Native(NtApi::NtTerminateThread),
        WIN64_NTREADREQUESTDATA => Native(NtApi::NtReadRequestData),
        WIN64_NTCREATEFILE => Native(NtApi::NtCreateFile),
        WIN64_NTQUERYEVENT => Native(NtApi::NtQueryEvent),
        WIN64_NTWRITEREQUESTDATA => Native(NtApi::NtWriteRequestData),
        WIN64_NTOPENDIRECTORYOBJECT => Native(NtApi::NtOpenDirectoryObject),
        WIN64_NTACCESSCHECKBYTYPEANDAUDITALARM => Native(NtApi::NtAccessCheckByTypeAndAuditAlarm),
        WIN64_NTQUERYSYSTEMTIME => Native(NtApi::NtQuerySystemTime),
        WIN64_NTWAITFORMULTIPLEOBJECTS => Native(NtApi::NtWaitForMultipleObjects),
        WIN64_NTSETINFORMATIONOBJECT => Native(NtApi::NtSetInformationObject),
        WIN64_NTCANCELIOFILE => Native(NtApi::NtCancelIoFile),
        WIN64_NTTRACEEVENT => Native(NtApi::NtTraceEvent),
        WIN64_NTPOWERINFORMATION => Native(NtApi::NtPowerInformation),
        WIN64_NTSETVALUEKEY => Native(NtApi::NtSetValueKey),
        WIN64_NTCANCELTIMER => Native(NtApi::NtCancelTimer),
        WIN64_NTSETTIMER => Native(NtApi::NtSetTimer),
        WIN64_NTACCESSCHECKBYTYPE => Native(NtApi::NtAccessCheckByType),
        WIN64_NTACCESSCHECKBYTYPERESULTLIST => Native(NtApi::NtAccessCheckByTypeResultList),
        WIN64_NTACCESSCHECKBYTYPERESULTLISTANDAUDITALARM => {
            Native(NtApi::NtAccessCheckByTypeResultListAndAuditAlarm)
        }
        WIN64_NTACCESSCHECKBYTYPERESULTLISTANDAUDITALARMBYHANDLE => {
            Native(NtApi::NtAccessCheckByTypeResultListAndAuditAlarmByHandle)
        }
        WIN64_NTACQUIRECROSSVMMUTANT => Native(NtApi::NtAcquireCrossVmMutant),
        WIN64_NTACQUIREPROCESSACTIVITYREFERENCE => Native(NtApi::NtAcquireProcessActivityReference),
        WIN64_NTADDATOMEX => Native(NtApi::NtAddAtomEx),
        WIN64_NTADDBOOTENTRY => Native(NtApi::NtAddBootEntry),
        WIN64_NTADDDRIVERENTRY => Native(NtApi::NtAddDriverEntry),
        WIN64_NTADJUSTGROUPSTOKEN => Native(NtApi::NtAdjustGroupsToken),
        WIN64_NTADJUSTTOKENCLAIMSANDDEVICEGROUPS => {
            Native(NtApi::NtAdjustTokenClaimsAndDeviceGroups)
        }
        WIN64_NTALERTMULTIPLETHREADBYTHREADID => Native(NtApi::NtAlertMultipleThreadByThreadId),
        WIN64_NTALERTRESUMETHREAD => Native(NtApi::NtAlertResumeThread),
        WIN64_NTALERTTHREAD => Native(NtApi::NtAlertThread),
        WIN64_NTALERTTHREADBYTHREADID => Native(NtApi::NtAlertThreadByThreadId),
        WIN64_NTALERTTHREADBYTHREADIDEX => Native(NtApi::NtAlertThreadByThreadIdEx),
        WIN64_NTALLOCATELOCALLYUNIQUEID => Native(NtApi::NtAllocateLocallyUniqueId),
        WIN64_NTALLOCATERESERVEOBJECT => Native(NtApi::NtAllocateReserveObject),
        WIN64_NTALLOCATEUSERPHYSICALPAGES => Native(NtApi::NtAllocateUserPhysicalPages),
        WIN64_NTALLOCATEUSERPHYSICALPAGESEX => Native(NtApi::NtAllocateUserPhysicalPagesEx),
        WIN64_NTALLOCATEUUIDS => Native(NtApi::NtAllocateUuids),
        WIN64_NTALLOCATEVIRTUALMEMORYEX => Native(NtApi::NtAllocateVirtualMemoryEx),
        WIN64_NTALPCACCEPTCONNECTPORT => Native(NtApi::NtAlpcAcceptConnectPort),
        WIN64_NTALPCCANCELMESSAGE => Native(NtApi::NtAlpcCancelMessage),
        WIN64_NTALPCCONNECTPORT => Native(NtApi::NtAlpcConnectPort),
        WIN64_NTALPCCONNECTPORTEX => Native(NtApi::NtAlpcConnectPortEx),
        WIN64_NTALPCCREATEPORT => Native(NtApi::NtAlpcCreatePort),
        WIN64_NTALPCCREATEPORTSECTION => Native(NtApi::NtAlpcCreatePortSection),
        WIN64_NTALPCCREATERESOURCERESERVE => Native(NtApi::NtAlpcCreateResourceReserve),
        WIN64_NTALPCCREATESECTIONVIEW => Native(NtApi::NtAlpcCreateSectionView),
        WIN64_NTALPCCREATESECURITYCONTEXT => Native(NtApi::NtAlpcCreateSecurityContext),
        WIN64_NTALPCDELETEPORTSECTION => Native(NtApi::NtAlpcDeletePortSection),
        WIN64_NTALPCDELETERESOURCERESERVE => Native(NtApi::NtAlpcDeleteResourceReserve),
        WIN64_NTALPCDELETESECTIONVIEW => Native(NtApi::NtAlpcDeleteSectionView),
        WIN64_NTALPCDELETESECURITYCONTEXT => Native(NtApi::NtAlpcDeleteSecurityContext),
        WIN64_NTALPCDISCONNECTPORT => Native(NtApi::NtAlpcDisconnectPort),
        WIN64_NTALPCIMPERSONATECLIENTCONTAINEROFPORT => {
            Native(NtApi::NtAlpcImpersonateClientContainerOfPort)
        }
        WIN64_NTALPCIMPERSONATECLIENTOFPORT => Native(NtApi::NtAlpcImpersonateClientOfPort),
        WIN64_NTALPCOPENSENDERPROCESS => Native(NtApi::NtAlpcOpenSenderProcess),
        WIN64_NTALPCOPENSENDERTHREAD => Native(NtApi::NtAlpcOpenSenderThread),
        WIN64_NTALPCQUERYINFORMATION => Native(NtApi::NtAlpcQueryInformation),
        WIN64_NTALPCQUERYINFORMATIONMESSAGE => Native(NtApi::NtAlpcQueryInformationMessage),
        WIN64_NTALPCREVOKESECURITYCONTEXT => Native(NtApi::NtAlpcRevokeSecurityContext),
        WIN64_NTALPCSENDWAITRECEIVEPORT => Native(NtApi::NtAlpcSendWaitReceivePort),
        WIN64_NTALPCSETINFORMATION => Native(NtApi::NtAlpcSetInformation),
        WIN64_NTAREMAPPEDFILESTHESAME => Native(NtApi::NtAreMappedFilesTheSame),
        WIN64_NTASSIGNPROCESSTOJOBOBJECT => Native(NtApi::NtAssignProcessToJobObject),
        WIN64_NTASSOCIATEWAITCOMPLETIONPACKET => Native(NtApi::NtAssociateWaitCompletionPacket),
        WIN64_NTCALLENCLAVE => Native(NtApi::NtCallEnclave),
        WIN64_NTCANCELIOFILEEX => Native(NtApi::NtCancelIoFileEx),
        WIN64_NTCANCELSYNCHRONOUSIOFILE => Native(NtApi::NtCancelSynchronousIoFile),
        WIN64_NTCANCELTIMER2 => Native(NtApi::NtCancelTimer2),
        WIN64_NTCANCELWAITCOMPLETIONPACKET => Native(NtApi::NtCancelWaitCompletionPacket),
        WIN64_NTCHANGEPROCESSSTATE => Native(NtApi::NtChangeProcessState),
        WIN64_NTCHANGETHREADSTATE => Native(NtApi::NtChangeThreadState),
        WIN64_NTCOMMITCOMPLETE => Native(NtApi::NtCommitComplete),
        WIN64_NTCOMMITENLISTMENT => Native(NtApi::NtCommitEnlistment),
        WIN64_NTCOMMITREGISTRYTRANSACTION => Native(NtApi::NtCommitRegistryTransaction),
        WIN64_NTCOMMITTRANSACTION => Native(NtApi::NtCommitTransaction),
        WIN64_NTCOMPACTKEYS => Native(NtApi::NtCompactKeys),
        WIN64_NTCOMPAREOBJECTS => Native(NtApi::NtCompareObjects),
        WIN64_NTCOMPARESIGNINGLEVELS => Native(NtApi::NtCompareSigningLevels),
        WIN64_NTCOMPARETOKENS => Native(NtApi::NtCompareTokens),
        WIN64_NTCOMPLETECONNECTPORT => Native(NtApi::NtCompleteConnectPort),
        WIN64_NTCOMPRESSKEY => Native(NtApi::NtCompressKey),
        WIN64_NTCONNECTPORT => Native(NtApi::NtConnectPort),
        WIN64_NTCONTINUEEX => Native(NtApi::NtContinueEx),
        WIN64_NTCONVERTBETWEENAUXILIARYCOUNTERANDPERFORMANCECOUNTER => {
            Native(NtApi::NtConvertBetweenAuxiliaryCounterAndPerformanceCounter)
        }
        WIN64_NTCOPYFILECHUNK => Native(NtApi::NtCopyFileChunk),
        WIN64_NTCREATECPUPARTITION => Named("NtCreateCpuPartition"),
        WIN64_NTCREATECROSSVMEVENT => Native(NtApi::NtCreateCrossVmEvent),
        WIN64_NTCREATECROSSVMMUTANT => Native(NtApi::NtCreateCrossVmMutant),
        WIN64_NTCREATEDEBUGOBJECT => Native(NtApi::NtCreateDebugObject),
        WIN64_NTCREATEDIRECTORYOBJECT => Native(NtApi::NtCreateDirectoryObject),
        WIN64_NTCREATEDIRECTORYOBJECTEX => Native(NtApi::NtCreateDirectoryObjectEx),
        WIN64_NTCREATEENCLAVE => Native(NtApi::NtCreateEnclave),
        WIN64_NTCREATEENLISTMENT => Native(NtApi::NtCreateEnlistment),
        WIN64_NTCREATEEVENTPAIR => Native(NtApi::NtCreateEventPair),
        WIN64_NTCREATEIRTIMER => Native(NtApi::NtCreateIRTimer),
        WIN64_NTCREATEIOCOMPLETION => Native(NtApi::NtCreateIoCompletion),
        WIN64_NTCREATEIORING => Native(NtApi::NtCreateIoRing),
        WIN64_NTCREATEJOBOBJECT => Native(NtApi::NtCreateJobObject),
        WIN64_NTCREATEJOBSET => Native(NtApi::NtCreateJobSet),
        WIN64_NTCREATEKEYTRANSACTED => Native(NtApi::NtCreateKeyTransacted),
        WIN64_NTCREATEKEYEDEVENT => Native(NtApi::NtCreateKeyedEvent),
        WIN64_NTCREATELOWBOXTOKEN => Native(NtApi::NtCreateLowBoxToken),
        WIN64_NTCREATEMAILSLOTFILE => Native(NtApi::NtCreateMailslotFile),
        WIN64_NTCREATEMUTANT => Native(NtApi::NtCreateMutant),
        WIN64_NTCREATENAMEDPIPEFILE => Native(NtApi::NtCreateNamedPipeFile),
        WIN64_NTCREATEPAGINGFILE => Native(NtApi::NtCreatePagingFile),
        WIN64_NTCREATEPARTITION => Native(NtApi::NtCreatePartition),
        WIN64_NTCREATEPORT => Native(NtApi::NtCreatePort),
        WIN64_NTCREATEPRIVATENAMESPACE => Native(NtApi::NtCreatePrivateNamespace),
        WIN64_NTCREATEPROCESS => Native(NtApi::NtCreateProcess),
        WIN64_NTCREATEPROCESSSTATECHANGE => Native(NtApi::NtCreateProcessStateChange),
        WIN64_NTCREATEPROFILE => Native(NtApi::NtCreateProfile),
        WIN64_NTCREATEPROFILEEX => Native(NtApi::NtCreateProfileEx),
        WIN64_NTCREATEREGISTRYTRANSACTION => Native(NtApi::NtCreateRegistryTransaction),
        WIN64_NTCREATERESOURCEMANAGER => Native(NtApi::NtCreateResourceManager),
        WIN64_NTCREATESECTIONEX => Native(NtApi::NtCreateSectionEx),
        WIN64_NTCREATESEMAPHORE => Native(NtApi::NtCreateSemaphore),
        WIN64_NTCREATESYMBOLICLINKOBJECT => Native(NtApi::NtCreateSymbolicLinkObject),
        WIN64_NTCREATETHREADEX => Native(NtApi::NtCreateThreadEx),
        WIN64_NTCREATETHREADSTATECHANGE => Native(NtApi::NtCreateThreadStateChange),
        WIN64_NTCREATETIMER => Native(NtApi::NtCreateTimer),
        WIN64_NTCREATETIMER2 => Native(NtApi::NtCreateTimer2),
        WIN64_NTCREATETOKEN => Native(NtApi::NtCreateToken),
        WIN64_NTCREATETOKENEX => Native(NtApi::NtCreateTokenEx),
        WIN64_NTCREATETRANSACTION => Native(NtApi::NtCreateTransaction),
        WIN64_NTCREATETRANSACTIONMANAGER => Native(NtApi::NtCreateTransactionManager),
        WIN64_NTCREATEUSERPROCESS => Native(NtApi::NtCreateUserProcess),
        WIN64_NTCREATEWAITCOMPLETIONPACKET => Native(NtApi::NtCreateWaitCompletionPacket),
        WIN64_NTCREATEWAITABLEPORT => Native(NtApi::NtCreateWaitablePort),
        WIN64_NTCREATEWNFSTATENAME => Native(NtApi::NtCreateWnfStateName),
        WIN64_NTCREATEWORKERFACTORY => Native(NtApi::NtCreateWorkerFactory),
        WIN64_NTDEBUGACTIVEPROCESS => Native(NtApi::NtDebugActiveProcess),
        WIN64_NTDEBUGCONTINUE => Native(NtApi::NtDebugContinue),
        WIN64_NTDELETEATOM => Native(NtApi::NtDeleteAtom),
        WIN64_NTDELETEBOOTENTRY => Native(NtApi::NtDeleteBootEntry),
        WIN64_NTDELETEDRIVERENTRY => Native(NtApi::NtDeleteDriverEntry),
        WIN64_NTDELETEFILE => Native(NtApi::NtDeleteFile),
        WIN64_NTDELETEKEY => Native(NtApi::NtDeleteKey),
        WIN64_NTDELETEOBJECTAUDITALARM => Native(NtApi::NtDeleteObjectAuditAlarm),
        WIN64_NTDELETEPRIVATENAMESPACE => Native(NtApi::NtDeletePrivateNamespace),
        WIN64_NTDELETEVALUEKEY => Native(NtApi::NtDeleteValueKey),
        WIN64_NTDELETEWNFSTATEDATA => Native(NtApi::NtDeleteWnfStateData),
        WIN64_NTDELETEWNFSTATENAME => Native(NtApi::NtDeleteWnfStateName),
        WIN64_NTDIRECTGRAPHICSCALL => Native(NtApi::NtDirectGraphicsCall),
        WIN64_NTDISABLELASTKNOWNGOOD => Native(NtApi::NtDisableLastKnownGood),
        WIN64_NTDISPLAYSTRING => Native(NtApi::NtDisplayString),
        WIN64_NTDRAWTEXT => Native(NtApi::NtDrawText),
        WIN64_NTENABLELASTKNOWNGOOD => Native(NtApi::NtEnableLastKnownGood),
        WIN64_NTENUMERATEBOOTENTRIES => Native(NtApi::NtEnumerateBootEntries),
        WIN64_NTENUMERATEDRIVERENTRIES => Native(NtApi::NtEnumerateDriverEntries),
        WIN64_NTENUMERATESYSTEMENVIRONMENTVALUESEX => {
            Native(NtApi::NtEnumerateSystemEnvironmentValuesEx)
        }
        WIN64_NTENUMERATETRANSACTIONOBJECT => Native(NtApi::NtEnumerateTransactionObject),
        WIN64_NTEXTENDSECTION => Native(NtApi::NtExtendSection),
        WIN64_NTFILTERBOOTOPTION => Native(NtApi::NtFilterBootOption),
        WIN64_NTFILTERTOKEN => Native(NtApi::NtFilterToken),
        WIN64_NTFILTERTOKENEX => Native(NtApi::NtFilterTokenEx),
        WIN64_NTFLUSHBUFFERSFILEEX => Native(NtApi::NtFlushBuffersFileEx),
        WIN64_NTFLUSHINSTALLUILANGUAGE => Native(NtApi::NtFlushInstallUILanguage),
        WIN64_NTFLUSHINSTRUCTIONCACHE => Native(NtApi::NtFlushInstructionCache),
        WIN64_NTFLUSHKEY => Native(NtApi::NtFlushKey),
        WIN64_NTFLUSHPROCESSWRITEBUFFERS => Native(NtApi::NtFlushProcessWriteBuffers),
        WIN64_NTFLUSHVIRTUALMEMORY => Native(NtApi::NtFlushVirtualMemory),
        WIN64_NTFLUSHWRITEBUFFER => Native(NtApi::NtFlushWriteBuffer),
        WIN64_NTFREEUSERPHYSICALPAGES => Native(NtApi::NtFreeUserPhysicalPages),
        WIN64_NTFREEZEREGISTRY => Native(NtApi::NtFreezeRegistry),
        WIN64_NTFREEZETRANSACTIONS => Native(NtApi::NtFreezeTransactions),
        WIN64_NTGETCACHEDSIGNINGLEVEL => Native(NtApi::NtGetCachedSigningLevel),
        WIN64_NTGETCOMPLETEWNFSTATESUBSCRIPTION => Native(NtApi::NtGetCompleteWnfStateSubscription),
        WIN64_NTGETCONTEXTTHREAD => Native(NtApi::NtGetContextThread),
        WIN64_NTGETCURRENTPROCESSORNUMBER => Named("NtGetCurrentProcessorNumber"),
        WIN64_NTGETCURRENTPROCESSORNUMBEREX => Named("NtGetCurrentProcessorNumberEx"),
        WIN64_NTGETDEVICEPOWERSTATE => Native(NtApi::NtGetDevicePowerState),
        WIN64_NTGETMUIREGISTRYINFO => Native(NtApi::NtGetMUIRegistryInfo),
        WIN64_NTGETNEXTPROCESS => Native(NtApi::NtGetNextProcess),
        WIN64_NTGETNEXTTHREAD => Native(NtApi::NtGetNextThread),
        WIN64_NTGETNLSSECTIONPTR => Native(NtApi::NtGetNlsSectionPtr),
        WIN64_NTGETNOTIFICATIONRESOURCEMANAGER => Native(NtApi::NtGetNotificationResourceManager),
        WIN64_NTGETWRITEWATCH => Native(NtApi::NtGetWriteWatch),
        WIN64_NTIMPERSONATEANONYMOUSTOKEN => Native(NtApi::NtImpersonateAnonymousToken),
        WIN64_NTIMPERSONATETHREAD => Native(NtApi::NtImpersonateThread),
        WIN64_NTINITIALIZEENCLAVE => Native(NtApi::NtInitializeEnclave),
        WIN64_NTINITIALIZENLSFILES => Named("NtInitializeNlsFiles"),
        WIN64_NTINITIALIZEREGISTRY => Native(NtApi::NtInitializeRegistry),
        WIN64_NTINITIATEPOWERACTION => Native(NtApi::NtInitiatePowerAction),
        WIN64_NTISSYSTEMRESUMEAUTOMATIC => Named("NtIsSystemResumeAutomatic"),
        WIN64_NTISUILANGUAGECOMITTED => Native(NtApi::NtIsUILanguageComitted),
        WIN64_NTLISTENPORT => Native(NtApi::NtListenPort),
        WIN64_NTLOADDRIVER => Native(NtApi::NtLoadDriver),
        WIN64_NTLOADENCLAVEDATA => Native(NtApi::NtLoadEnclaveData),
        WIN64_NTLOADKEY => Native(NtApi::NtLoadKey),
        WIN64_NTLOADKEY2 => Native(NtApi::NtLoadKey2),
        WIN64_NTLOADKEY3 => Native(NtApi::NtLoadKey3),
        WIN64_NTLOADKEYEX => Native(NtApi::NtLoadKeyEx),
        WIN64_NTLOCKFILE => Native(NtApi::NtLockFile),
        WIN64_NTLOCKPRODUCTACTIVATIONKEYS => Native(NtApi::NtLockProductActivationKeys),
        WIN64_NTLOCKREGISTRYKEY => Native(NtApi::NtLockRegistryKey),
        WIN64_NTLOCKVIRTUALMEMORY => Native(NtApi::NtLockVirtualMemory),
        WIN64_NTMAKEPERMANENTOBJECT => Native(NtApi::NtMakePermanentObject),
        WIN64_NTMAKETEMPORARYOBJECT => Native(NtApi::NtMakeTemporaryObject),
        WIN64_NTMANAGEHOTPATCH => Native(NtApi::NtManageHotPatch),
        WIN64_NTMANAGEPARTITION => Native(NtApi::NtManagePartition),
        WIN64_NTMAPCMFMODULE => Native(NtApi::NtMapCMFModule),
        WIN64_NTMAPUSERPHYSICALPAGES => Native(NtApi::NtMapUserPhysicalPages),
        WIN64_NTMAPVIEWOFSECTIONEX => Native(NtApi::NtMapViewOfSectionEx),
        WIN64_NTMODIFYBOOTENTRY => Native(NtApi::NtModifyBootEntry),
        WIN64_NTMODIFYDRIVERENTRY => Native(NtApi::NtModifyDriverEntry),
        WIN64_NTNOTIFYCHANGEDIRECTORYFILE => Native(NtApi::NtNotifyChangeDirectoryFile),
        WIN64_NTNOTIFYCHANGEDIRECTORYFILEEX => Native(NtApi::NtNotifyChangeDirectoryFileEx),
        WIN64_NTNOTIFYCHANGEKEY => Native(NtApi::NtNotifyChangeKey),
        WIN64_NTNOTIFYCHANGEMULTIPLEKEYS => Native(NtApi::NtNotifyChangeMultipleKeys),
        WIN64_NTNOTIFYCHANGESESSION => Native(NtApi::NtNotifyChangeSession),
        WIN64_NTOPENCPUPARTITION => Native(NtApi::NtOpenCpuPartition),
        WIN64_NTOPENENLISTMENT => Native(NtApi::NtOpenEnlistment),
        WIN64_NTOPENEVENTPAIR => Native(NtApi::NtOpenEventPair),
        WIN64_NTOPENIOCOMPLETION => Native(NtApi::NtOpenIoCompletion),
        WIN64_NTOPENJOBOBJECT => Native(NtApi::NtOpenJobObject),
        WIN64_NTOPENKEYEX => Native(NtApi::NtOpenKeyEx),
        WIN64_NTOPENKEYTRANSACTED => Native(NtApi::NtOpenKeyTransacted),
        WIN64_NTOPENKEYTRANSACTEDEX => Native(NtApi::NtOpenKeyTransactedEx),
        WIN64_NTOPENKEYEDEVENT => Native(NtApi::NtOpenKeyedEvent),
        WIN64_NTOPENMUTANT => Native(NtApi::NtOpenMutant),
        WIN64_NTOPENOBJECTAUDITALARM => Native(NtApi::NtOpenObjectAuditAlarm),
        WIN64_NTOPENPARTITION => Native(NtApi::NtOpenPartition),
        WIN64_NTOPENPRIVATENAMESPACE => Native(NtApi::NtOpenPrivateNamespace),
        WIN64_NTOPENPROCESSTOKEN => Native(NtApi::NtOpenProcessToken),
        WIN64_NTOPENREGISTRYTRANSACTION => Native(NtApi::NtOpenRegistryTransaction),
        WIN64_NTOPENRESOURCEMANAGER => Native(NtApi::NtOpenResourceManager),
        WIN64_NTOPENSEMAPHORE => Native(NtApi::NtOpenSemaphore),
        WIN64_NTOPENSESSION => Native(NtApi::NtOpenSession),
        WIN64_NTOPENSYMBOLICLINKOBJECT => Native(NtApi::NtOpenSymbolicLinkObject),
        WIN64_NTOPENTHREAD => Native(NtApi::NtOpenThread),
        WIN64_NTOPENTIMER => Native(NtApi::NtOpenTimer),
        WIN64_NTOPENTRANSACTION => Native(NtApi::NtOpenTransaction),
        WIN64_NTOPENTRANSACTIONMANAGER => Native(NtApi::NtOpenTransactionManager),
        WIN64_NTPLUGPLAYCONTROL => Native(NtApi::NtPlugPlayControl),
        WIN64_NTPREPREPARECOMPLETE => Native(NtApi::NtPrePrepareComplete),
        WIN64_NTPREPREPAREENLISTMENT => Native(NtApi::NtPrePrepareEnlistment),
        WIN64_NTPREPARECOMPLETE => Native(NtApi::NtPrepareComplete),
        WIN64_NTPREPAREENLISTMENT => Native(NtApi::NtPrepareEnlistment),
        WIN64_NTPRIVILEGECHECK => Native(NtApi::NtPrivilegeCheck),
        WIN64_NTPRIVILEGEOBJECTAUDITALARM => Native(NtApi::NtPrivilegeObjectAuditAlarm),
        WIN64_NTPRIVILEGEDSERVICEAUDITALARM => Native(NtApi::NtPrivilegedServiceAuditAlarm),
        WIN64_NTPROPAGATIONCOMPLETE => Native(NtApi::NtPropagationComplete),
        WIN64_NTPROPAGATIONFAILED => Native(NtApi::NtPropagationFailed),
        WIN64_NTPSSCAPTUREVASPACEBULK => Native(NtApi::NtPssCaptureVaSpaceBulk),
        WIN64_NTPULSEEVENT => Native(NtApi::NtPulseEvent),
        WIN64_NTQUERYAUXILIARYCOUNTERFREQUENCY => Native(NtApi::NtQueryAuxiliaryCounterFrequency),
        WIN64_NTQUERYBOOTENTRYORDER => Native(NtApi::NtQueryBootEntryOrder),
        WIN64_NTQUERYBOOTOPTIONS => Native(NtApi::NtQueryBootOptions),
        WIN64_NTQUERYDEBUGFILTERSTATE => Native(NtApi::NtQueryDebugFilterState),
        WIN64_NTQUERYDIRECTORYFILEEX => Native(NtApi::NtQueryDirectoryFileEx),
        WIN64_NTQUERYDIRECTORYOBJECT => Native(NtApi::NtQueryDirectoryObject),
        WIN64_NTQUERYDRIVERENTRYORDER => Native(NtApi::NtQueryDriverEntryOrder),
        WIN64_NTQUERYEAFILE => Native(NtApi::NtQueryEaFile),
        WIN64_NTQUERYFULLATTRIBUTESFILE => Native(NtApi::NtQueryFullAttributesFile),
        WIN64_NTQUERYINFORMATIONATOM => Native(NtApi::NtQueryInformationAtom),
        WIN64_NTQUERYINFORMATIONBYNAME => Native(NtApi::NtQueryInformationByName),
        WIN64_NTQUERYINFORMATIONCPUPARTITION => Native(NtApi::NtQueryInformationCpuPartition),
        WIN64_NTQUERYINFORMATIONENLISTMENT => Native(NtApi::NtQueryInformationEnlistment),
        WIN64_NTQUERYINFORMATIONJOBOBJECT => Native(NtApi::NtQueryInformationJobObject),
        WIN64_NTQUERYINFORMATIONPORT => Native(NtApi::NtQueryInformationPort),
        WIN64_NTQUERYINFORMATIONRESOURCEMANAGER => Native(NtApi::NtQueryInformationResourceManager),
        WIN64_NTQUERYINFORMATIONTRANSACTION => Native(NtApi::NtQueryInformationTransaction),
        WIN64_NTQUERYINFORMATIONTRANSACTIONMANAGER => {
            Native(NtApi::NtQueryInformationTransactionManager)
        }
        WIN64_NTQUERYINFORMATIONWORKERFACTORY => Native(NtApi::NtQueryInformationWorkerFactory),
        WIN64_NTQUERYINSTALLUILANGUAGE => Native(NtApi::NtQueryInstallUILanguage),
        WIN64_NTQUERYINTERVALPROFILE => Native(NtApi::NtQueryIntervalProfile),
        WIN64_NTQUERYIOCOMPLETION => Native(NtApi::NtQueryIoCompletion),
        WIN64_NTQUERYIORINGCAPABILITIES => Native(NtApi::NtQueryIoRingCapabilities),
        WIN64_NTQUERYLICENSEVALUE => Native(NtApi::NtQueryLicenseValue),
        WIN64_NTQUERYMULTIPLEVALUEKEY => Native(NtApi::NtQueryMultipleValueKey),
        WIN64_NTQUERYMUTANT => Native(NtApi::NtQueryMutant),
        WIN64_NTQUERYOPENSUBKEYS => Native(NtApi::NtQueryOpenSubKeys),
        WIN64_NTQUERYOPENSUBKEYSEX => Native(NtApi::NtQueryOpenSubKeysEx),
        WIN64_NTQUERYPORTINFORMATIONPROCESS => Named("NtQueryPortInformationProcess"),
        WIN64_NTQUERYQUOTAINFORMATIONFILE => Native(NtApi::NtQueryQuotaInformationFile),
        WIN64_NTQUERYSECURITYATTRIBUTESTOKEN => Native(NtApi::NtQuerySecurityAttributesToken),
        WIN64_NTQUERYSECURITYOBJECT => Native(NtApi::NtQuerySecurityObject),
        WIN64_NTQUERYSECURITYPOLICY => Native(NtApi::NtQuerySecurityPolicy),
        WIN64_NTQUERYSEMAPHORE => Native(NtApi::NtQuerySemaphore),
        WIN64_NTQUERYSYMBOLICLINKOBJECT => Native(NtApi::NtQuerySymbolicLinkObject),
        WIN64_NTQUERYSYSTEMENVIRONMENTVALUE => Native(NtApi::NtQuerySystemEnvironmentValue),
        WIN64_NTQUERYSYSTEMENVIRONMENTVALUEEX => Native(NtApi::NtQuerySystemEnvironmentValueEx),
        WIN64_NTQUERYSYSTEMINFORMATIONEX => Native(NtApi::NtQuerySystemInformationEx),
        WIN64_NTQUERYTIMERRESOLUTION => Native(NtApi::NtQueryTimerResolution),
        WIN64_NTQUERYWNFSTATEDATA => Native(NtApi::NtQueryWnfStateData),
        WIN64_NTQUERYWNFSTATENAMEINFORMATION => Native(NtApi::NtQueryWnfStateNameInformation),
        WIN64_NTQUEUEAPCTHREADEX => Native(NtApi::NtQueueApcThreadEx),
        WIN64_NTQUEUEAPCTHREADEX2 => Native(NtApi::NtQueueApcThreadEx2),
        WIN64_NTRAISEEXCEPTION => Native(NtApi::NtRaiseException),
        WIN64_NTRAISEHARDERROR => Native(NtApi::NtRaiseHardError),
        WIN64_NTREADONLYENLISTMENT => Native(NtApi::NtReadOnlyEnlistment),
        WIN64_NTREADVIRTUALMEMORYEX => Native(NtApi::NtReadVirtualMemoryEx),
        WIN64_NTRECOVERENLISTMENT => Native(NtApi::NtRecoverEnlistment),
        WIN64_NTRECOVERRESOURCEMANAGER => Native(NtApi::NtRecoverResourceManager),
        WIN64_NTRECOVERTRANSACTIONMANAGER => Native(NtApi::NtRecoverTransactionManager),
        WIN64_NTREGISTERPROTOCOLADDRESSINFORMATION => {
            Native(NtApi::NtRegisterProtocolAddressInformation)
        }
        WIN64_NTREGISTERTHREADTERMINATEPORT => Native(NtApi::NtRegisterThreadTerminatePort),
        WIN64_NTRELEASEKEYEDEVENT => Native(NtApi::NtReleaseKeyedEvent),
        WIN64_NTRELEASEWORKERFACTORYWORKER => Native(NtApi::NtReleaseWorkerFactoryWorker),
        WIN64_NTREMOVEIOCOMPLETIONEX => Native(NtApi::NtRemoveIoCompletionEx),
        WIN64_NTREMOVEPROCESSDEBUG => Native(NtApi::NtRemoveProcessDebug),
        WIN64_NTRENAMEKEY => Native(NtApi::NtRenameKey),
        WIN64_NTRENAMETRANSACTIONMANAGER => Native(NtApi::NtRenameTransactionManager),
        WIN64_NTREPLACEKEY => Native(NtApi::NtReplaceKey),
        WIN64_NTREPLACEPARTITIONUNIT => Native(NtApi::NtReplacePartitionUnit),
        WIN64_NTREPLYWAITREPLYPORT => Native(NtApi::NtReplyWaitReplyPort),
        WIN64_NTREQUESTPORT => Native(NtApi::NtRequestPort),
        WIN64_NTRESETEVENT => Native(NtApi::NtResetEvent),
        WIN64_NTRESETWRITEWATCH => Native(NtApi::NtResetWriteWatch),
        WIN64_NTRESTOREKEY => Native(NtApi::NtRestoreKey),
        WIN64_NTRESUMEPROCESS => Native(NtApi::NtResumeProcess),
        WIN64_NTREVERTCONTAINERIMPERSONATION => Native(NtApi::NtRevertContainerImpersonation),
        WIN64_NTROLLBACKCOMPLETE => Native(NtApi::NtRollbackComplete),
        WIN64_NTROLLBACKENLISTMENT => Native(NtApi::NtRollbackEnlistment),
        WIN64_NTROLLBACKREGISTRYTRANSACTION => Native(NtApi::NtRollbackRegistryTransaction),
        WIN64_NTROLLBACKTRANSACTION => Native(NtApi::NtRollbackTransaction),
        WIN64_NTROLLFORWARDTRANSACTIONMANAGER => Native(NtApi::NtRollforwardTransactionManager),
        WIN64_NTSAVEKEY => Native(NtApi::NtSaveKey),
        WIN64_NTSAVEKEYEX => Native(NtApi::NtSaveKeyEx),
        WIN64_NTSAVEMERGEDKEYS => Native(NtApi::NtSaveMergedKeys),
        WIN64_NTSECURECONNECTPORT => Native(NtApi::NtSecureConnectPort),
        WIN64_NTSERIALIZEBOOT => Native(NtApi::NtSerializeBoot),
        WIN64_NTSETBOOTENTRYORDER => Native(NtApi::NtSetBootEntryOrder),
        WIN64_NTSETBOOTOPTIONS => Native(NtApi::NtSetBootOptions),
        WIN64_NTSETCACHEDSIGNINGLEVEL => Native(NtApi::NtSetCachedSigningLevel),
        WIN64_NTSETCACHEDSIGNINGLEVEL2 => Native(NtApi::NtSetCachedSigningLevel2),
        WIN64_NTSETCONTEXTTHREAD => Native(NtApi::NtSetContextThread),
        WIN64_NTSETDEBUGFILTERSTATE => Native(NtApi::NtSetDebugFilterState),
        WIN64_NTSETDEFAULTHARDERRORPORT => Native(NtApi::NtSetDefaultHardErrorPort),
        WIN64_NTSETDEFAULTLOCALE => Native(NtApi::NtSetDefaultLocale),
        WIN64_NTSETDEFAULTUILANGUAGE => Native(NtApi::NtSetDefaultUILanguage),
        WIN64_NTSETDRIVERENTRYORDER => Native(NtApi::NtSetDriverEntryOrder),
        WIN64_NTSETEAFILE => Native(NtApi::NtSetEaFile),
        WIN64_NTSETEVENTEX => Named("NtSetEventEx"),
        WIN64_NTSETHIGHEVENTPAIR => Native(NtApi::NtSetHighEventPair),
        WIN64_NTSETHIGHWAITLOWEVENTPAIR => Native(NtApi::NtSetHighWaitLowEventPair),
        WIN64_NTSETIRTIMER => Native(NtApi::NtSetIRTimer),
        WIN64_NTSETINFORMATIONCPUPARTITION => Native(NtApi::NtSetInformationCpuPartition),
        WIN64_NTSETINFORMATIONDEBUGOBJECT => Native(NtApi::NtSetInformationDebugObject),
        WIN64_NTSETINFORMATIONENLISTMENT => Native(NtApi::NtSetInformationEnlistment),
        WIN64_NTSETINFORMATIONIORING => Native(NtApi::NtSetInformationIoRing),
        WIN64_NTSETINFORMATIONJOBOBJECT => Native(NtApi::NtSetInformationJobObject),
        WIN64_NTSETINFORMATIONKEY => Native(NtApi::NtSetInformationKey),
        WIN64_NTSETINFORMATIONRESOURCEMANAGER => Native(NtApi::NtSetInformationResourceManager),
        WIN64_NTSETINFORMATIONSYMBOLICLINK => Native(NtApi::NtSetInformationSymbolicLink),
        WIN64_NTSETINFORMATIONTOKEN => Native(NtApi::NtSetInformationToken),
        WIN64_NTSETINFORMATIONTRANSACTION => Native(NtApi::NtSetInformationTransaction),
        WIN64_NTSETINFORMATIONTRANSACTIONMANAGER => {
            Native(NtApi::NtSetInformationTransactionManager)
        }
        WIN64_NTSETINFORMATIONVIRTUALMEMORY => Native(NtApi::NtSetInformationVirtualMemory),
        WIN64_NTSETINFORMATIONWORKERFACTORY => Native(NtApi::NtSetInformationWorkerFactory),
        WIN64_NTSETINTERVALPROFILE => Native(NtApi::NtSetIntervalProfile),
        WIN64_NTSETIOCOMPLETION => Native(NtApi::NtSetIoCompletion),
        WIN64_NTSETIOCOMPLETIONEX => Native(NtApi::NtSetIoCompletionEx),
        WIN64_NTSETLDTENTRIES => Native(NtApi::NtSetLdtEntries),
        WIN64_NTSETLOWEVENTPAIR => Native(NtApi::NtSetLowEventPair),
        WIN64_NTSETLOWWAITHIGHEVENTPAIR => Native(NtApi::NtSetLowWaitHighEventPair),
        WIN64_NTSETQUOTAINFORMATIONFILE => Native(NtApi::NtSetQuotaInformationFile),
        WIN64_NTSETSECURITYOBJECT => Native(NtApi::NtSetSecurityObject),
        WIN64_NTSETSYSTEMENVIRONMENTVALUE => Native(NtApi::NtSetSystemEnvironmentValue),
        WIN64_NTSETSYSTEMENVIRONMENTVALUEEX => Native(NtApi::NtSetSystemEnvironmentValueEx),
        WIN64_NTSETSYSTEMINFORMATION => Native(NtApi::NtSetSystemInformation),
        WIN64_NTSETSYSTEMPOWERSTATE => Native(NtApi::NtSetSystemPowerState),
        WIN64_NTSETSYSTEMTIME => Native(NtApi::NtSetSystemTime),
        WIN64_NTSETTHREADEXECUTIONSTATE => Native(NtApi::NtSetThreadExecutionState),
        WIN64_NTSETTIMER2 => Native(NtApi::NtSetTimer2),
        WIN64_NTSETTIMEREX => Native(NtApi::NtSetTimerEx),
        WIN64_NTSETTIMERRESOLUTION => Native(NtApi::NtSetTimerResolution),
        WIN64_NTSETUUIDSEED => Native(NtApi::NtSetUuidSeed),
        WIN64_NTSETVOLUMEINFORMATIONFILE => Native(NtApi::NtSetVolumeInformationFile),
        WIN64_NTSETWNFPROCESSNOTIFICATIONEVENT => Native(NtApi::NtSetWnfProcessNotificationEvent),
        WIN64_NTSHUTDOWNSYSTEM => Native(NtApi::NtShutdownSystem),
        WIN64_NTSHUTDOWNWORKERFACTORY => Native(NtApi::NtShutdownWorkerFactory),
        WIN64_NTSIGNALANDWAITFORSINGLEOBJECT => Native(NtApi::NtSignalAndWaitForSingleObject),
        WIN64_NTSINGLEPHASEREJECT => Native(NtApi::NtSinglePhaseReject),
        WIN64_NTSTARTPROFILE => Native(NtApi::NtStartProfile),
        WIN64_NTSTOPPROFILE => Native(NtApi::NtStopProfile),
        WIN64_NTSUBMITIORING => Native(NtApi::NtSubmitIoRing),
        WIN64_NTSUBSCRIBEWNFSTATECHANGE => Native(NtApi::NtSubscribeWnfStateChange),
        WIN64_NTSUSPENDPROCESS => Native(NtApi::NtSuspendProcess),
        WIN64_NTSUSPENDTHREAD => Native(NtApi::NtSuspendThread),
        WIN64_NTSYSTEMDEBUGCONTROL => Native(NtApi::NtSystemDebugControl),
        WIN64_NTTERMINATEENCLAVE => Native(NtApi::NtTerminateEnclave),
        WIN64_NTTERMINATEJOBOBJECT => Native(NtApi::NtTerminateJobObject),
        WIN64_NTTESTALERT => Native(NtApi::NtTestAlert),
        WIN64_NTTHAWREGISTRY => Native(NtApi::NtThawRegistry),
        WIN64_NTTHAWTRANSACTIONS => Native(NtApi::NtThawTransactions),
        WIN64_NTTRACECONTROL => Native(NtApi::NtTraceControl),
        WIN64_NTTRANSLATEFILEPATH => Native(NtApi::NtTranslateFilePath),
        WIN64_NTUMSTHREADYIELD => Native(NtApi::NtUmsThreadYield),
        WIN64_NTUNLOADDRIVER => Native(NtApi::NtUnloadDriver),
        WIN64_NTUNLOADKEY => Native(NtApi::NtUnloadKey),
        WIN64_NTUNLOADKEY2 => Native(NtApi::NtUnloadKey2),
        WIN64_NTUNLOADKEYEX => Native(NtApi::NtUnloadKeyEx),
        WIN64_NTUNLOCKFILE => Native(NtApi::NtUnlockFile),
        WIN64_NTUNLOCKVIRTUALMEMORY => Native(NtApi::NtUnlockVirtualMemory),
        WIN64_NTUNMAPVIEWOFSECTIONEX => Native(NtApi::NtUnmapViewOfSectionEx),
        WIN64_NTUNSUBSCRIBEWNFSTATECHANGE => Native(NtApi::NtUnsubscribeWnfStateChange),
        WIN64_NTUPDATEWNFSTATEDATA => Native(NtApi::NtUpdateWnfStateData),
        WIN64_NTVDMCONTROL => Native(NtApi::NtVdmControl),
        WIN64_NTWAITFORALERTBYTHREADID => Native(NtApi::NtWaitForAlertByThreadId),
        WIN64_NTWAITFORDEBUGEVENT => Native(NtApi::NtWaitForDebugEvent),
        WIN64_NTWAITFORKEYEDEVENT => Native(NtApi::NtWaitForKeyedEvent),
        WIN64_NTWAITFORWORKVIAWORKERFACTORY => Named("NtWaitForWorkViaWorkerFactory"),
        WIN64_NTWAITHIGHEVENTPAIR => Native(NtApi::NtWaitHighEventPair),
        WIN64_NTWAITLOWEVENTPAIR => Native(NtApi::NtWaitLowEventPair),
        _ => return None,
    })
}
