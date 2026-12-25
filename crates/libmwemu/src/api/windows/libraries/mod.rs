use std::borrow::Cow;

use rs_header::pe::PeLoader;

use crate::api::abi::windows::CallingConvention::{Cdecl, Stdcall};
use crate::api::abi::windows::WindowsAbi::WinApi;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::winapi::catalog::{
    Advapi32, Bcrypt, Cabinet, Catalog, ComCtl32, Kernel32, Library, Msvcrt, Ntdll, Ole32,
    OleAut32, WindowsApi,
};
use crate::winapi::common::{self, crt, seh4};
use crate::winapi::libraries::ole32::runtime::{context, stream, task_allocator};
use crate::winapi::policy::{self, ApiRoute};
use crate::winapi::{registry, signatures, winapi32, winapi64};

pub mod advapi32;
pub mod bcrypt;
mod cabinet;
pub mod comctl32;
pub mod crypt32;
pub mod dnsapi;
pub mod gdi32;
pub mod gdiplus;
pub mod http;
pub mod kernel32;
mod mfc42u;
pub(crate) mod mscoree;
pub mod msvcrt;
pub(crate) mod ntdll;
pub mod ole32;
pub mod oleaut32;
pub mod shell32;
pub(crate) mod shfolder;
pub mod shlwapi;
pub mod urlmon;
pub mod user32;
pub mod uxtheme;
pub(crate) mod version;
pub mod winhttp;
pub mod wininet;
pub mod ws2_32;

