use std::iter;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::windows::Continuation;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::emu::loaders::pe_stub_exports::get_stub_exports;
use crate::maps::virtual_memory::MemoryKind;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::guest_files::{self, GuestFileRead};
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::common::ntdll::read_unicode_string;
use crate::winapi::common::{file_names, strings};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use crate::windows::constants::process::*;
use crate::windows::constants::system::SYSTEM_DIRECTORY;
use crate::windows::peb::{peb32, peb64};

fn starts_with_ignore_ascii_case(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

pub(crate) fn is_api_set_contract(module: &str) -> bool {
    let name = module.trim();
    starts_with_ignore_ascii_case(name, "api-ms-win-")
        || starts_with_ignore_ascii_case(name, "ext-ms-")
}

pub(crate) fn is_core_com_contract(module: &str) -> bool {
    starts_with_ignore_ascii_case(module, "api-ms-win-core-com-l1-")
}

pub(crate) fn is_core_winrt_contract(module: &str) -> bool {
    starts_with_ignore_ascii_case(module, "api-ms-win-core-winrt-l1-")
}

/// DLLs implementing an API set contract, the host first. ntdll's ApiSet
/// schema (a per-build binary blob) is the authoritative mapping, but the
/// prefixes are stable across builds.
pub(crate) fn api_set_hosts(contract: &str) -> &'static [&'static str] {
    let contract = contract.trim();
    let prefix = |p: &str| starts_with_ignore_ascii_case(contract, p);
    if prefix("api-ms-win-crt-") {
        &["ucrtbase.dll", "msvcp_win.dll", "kernelbase.dll"]
    } else if is_core_winrt_contract(contract) {
        &["combase.dll"]
    } else if is_core_com_contract(contract) {
        &["combase.dll", "ole32.dll"]
    } else if prefix("api-ms-win-core-rtlsupport-") || prefix("api-ms-win-core-apiquery-") {
        // RtlCompareMemory, RtlUnwind, RtlCaptureContext, ApiSetQueryApiSetPresence
        &["ntdll.dll", "kernelbase.dll"]
    } else if prefix("api-ms-win-shcore-") {
        &["shcore.dll", "kernelbase.dll"]
    } else if prefix("api-ms-win-eventing-") {
        // ETW user-mode helpers live in ntdll; advapi32 for legacy callers
        &["ntdll.dll", "kernelbase.dll", "advapi32.dll"]
    } else if prefix("api-ms-win-security-") {
        &["sechost.dll", "advapi32.dll", "kernelbase.dll"]
    } else if prefix("api-ms-win-service-") {
        &["sechost.dll", "kernelbase.dll"]
    } else {
        &["kernelbase.dll", "kernel32.dll"]
    }
}

pub(crate) fn normalize_library_name(libname: &str, allow_exe_suffix: bool) -> Option<String> {
    // Guest paths use Windows separators even when the host is Unix.
    // Only the basename is looked up inside the host maps folder.
    let mut dll = libname
        .trim()
        .rsplit(['\\', '/'])
        .next()?
        .to_ascii_lowercase();
    if dll.is_empty() || dll.contains(':') {
        return None;
    }

    if allow_exe_suffix {
        if !dll.ends_with(".dll") && !dll.ends_with(".exe") {
            dll.push_str(".dll");
        }
    } else if !dll.ends_with(".dll") {
        dll.push_str(".dll");
    }

    Some(dll)
}

pub(crate) fn module_stem(module: &str) -> &str {
    let module = module.trim();
    let leaf = module
        .rsplit_once(['\\', '/'])
        .map_or(module, |(_, leaf)| leaf);
    match leaf.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("dll") => stem,
        _ => leaf,
    }
}

pub(crate) fn module_name_matches(flink_mod: &str, want: &str) -> bool {
    module_stem(flink_mod).eq_ignore_ascii_case(module_stem(want))
}

