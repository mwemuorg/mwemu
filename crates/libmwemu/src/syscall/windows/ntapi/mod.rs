//! NT services shared by the x86 and x64 system call gateways.

use super::syscall64;
use crate::api::abi::windows::WindowsAbi;
use crate::api::windows::common::{files, memory as memory_api, ntdll, object_manager, threads};
use crate::emu::Emu;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::libraries::kernel32::file_time::nt_performance;
use crate::windows::constants::errors::{STATUS_NOT_SUPPORTED, STATUS_SUCCESS};

mod io;
mod ksec;
pub(super) mod nls;
pub mod ntapi32;
pub(crate) mod system;
pub(crate) mod wnf;

/// A guest syscall stub cleans its own stack. Both ABIs share the same service contract.
pub(super) fn dispatch(service: NtApi, emu: &mut Emu, call: WindowsAbi) -> bool {
    match service {
        NtApi::NtApphelpCacheControl => call.set_return(emu, STATUS_NOT_SUPPORTED),
        NtApi::NtDeviceIoControlFile => io::device_io_control_file(emu, call),
        NtApi::NtFlushInstructionCache => {
            service.layout(call).invoke(emu, memory_api::nt_flush_cache)
        }
        NtApi::NtGetMUIRegistryInfo => nls::mui_registry_info(emu, call),
        NtApi::NtGetNlsSectionPtr => nls::nt_get_nls_section_ptr(emu, call),
        NtApi::NtIsUILanguageComitted => call.set_return(emu, STATUS_SUCCESS),
        NtApi::NtManageHotPatch => service.layout(call).invoke(emu, ntdll::manage_hot_patch),
        NtApi::NtMapViewOfSection => syscall64::memory::nt_map_view_of_section(emu, call),
        NtApi::NtOpenDirectoryObject => service
            .layout(call)
            .invoke(emu, |emu, call| object_manager::open(emu, call, false)),
        NtApi::NtOpenFile | NtApi::NtCreateFile => {
            io::open_file(emu, call, service == NtApi::NtOpenFile)
        }
        NtApi::NtOpenSection => syscall64::memory::nt_open_section(emu, call),
        NtApi::NtOpenSymbolicLinkObject => service
            .layout(call)
            .invoke(emu, |emu, call| object_manager::open(emu, call, true)),
        NtApi::NtOpenThreadToken => service.layout(call).invoke(emu, threads::open_thread_token),
        NtApi::NtQueryAttributesFile => io::query_attributes(emu, call),
        NtApi::NtQueryDefaultLocale => nls::query_language(emu, call, true),
        NtApi::NtQueryDirectoryFile => service.layout(call).invoke(emu, |emu, call| {
            files::native_query_directory(emu, call, false)
        }),
        NtApi::NtQueryDirectoryFileEx => service.layout(call).invoke(emu, |emu, call| {
            files::native_query_directory(emu, call, true)
        }),
        NtApi::NtQueryInformationFile => service.layout(call).invoke(emu, files::native_query_file),
        NtApi::NtQueryInstallUILanguage | NtApi::NtQueryDefaultUILanguage => {
            nls::query_language(emu, call, false)
        }
        NtApi::NtQueryLicenseValue => system::query_license_value(emu, call),
        NtApi::NtQueryPerformanceCounter => service.layout(call).invoke(emu, nt_performance),
        NtApi::NtQuerySecurityAttributesToken => {
            syscall64::process::nt_query_security_attributes_token(emu, call)
        }
        NtApi::NtQuerySymbolicLinkObject => {
            service.layout(call).invoke(emu, object_manager::query_link)
        }
        NtApi::NtQuerySystemInformation => service
            .layout(call)
            .invoke(emu, system::query_system_information),
        NtApi::NtQuerySystemInformationEx => system::query_system_information_ex(emu, call),
        NtApi::NtQueryVirtualMemory => syscall64::memory::nt_query_virtual_memory(emu, call),
        NtApi::NtQueryWnfStateData => wnf::query_state_data(emu, call),
        NtApi::NtReadFile => service
            .layout(call)
            .invoke(emu, |emu, call| files::nt_transfer_file(emu, call, false)),
        NtApi::NtSetInformationFile => service.layout(call).invoke(emu, files::native_set_file),
        NtApi::NtSetInformationProcess => syscall64::process::set_information_process(emu, call),
        NtApi::NtSubscribeWnfStateChange => wnf::subscribe(emu, call),
        NtApi::NtTerminateProcess => syscall64::process::nt_terminate_process(emu, call),
        // No user APCs are pending in this model.
        NtApi::NtTestAlert => call.set_return(emu, STATUS_SUCCESS),
        NtApi::NtTraceEvent => syscall64::trace_event(emu, call),
        NtApi::NtUnsubscribeWnfStateChange => wnf::unsubscribe(emu, call),
        NtApi::NtWriteFile => service
            .layout(call)
            .invoke(emu, |emu, call| files::nt_transfer_file(emu, call, true)),
        _ => return false,
    }
    true
}