pub(super) fn catalog(arch: Arch) -> Catalog {
    let mut catalog = Catalog::default();
    for group in [
        advapi32::accounts::EXPORTS,
        advapi32::crypto::EXPORTS,
        advapi32::registry_api::EXPORTS,
        advapi32::security::EXPORTS,
        advapi32::services::EXPORTS,
        advapi32::system::EXPORTS,
        advapi32::tokens::EXPORTS,
        advapi32::tracing::EXPORTS,
        bcrypt::dispatch::EXPORTS,
        cabinet::EXPORTS,
        comctl32::EXPORTS,
        common::files::legacy::KERNEL_ONLY,
        common::files::lz::EXPORTS,
        common::iphlpapi::EXPORTS,
        common::ntdll::ETW,
        common::ntdll::EXPORTS,
        common::paths::cch::EXPORTS,
        common::process::KERNEL_ONLY,
        crypt32::dispatch::EXPORTS,
        dnsapi::EXPORTS,
        gdi32::EXPORTS,
        gdiplus::EXPORTS,
        kernel32::CDECL_BASE,
        kernel32::FOR_CALLER,
        kernel32::KERNELBASE,
        kernel32::KERNEL_ONLY,
        kernel32::system::multimedia_timer::EXPORTS,
        msvcrt::LEGACY,
        mscoree::EXPORTS,
        ntdll::EXPORTS,
        ntdll::file::EXPORTS,
        ntdll::loader::EXPORTS,
        ntdll::misc::EXPORTS,
        ntdll::string::EXPORTS,
        ntdll::sync::EXPORTS,
        ole32::dispatch::marshaling::EXPORTS,
        ole32::dispatch::objects::EXPORTS,
        ole32::dispatch::runtime::EXPORTS,
        ole32::dispatch::runtime::WINRT,
        ole32::dispatch::storage::EXPORTS,
        oleaut32::dispatch::EXPORTS,
        shell32::filesystem::EXPORTS,
        shell32::launch::EXPORTS,
        shell32::objects::EXPORTS,
        shell32::ui::EXPORTS,
        shfolder::EXPORTS,
        shlwapi::EXPORTS,
        urlmon::EXPORTS,
        user32::dispatch::clipboard::EXPORTS,
        user32::dispatch::dde::EXPORTS,
        user32::dispatch::dialogs::EXPORTS,
        user32::dispatch::graphics::EXPORTS,
        user32::dispatch::input::EXPORTS,
        user32::dispatch::menus::EXPORTS,
        user32::dispatch::messages::EXPORTS,
        user32::dispatch::strings_format::EXPORTS,
        user32::dispatch::system::EXPORTS,
        user32::dispatch::windowing::EXPORTS,
        uxtheme::EXPORTS,
        winhttp::EXPORTS,
        wininet::EXPORTS,
        ws2_32::EXPORTS,
    ] {
        catalog.add(group);
    }
    catalog.add(common::memory_ops::EXPORTS);
    catalog.share(Library::Kernel32, common::memory_ops::EXPORTS);
    catalog.share(Library::KernelBase, common::memory_ops::EXPORTS);
    for group in [
        common::completion::win32::EXPORTS,
        common::files::EXPORTS,
        common::files::information::EXPORTS,
        common::files::mutation::EXPORTS,
        common::files::names::EXPORTS,
        common::files::search::EXPORTS,
        common::files::volume::EXPORTS,
        common::handles::EXPORTS,
        common::handles::OBJECTS,
        common::ipc::EXPORTS,
        common::memory::EXPORTS,
        common::modules::EXPORTS,
        common::paths::legacy::EXPORTS,
        common::process::EXPORTS,
        common::process::SYSTEM,
        common::resources::EXPORTS,
        common::sections::EXPORTS,
        common::security::EXPORTS,
        common::shell_strings::SYSTEM,
        common::strings::CHARACTERS,
        common::strings::EXPORTS,
        common::threads::EXPORTS,
        common::wait::EXPORTS,
        kernel32::CDECL,
        kernel32::EXPORTS,
        kernel32::UNSUPPORTED,
        kernel32::atoms::SYSTEM,
        kernel32::environment::EXPORTS,
        kernel32::file_time::SYSTEM,
        kernel32::locale::SYSTEM,
        kernel32::profile::SYSTEM,
        kernel32::strings_nls::strsafe::SYSTEM,
        kernel32::sync::SYSTEM,
        version::EXPORTS,
    ] {
        catalog.add(group);
        catalog.share(Library::KernelBase, group);
    }
    catalog.add(common::heap::EXPORTS);
    catalog.share(Library::KernelBase, common::heap::EXPORTS);
    catalog.share(Library::Ntdll, common::heap::EXPORTS);
    catalog.add(common::crt::EXPORTS);
    catalog.share(Library::Ntdll, common::crt::EXPORTS);
    catalog.share(Library::Ucrt, common::crt::EXPORTS);
    catalog.add(common::crt::MEMORY);
    catalog.share(Library::Ntdll, common::crt::MEMORY);
    catalog.share(Library::Ucrt, common::crt::MEMORY);
    catalog.share(Library::Msvcr110, common::crt::MEMORY);
    catalog.alias(Library::Ntdll, Kernel32::RtlPcToFileHeader);
    catalog.add(common::modules::IMAGE_HELPERS);
    catalog.share(Library::ImageHlp, common::modules::IMAGE_HELPERS);
    catalog.share(Library::Vcruntime140, common::crt::MEMORY);
    catalog.add(common::ntdll::COUNTED_STRINGS);
    catalog.share(Library::Ntoskrnl, common::ntdll::COUNTED_STRINGS);
    for group in [
        common::crt::SETTINGS,
        common::crt_arguments::EXPORTS,
        common::crt_callbacks::EXPORTS,
        common::crt_environment::EXPORTS,
        common::crt_stdio::EXPORTS,
        msvcrt::EXPORTS,
        msvcrt::math::EXPORTS,
        msvcrt::strings::bounded::EXPORTS,
        msvcrt::strings::character::EXPORTS,
        msvcrt::strings::floating::EXPORTS,
        msvcrt::strings::integer::EXPORTS,
        msvcrt::strings::text::EXPORTS,
        msvcrt::strings::tokens::EXPORTS,
        msvcrt::strings::units::EXPORTS,
        msvcrt::strings::wide_search::EXPORTS,
    ] {
        catalog.add(group);
        catalog.share(Library::Ucrt, group);
    }
    for group in [
        common::files::BASE_ONLY,
        common::files::mutation::BASE_ONLY,
        common::files::names::BASE_ONLY,
        common::files::search::BASE_ONLY,
        common::resources::BASE_ONLY,
        common::shell_strings::BASE_ONLY,
    ] {
        catalog.share(Library::KernelBase, group);
    }
    // Current ole32 forwards these exports through the core COM API set.
    catalog.share(
        Library::Combase,
        &[
            Ole32::CoCreateGuid,
            Ole32::CoCreateInstance,
            Ole32::CoCreateInstanceEx,
            Ole32::CoCreateInstanceFromApp,
            Ole32::CoInitializeEx,
            Ole32::CoGetMalloc,
            Ole32::CoGetContextToken,
            Ole32::CoTaskMemAlloc,
            Ole32::CoTaskMemFree,
            Ole32::CoTaskMemRealloc,
            Ole32::CoUninitialize,
            Ole32::CreateStreamOnHGlobal,
            Ole32::GetHGlobalFromStream,
        ],
    );
    catalog.share(Library::Ucrt, common::crt_signals::EXPORTS);

    catalog.add(common::threads::CRT_TERMINATION);
    catalog.add(registry::ADVAPI_ONLY);
    catalog.add(registry::EXPORTS);
    for provider in [Library::Kernel32, Library::KernelBase] {
        catalog.alias(provider, Msvcrt::_initterm);
        catalog.alias(provider, Msvcrt::_initterm_e);
        catalog.add(&[WindowsApi::special(
            provider,
            "__chkstk",
            kernel32::sync::stack_probe,
        )]);
        catalog.share(provider, registry::EXPORTS);
    }
    catalog.alias(Library::CryptBase, Advapi32::SystemFunction036);
    catalog.alias(Library::BcryptPrimitives, Bcrypt::ProcessPrng);
    catalog.alias(Library::Kernel32, Advapi32::CryptCreateHash);
    catalog.add(&[
        WindowsApi::special(Library::Mscoree, "_CorExeMain", |emu, _| {
            mscoree::entry(emu)
        }),
        WindowsApi::unsupported(Library::Msvcrt, "_CxxThrowException", WinApi(Stdcall)),
        WindowsApi::unsupported(Library::Ucrt, "_CxxThrowException", WinApi(Stdcall)),
        WindowsApi::unsupported(Library::Ucrt, "_putch", WinApi(Cdecl)),
        WindowsApi::unsupported(Library::Ucrt, "system", WinApi(Cdecl)),
        WindowsApi::unsupported(Library::Msvcrt, "signal", WinApi(Cdecl)),
    ]);
    if arch == Arch::X86 {
        catalog.add(winapi32::libgcc::EXPORTS);
        catalog.add(mfc42u::EXPORTS);
        catalog.add(ntdll::X86);
        catalog.add(msvcrt::X86);
        for library in [
            Library::Ntdll,
            Library::Msvcrt,
            Library::Ucrt,
            Library::Vcruntime140,
        ] {
            catalog.add(&[WindowsApi::special(library, seh4::API, seh4::invoke)]);
        }
        catalog.alias(Library::Ucrt, Msvcrt::_ftol);
    }
    if arch.is_64bits() {
        catalog.add(winapi64::ntdll::DYNAMIC_TABLES);
        catalog.add(winapi64::ntdll::GROWABLE_TABLES);
        for provider in [Library::Kernel32, Library::KernelBase] {
            for api in winapi64::ntdll::DYNAMIC_TABLES {
                catalog.add(&[api.with_library(provider)]);
            }
        }
    }
    if arch.is_x64() {
        catalog.add(winapi64::ntdll::X64);
        for provider in [Library::Kernel32, Library::KernelBase] {
            for api in [
                Ntdll::__C_specific_handler,
                Ntdll::RtlUnwind,
                Ntdll::RtlUnwindEx,
            ] {
                catalog.add(&[api.with_library(provider)]);
            }
        }
    }
    if arch.is_aarch64() {
        catalog.add(common::crt::ARM64);
        catalog.share(Library::Ucrt, common::crt::ARM64);
        for library in [Library::Kernel32, Library::KernelBase] {
            catalog.add(&[WindowsApi::unsupported(
                library,
                "UnhandledExceptionFilter",
                WinApi(Stdcall),
            )]);
        }
    } else {
        catalog.add(msvcrt::X87);
    }
    catalog
}