/// Prefer the requested DLL, then try API-set hosts in loader order.
/// Only images without an export index need the architecture-specific PEB walk.
pub(crate) fn resolve_import(
    emu: &mut Emu,
    module: &str,
    name: &str,
    scan_peb: fn(&mut Emu, &str, &str) -> u64,
) -> u64 {
    let indexed = !emu.export_indexes.is_empty();
    if !indexed && emu.maps.get_map_by_name("peb").is_none() {
        return 0;
    }
    let module = module.trim();
    let hosts = if is_api_set_contract(module) {
        api_set_hosts(module)
    } else {
        &[]
    };
    for provider in iter::once(module).chain(hosts.iter().copied()) {
        let address = if indexed {
            emu.export_indexes.resolve_name_in_module(provider, name)
        } else {
            scan_peb(emu, provider, name)
        };
        if address != 0 {
            return address;
        }
    }
    0
}

fn image_base(emu: &Emu, pc: u64) -> Option<u64> {
    emu.maps
        .allocation_at(pc)
        .filter(|allocation| allocation.kind == MemoryKind::Image)
        .map(|allocation| allocation.base)
}

fn pc_to_file_header(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [pc, output] = call.args(emu)?;
    let base = image_base(emu, pc).unwrap_or(0);
    log_api!(emu, "pc={pc:#x} base_of_image={output:#x} => {base:#x}");
    if !writable_pointer(emu, output) || !write_pointer(emu, output, base) {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(base))
}

fn module_base(emu: &mut Emu, name_ptr: u64, wide: bool, from_address: bool) -> Option<u64> {
    if name_ptr == 0 {
        return (emu.base != 0).then_some(emu.base);
    }
    if from_address {
        return image_base(emu, name_ptr);
    }
    let name = file_names::read_path(emu, name_ptr, wide).ok()?;
    find_loaded_module(emu, &name)
}

fn find_loaded_module(emu: &mut Emu, name: &str) -> Option<u64> {
    let name = normalize_library_name(name, true)?;
    if let Some(module) = emu.export_indexes.get_by_name(&name) {
        return Some(module.base);
    }
    let map_name = format!("{}.pe", name.strip_suffix(".dll").unwrap_or(&name));
    if let Some(base) = emu
        .maps
        .get_mem2(&name)
        .map(|map| map.get_base())
        .or_else(|| emu.maps.get_mem2(&map_name).map(|map| map.get_base()))
    {
        return Some(base);
    }
    emu.maps.get_mem2("peb")?;
    if emu.cfg.arch.is_64bits() {
        peb64::get_module_base(&name, emu)
    } else {
        peb32::get_module_base(&name, emu)
    }
}