pub(crate) fn gateway_by_import(emu: &mut Emu, dll: &str, api: &str, address: u64) {
    if emu.api_policy.stopped() {
        return;
    }
    let dll = dll.trim();
    let dll = if dll.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(dll.to_ascii_lowercase())
    } else {
        Cow::Borrowed(dll)
    };
    let library = dll.trim_end_matches(".dll");
    // Stable public ordinals for imports without a mapped export directory.
    let api = match (library, api.trim()) {
        ("cabinet", "#40") => Cabinet::CreateDecompressor.name,
        ("cabinet", "#43") => Cabinet::Decompress.name,
        ("cabinet", "#45") => Cabinet::CloseDecompressor.name,
        ("comctl32", "#17") => ComCtl32::InitCommonControls.name,
        ("oleaut32", "#2") => OleAut32::SysAllocString.name,
        ("oleaut32", "#4") => OleAut32::SysAllocStringLen.name,
        ("oleaut32", "#6") => OleAut32::SysFreeString.name,
        ("oleaut32", "#7") => OleAut32::SysStringLen.name,
        ("oleaut32", "#8") => OleAut32::VariantInit.name,
        ("oleaut32", "#9") => OleAut32::VariantClear.name,
        (_, name) => name,
    };
    policy::enter_gateway(emu, &dll, api, address, ApiRoute::Import);
    if crt::is_universal_library(library) || library == "msvcrt" {
        dispatch_named(library, api, address, emu);
    } else if matches!(library, "kernel32" | "ntdll" | "kernelbase") || !invoke(library, api, emu) {
        dispatch_import(&dll, api, address, emu);
    }
    policy::finish_call(emu);
}