fn get_module_handle(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let flags = if extended { call.arg_u32(emu, 0)? } else { 0 };
    let name = call.arg(emu, usize::from(extended))?;
    let output = if extended { call.arg(emu, 2)? } else { 0 };
    let allowed = GET_MODULE_HANDLE_EX_FLAG_PIN
        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT
        | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS;
    let incompatible = GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let valid_output = !extended || (output != 0 && writable_pointer(emu, output));
    let result = if flags & !allowed != 0
        || flags & incompatible == incompatible
        || flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0 && name == 0
        || !valid_output
    {
        Err(ERROR_INVALID_PARAMETER)
    } else {
        module_base(
            emu,
            name,
            wide,
            flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0,
        )
        .ok_or(ERROR_MOD_NOT_FOUND)
    };
    let base = match result {
        Ok(base) => base,
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    if extended && valid_output {
        write_pointer(emu, output, base);
    }
    log_api!(
        emu,
        "name/address=0x{:x} flags=0x{:x} => 0x{:x}",
        name,
        flags,
        base
    );
    Ok(ApiExit::Return(if extended {
        (base != 0) as u64
    } else {
        base
    }))
}

fn system_dll_path(emu: &Emu, name: &str) -> String {
    let dir = emu.cfg.system_directory.trim_end_matches(['\\', '/']);
    format!(r"{dir}\{name}")
}

/// Guest path of a loaded module; NULL identifies the main image.
pub fn module_path(emu: &Emu, handle: u64) -> Option<String> {
    if handle == 0 || handle == emu.base {
        return Some(main_module_path(emu));
    }
    if let Some(path) = emu.guest_dll_path(handle) {
        return Some(path.to_owned());
    }
    let module = emu.export_indexes.get_by_base(handle)?;
    let name = normalize_library_name(&module.module_name, true)?;
    Some(system_dll_path(emu, &name))
}

pub fn main_module_path(emu: &Emu) -> String {
    if let Some(child) = &emu.windows_child {
        return child.image.clone();
    }
    format!("C:\\{}", emu.cfg.exe_name)
}

fn get_module_file_name(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)? as usize;
    let path = module_path(emu, handle);
    log_api!(
        emu,
        "module=0x{:x} output=0x{:x} capacity={} => {:?}",
        handle,
        output,
        capacity,
        path
    );
    let result = path.ok_or(ERROR_MOD_NOT_FOUND).and_then(|path| {
        if capacity == 0 {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        let encoding = file_names::encoding(emu, wide);
        let mut bytes = encoding.encode(&path.encode_utf16().collect::<Vec<_>>());
        let width = encoding.width();
        let length = bytes.len() / width;
        let count = length.min(capacity - 1);
        bytes.truncate(count * width);
        bytes.resize(bytes.len() + width, 0);
        if output == 0 || !emu.maps.write_bytes(output, &bytes) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if length >= capacity {
            emu.set_last_error(ERROR_INSUFFICIENT_BUFFER);
            Ok(capacity as u64)
        } else {
            Ok(count as u64)
        }
    });
    let result = match result {
        Ok(length) => length,
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    Ok(ApiExit::Return(result))
}

fn image_nt_header(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let base = call.arg(emu, 0)?;
    let nt = emu.pe_nt_header(base).unwrap_or(0);
    log_api!(emu, "base={base:#x} => {nt:#x}");
    Ok(ApiExit::Return(nt))
}

windows_exports! {
    DbgHelp, IMAGE_HELPERS, {
        ImageNtHeader => image_nt_header(),
    }
}

windows_exports! {
    Kernel32, EXPORTS, {
        DisableThreadLibraryCalls => disable_thread_library_calls(),
        RtlPcToFileHeader => pc_to_file_header(),
        GetModuleHandleA => get_module_handle(false, false),
        GetModuleHandleW => get_module_handle(true, false),
        GetModuleHandleExA => get_module_handle(false, true),
        GetModuleHandleExW => get_module_handle(true, true),
        GetModuleFileNameA => get_module_file_name(false),
        GetModuleFileNameW => get_module_file_name(true),
        SetDefaultDllDirectories => set_default_dll_directories(),
        SetDllDirectoryA => set_dll_directory(Encoding::Ansi),
        SetDllDirectoryW => set_dll_directory(Encoding::Wide),
        GetDllDirectoryA => get_dll_directory(Encoding::Ansi),
        GetDllDirectoryW => get_dll_directory(Encoding::Wide),
        LoadLibraryA => load_library(false, false),
        LoadLibraryW => load_library(true, false),
        LoadLibraryExA => load_library(false, true),
        LoadLibraryExW => load_library(true, true),
    }
}

pub(crate) fn native_module(emu: &mut Emu, call: WindowsAbi, lookup: bool) -> ApiResult {
    let first = usize::from(lookup);
    const LDR_GET_DLL_HANDLE_EX_UNCHANGED_REFCOUNT: u32 = 1;

    let flags = if lookup { call.arg_u32(emu, 0)? } else { 0 };

    let path = call.arg(emu, first)?;
    let attributes = call.arg(emu, first + 1)?;
    let descriptor = call.arg(emu, first + 2)?;
    let out = call.arg(emu, first + 3)?;
    let result = (|| {
        if out == 0 || !writable_pointer(emu, out) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        if path != 0 || flags & !LDR_GET_DLL_HANDLE_EX_UNCHANGED_REFCOUNT != 0 {
            return Err(STATUS_NOT_SUPPORTED);
        }
        if attributes != 0
            && emu
                .maps
                .read_dword(attributes)
                .ok_or(STATUS_ACCESS_VIOLATION)?
                != 0
        {
            return Err(STATUS_NOT_SUPPORTED);
        }
        let name = read_unicode_string(emu, descriptor)?;
        let base = if lookup {
            find_loaded_module(emu, &name).ok_or(STATUS_DLL_NOT_FOUND)?
        } else {
            load_named(emu, &name, emu.dll_search_flags).unwrap_or(Err(STATUS_UNSUCCESSFUL))?
        };
        write_pointer(emu, out, base)
            .then_some(())
            .ok_or(STATUS_ACCESS_VIOLATION)
    })();
    if emu.api_stopped() || emu.process_terminated {
        return Ok(ApiExit::Stopped);
    }
    log_api!(emu, "name={descriptor:#x} result={result:?}");
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

const DEFAULT_SEARCH_PATH: u32 = LOAD_LIBRARY_SEARCH_APPLICATION_DIR
    | LOAD_LIBRARY_SEARCH_USER_DIRS
    | LOAD_LIBRARY_SEARCH_SYSTEM32;
const SEARCH_FLAGS: u32 = DEFAULT_SEARCH_PATH | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

fn set_dll_directory(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let source = call.arg(emu, 0)?;
    // NULL restores the standard search order. An empty string excludes the working directory.
    let directory = if source == 0 {
        None
    } else {
        let path = match encoding.read(emu, source) {
            Ok(units) => String::from_utf16_lossy(&units),
            Err(error) => {
                emu.set_last_error(error);
                return Ok(ApiExit::Return(0));
            }
        };
        Some(path)
    };
    log_api!(emu, "directory={directory:?}");
    emu.dll_directory = directory;
    Ok(ApiExit::Return(1))
}

fn get_dll_directory(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let capacity = call.arg_u32(emu, 0)? as usize;
    let output = call.arg(emu, 1)?;
    let directory = emu.dll_directory.as_deref().unwrap_or("");
    let mut bytes = encoding.encode(&directory.encode_utf16().collect::<Vec<_>>());
    let length = bytes.len() / encoding.width();
    log_api!(
        emu,
        "capacity={capacity} output={output:#x} length={length}"
    );
    if capacity <= length {
        return Ok(ApiExit::Return(if length == 0 {
            0
        } else {
            (length + 1) as u64
        }));
    }
    bytes.resize(bytes.len() + encoding.width(), 0);
    if !emu.maps.write_bytes(output, &bytes) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(length as u64))
}

fn set_default_dll_directories(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg_u32(emu, 0)?;
    log_api!(emu, "flags={flags:#x}");
    if flags == 0 || flags & !SEARCH_FLAGS != 0 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    emu.dll_search_flags = flags;
    Ok(ApiExit::Return(1))
}

/// None means the nested guest operation stopped emulation.
fn load_named(emu: &mut Emu, name: &str, flags: u32) -> Option<Result<u64, u64>> {
    let Some(dll) = normalize_library_name(name, true) else {
        return Some(Err(STATUS_DLL_NOT_FOUND));
    };
    if name.contains(['\\', '/', ':']) {
        let Ok(path) = file_names::absolute_text(emu, name) else {
            return Some(Err(STATUS_INVALID_PARAMETER));
        };
        if let Some(base) = emu.retain_guest_dll(&path) {
            return Some(Ok(base));
        }
        return load_qualified(emu, &path, flags & LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR != 0);
    }
    if let Some(base) = emu
        .retain_guest_dll(name)
        .or_else(|| find_loaded_module(emu, name))
    {
        return Some(Ok(base));
    }
    let standard = flags == 0 || flags == LOAD_WITH_ALTERED_SEARCH_PATH;
    let dirs = if standard || flags & LOAD_LIBRARY_SEARCH_DEFAULT_DIRS != 0 {
        DEFAULT_SEARCH_PATH
    } else {
        flags
    };
    if dirs & LOAD_LIBRARY_SEARCH_APPLICATION_DIR != 0
        && let Some((dir, _)) = main_module_path(emu).rsplit_once('\\')
    {
        let result = load_path(emu, &format!("{dir}\\{dll}"))?;
        if result != Err(STATUS_DLL_NOT_FOUND) {
            return Some(result);
        }
    }
    if dirs & LOAD_LIBRARY_SEARCH_USER_DIRS != 0
        && let Some(dir) = emu.dll_directory.as_deref().filter(|dir| !dir.is_empty())
    {
        let Ok(path) = file_names::absolute_text(emu, &format!("{dir}\\{dll}")) else {
            return Some(Err(STATUS_INVALID_PARAMETER));
        };
        let result = load_path(emu, &path)?;
        if result != Err(STATUS_DLL_NOT_FOUND) {
            return Some(result);
        }
    }
    if standard {
        let base = emu.link_library(name);
        if base != 0 {
            return Some(Ok(base));
        }
        if emu.dll_directory.is_some() {
            return Some(Err(STATUS_DLL_NOT_FOUND));
        }
        return match file_names::absolute_text(emu, &dll) {
            Ok(path) => load_path(emu, &path),
            Err(_) => Some(Err(STATUS_INVALID_PARAMETER)),
        };
    }
    if dirs & LOAD_LIBRARY_SEARCH_SYSTEM32 != 0 {
        return load_path(emu, &system_dll_path(emu, &dll));
    }
    Some(Err(STATUS_DLL_NOT_FOUND))
}

// Guest files and hooks take precedence. Only a system directory can supply
// a missing image from the emulator's DLL maps.
fn mapped_system_dll(emu: &mut Emu, path: &str) -> Result<u64, u64> {
    let (dir, name) = path.rsplit_once('\\').ok_or(STATUS_DLL_NOT_FOUND)?;
    let dir = file_names::drive_path(dir);
    let system = emu.cfg.system_directory.trim_end_matches(['\\', '/']);
    if dir.eq_ignore_ascii_case(&file_names::wow64_directory(emu)) {
        if emu.cfg.arch != Arch::X86 {
            // SysWOW64 contains x86 images. Never substitute a native 64-bit DLL.
            let known = get_stub_exports(name, Arch::X86).is_some()
                || find_loaded_module(emu, name).is_some();
            return Err(if known {
                STATUS_INVALID_IMAGE_FORMAT
            } else {
                STATUS_DLL_NOT_FOUND
            });
        }
    } else if !dir.eq_ignore_ascii_case(system) && !dir.eq_ignore_ascii_case(SYSTEM_DIRECTORY) {
        return Err(STATUS_DLL_NOT_FOUND);
    }

    match emu.link_library(name) {
        0 => Err(STATUS_DLL_NOT_FOUND),
        base => Ok(base),
    }
}

fn load_path(emu: &mut Emu, path: &str) -> Option<Result<u64, u64>> {
    load_qualified(emu, path, false)
}

fn load_qualified(emu: &mut Emu, path: &str, search_neighbors: bool) -> Option<Result<u64, u64>> {
    let result = match guest_files::read_image_file(emu, path, FILE_SHARE_READ | FILE_SHARE_DELETE)
    {
        GuestFileRead::File(bytes) => if search_neighbors {
            emu.load_guest_dll_in_directory(path, bytes)
        } else {
            emu.load_guest_dll(path, bytes)
        }
        .map_err(|error| {
            log::debug!("LoadLibrary: cannot map {path}: {error}");
            match error.win32_error() {
                ERROR_DLL_INIT_FAILED => STATUS_DLL_INIT_FAILED,
                ERROR_INVALID_ADDRESS => STATUS_CONFLICTING_ADDRESSES,
                ERROR_NOT_ENOUGH_MEMORY => STATUS_NO_MEMORY,
                ERROR_NOT_SUPPORTED => STATUS_NOT_SUPPORTED,
                _ => STATUS_INVALID_IMAGE_FORMAT,
            }
        }),
        GuestFileRead::NotIntercepted => mapped_system_dll(emu, path),
        GuestFileRead::Failed(status) => Err(match status {
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND | STATUS_NO_SUCH_FILE => {
                STATUS_DLL_NOT_FOUND
            }
            _ => status,
        }),
        GuestFileRead::Stopped => return None,
    };
    if emu.api_stopped() || emu.process_terminated {
        return None;
    }
    Some(result)
}

fn disable_thread_library_calls(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let module = call.arg(emu, 0)?;
    log_api!(emu, "module={module:#x}");
    let success = emu.disable_thread_notifications(module);
    if !success {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
    }
    Ok(ApiExit::Return(success as u64))
}

fn load_library(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let name_ptr = call.arg(emu, 0)?;

    let file = if extended { call.arg(emu, 1)? } else { 0 };
    let flags = if extended { call.arg_u32(emu, 2)? } else { 0 };
    let name = strings::read_text_checked(emu, name_ptr, wide);
    log_api!(emu, "filename={name:?} file={file:#x} flags={flags:#x}");
    const LOAD_SEARCH_FLAGS: u32 = SEARCH_FLAGS | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR;
    if flags & !(LOAD_SEARCH_FLAGS | LOAD_WITH_ALTERED_SEARCH_PATH) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let search = if flags == 0 {
        emu.dll_search_flags
    } else {
        flags
    };
    let conflicting_flags =
        flags & LOAD_WITH_ALTERED_SEARCH_PATH != 0 && flags & LOAD_SEARCH_FLAGS != 0;
    if flags & LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR != 0
        && name
            .as_deref()
            .is_some_and(|path| !file_names::fully_qualified(path))
    {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let base = if name_ptr == 0 || file != 0 || conflicting_flags {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    } else if let Some(name) = name {
        let Some(result) = load_named(emu, &name, search) else {
            return Ok(ApiExit::Stopped);
        };
        result.unwrap_or_else(|status| {
            emu.set_last_error(match status {
                STATUS_DLL_NOT_FOUND => ERROR_MOD_NOT_FOUND,
                STATUS_DLL_INIT_FAILED => ERROR_DLL_INIT_FAILED,
                STATUS_CONFLICTING_ADDRESSES => ERROR_INVALID_ADDRESS,
                _ => guest_files::win32_error(status),
            });
            0
        })
    } else {
        emu.set_last_error(ERROR_NOACCESS);
        0
    };
    Ok(ApiExit::Return(base))
}

pub(crate) fn free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let module = call.arg(emu, 0)?;
    release(emu, module)
}

pub(crate) fn free_and_exit(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let module = call.arg(emu, 0)?;
    let code = call.arg_u32(emu, 1)?;
    match release(emu, module)? {
        ApiExit::Return(_) => Ok(ApiExit::resume(
            Some(code as u64),
            Continuation::ExitThread(code),
        )),
        other => Ok(other),
    }
}

fn release(emu: &mut Emu, module: u64) -> ApiResult {
    log_api!(emu, "module={module:#x}");
    if let Some(released) = emu.release_guest_dll(module) {
        if emu.api_stopped() || emu.process_terminated {
            return Ok(ApiExit::Stopped);
        }
        if !released {
            emu.set_last_error(ERROR_INVALID_HANDLE);
        }
        return Ok(ApiExit::Return(u64::from(released)));
    }
    let indexed = emu.export_indexes.get_by_base(module);
    if (module != 0 && module == emu.base)
        || indexed.is_some_and(|index| {
            matches!(
                index.normalized_name.as_str(),
                "ntdll" | "kernel32" | "kernelbase"
            )
        })
    {
        // The main executable and the base system DLLs stay mapped until process exit.
        Ok(ApiExit::Return(1))
    } else if module != 0
        && (indexed.is_some()
            || emu
                .maps
                .allocation_at(module)
                .is_some_and(|a| a.base == module && a.kind == MemoryKind::Image))
    {
        Ok(ApiExit::Unsupported)
    } else {
        emu.set_last_error(ERROR_MOD_NOT_FOUND);
        Ok(ApiExit::Return(0))
    }
}