pub(crate) fn import_address(emu: &mut Emu, dll: &str, api: &str) -> u64 {
    let indexes = &emu.export_indexes;
    if let Some(address) = indexes
        .imports
        .get(dll)
        .and_then(|exports| exports.get(api))
    {
        return *address;
    }
    let resolved = emu.resolve_api_name_in_module(dll, api);
    // A PEB walk can observe guest edits that do not change the export registry.
    if resolved != 0 && !emu.export_indexes.is_empty() {
        emu.export_indexes
            .imports
            .entry(dll.to_owned())
            .or_default()
            .insert(api.to_owned(), resolved);
    }
    resolved
}

fn dispatch_import(dll: &str, api: &str, address: u64, emu: &mut Emu) {
    let resolved = import_address(emu, dll, api);
    if resolved != 0
        && (emu.cfg.arch.is_64bits() || u32::try_from(resolved).is_ok())
        && let Some(map) = emu.maps.get_addr_name(resolved).map(str::to_owned)
    {
        dispatch_map(resolved, &map, emu);
        return;
    }
    let library = dll.trim_end_matches(".dll");
    if matches!(library, "kernel32" | "kernelbase" | "ntdll") {
        dispatch_named(library, api, address, emu);
    } else {
        policy::unsupported(emu, dll, api, address);
    }
}

pub(crate) fn gateway_by_address(address: u64, name: &str, emu: &mut Emu) {
    if emu.api_policy.stopped() {
        return;
    }
    let library = policy::library_from_map(name);
    policy::enter_gateway(emu, library, "", address, ApiRoute::Gateway);
    dispatch_map(address, name, emu);
    policy::finish_call(emu);
}

fn dispatch_map(address: u64, name: &str, emu: &mut Emu) {
    if emu.cfg.arch.is_x64() {
        emu.regs_mut().sanitize64();
    } else if !emu.cfg.arch.is_64bits() {
        emu.regs_mut().sanitize32();
    }
    let library = policy::library_from_map(name);
    match name {
        context::HOOK_MAP => context::invoke(emu, address),
        stream::HOOK_MAP => stream::invoke(emu, address),
        task_allocator::HOOK_MAP => task_allocator::invoke(emu, address),
        "not_loaded" => {
            let api = if emu.cfg.arch.is_64bits() {
                emu.pe64.as_ref().map(|pe| pe.import_addr_to_name(address))
            } else {
                emu.pe32
                    .as_ref()
                    .map(|pe| pe.import_addr_to_name(address as u32))
            };
            policy::unsupported(emu, library, api.as_deref().unwrap_or(""), address);
        }
        "kernel32.rdata"
        | "kernelbase.rdata"
        | "ole32.rdata"
        | "gdi32.rdata"
        | "vcruntime140fothk"
        | "msvcrtfothk"
        | "ntoskrnlPAGE"
        | winapi64::msvcrt::SYNTHETIC_TEXT => {
            gateway(library, address, emu);
        }
        _ if name.ends_with(".text") || crt::is_universal_section(library, name) => {
            gateway(library, address, emu);
        }
        _ => {
            let api = qualified_name(emu, address);
            let api = api.rsplit('!').next().unwrap_or(&api);
            policy::unsupported(emu, library, api, address);
        }
    }
}

fn qualified_name(emu: &mut Emu, address: u64) -> String {
    if emu.cfg.arch.is_64bits() {
        winapi64::kernel32::guess_api_name(emu, address)
    } else {
        winapi32::kernel32::guess_api_name(emu, address as u32)
    }
}

fn gateway(library: &str, address: u64, emu: &mut Emu) {
    if let Some(provider) = Library::from_name(library)
        && let Some(export) = emu.export_indexes.binding(provider, address, emu.cfg.arch)
    {
        export.invoke_guest(emu);
        return;
    }
    let qualified = qualified_name(emu, address);
    let api = qualified.rsplit('!').next().unwrap_or(&qualified);
    dispatch_named(library, api, address, emu)
}

fn invoke(library: &str, api: &str, emu: &mut Emu) -> bool {
    let Some(provider) = Library::from_name(library) else {
        return false;
    };

    if let Some(export) = provider.resolve(api, emu.cfg.arch) {
        export.invoke_guest(emu);
        return true;
    }
    false
}

fn dispatch_named(library: &str, api: &str, address: u64, emu: &mut Emu) {
    if invoke(library, api, emu) {
        return;
    }
    let library = if crt::is_universal_library(library) {
        "ucrtbase"
    } else {
        library
    };
    // A DLL-wide default only applies to known exports. An unknown x86 call
    // must still satisfy the policy's stack cleanup rules.
    if let Some(signature) = signatures::lookup(library, api) {
        let call = WinApi(signature.convention);
        policy::unsupported_with_abi(emu, library, api, address, call);
    } else {
        policy::unsupported(emu, library, api, address);
    }
}
