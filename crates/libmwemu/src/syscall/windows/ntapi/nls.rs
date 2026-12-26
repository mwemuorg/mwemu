//! NLS (National Language Support) syscalls.
//!
//! ntdll's `RtlInitNlsTables` and friends drive every ANSI↔Unicode conversion
//! during process init — including the byte→wide step that builds dependency
//! UNICODE_STRINGs in `LdrpFindKnownDll`. Without working NLS data, those
//! conversions return all-zero buffers and the loader terminates with
//! `STATUS_DLL_NOT_FOUND`.
//!
//! Real Windows hands ntdll real `.NLS` files (cross-referenced binary tables
//! covering codepage and unicode-casing data); we mirror that by reading the
//! files placed in `cfg.maps_folder` (`locale.nls`, `C_1252.NLS`, etc.) and
//! mapping them at the addresses ntdll expects.

use std::fs;

use byteorder::{ByteOrder, LE};

use crate::api::abi::windows::WindowsAbi;
use crate::api::windows::common::memory::{writable_pointer, write_pointer};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{PAGE_SIZE, align_up};
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::nls::EN_US_LOCALE;

const NLS_SECTION_TYPE_CODEPAGE: u32 = 11;

// Win11 x64 serializes table locations as offsets from the start of the buffer.
// Each language references a UTF-16 name by index. Index zero is the empty string.
const LANGUAGES: usize = 0xa8;
const NAMES: usize = LANGUAGES + 0x88;
const FALLBACKS: usize = NAMES + 0x78;
const SUPPORTED: usize = FALLBACKS + 0x20;
const MUI_SIZE: usize = SUPPORTED + 16;

fn mui_tables() -> [u8; MUI_SIZE] {
    const VERSION: u32 = 0x400;
    const ENGLISH_INSTALLED: u16 = 0x0931;
    const ENGLISH_INDEX: u16 = 1;
    const CAPACITY: u16 = 4;
    const LANGUAGE: &str = "en-US";
    const WCHAR: usize = size_of::<u16>();
    const LIST_SIZE: usize = (LANGUAGE.len() + 2) * WCHAR;

    const DEFAULT_LANGUAGE: usize = 0x04;
    const LANGUAGE_COUNT: usize = 0x0c;
    const LANGUAGE_TABLE: usize = 0x18;
    const NAME_TABLE: usize = 0x20;
    const FALLBACK_TABLE: usize = 0x28;
    const TABLE_BYTES: usize = 0x78;
    const LANGUAGE_LIST: usize = 0x88;
    const LIST_BYTES: usize = 0x90;

    let mut bytes = [0; MUI_SIZE];
    LE::write_u32(&mut bytes, VERSION);
    LE::write_u32(&mut bytes[DEFAULT_LANGUAGE..], EN_US_LOCALE);
    LE::write_u32(&mut bytes[LANGUAGE_COUNT..], 1);
    for (offset, table) in [
        (LANGUAGE_TABLE, LANGUAGES),
        (NAME_TABLE, NAMES),
        (FALLBACK_TABLE, FALLBACKS),
        (LANGUAGE_LIST, SUPPORTED),
    ] {
        LE::write_u64(&mut bytes[offset..], table as u64);
    }
    LE::write_u32(&mut bytes[TABLE_BYTES..], (MUI_SIZE - LANGUAGES) as u32);
    LE::write_u32(&mut bytes[LIST_BYTES..], LIST_SIZE as u32);
    const TABLE_CAPACITY: usize = 4;
    const TABLE_COUNT: usize = 6;
    const FALLBACK_BYTES: usize = 0x1c;
    for (start, size, capacity, count) in [
        (LANGUAGES, NAMES - LANGUAGES, CAPACITY, 1),
        (NAMES, FALLBACKS - NAMES, CAPACITY, 2),
        (FALLBACKS, FALLBACK_BYTES, 0, 1),
    ] {
        LE::write_u32(&mut bytes[start..], size as u32);
        LE::write_u16(&mut bytes[start + TABLE_CAPACITY..], capacity);
        LE::write_u16(&mut bytes[start + TABLE_COUNT..], count);
    }

    const RECORD: usize = LANGUAGES + 0x18;
    const LOCALE: usize = RECORD + 4;
    const NAME_INDEX: usize = RECORD + 6;
    LE::write_u16(&mut bytes[RECORD..], ENGLISH_INSTALLED);
    LE::write_u16(&mut bytes[LOCALE..], EN_US_LOCALE as u16);
    LE::write_u16(&mut bytes[NAME_INDEX..], ENGLISH_INDEX);

    const POOL_OFFSET: usize = 8;
    const POOL_USED: usize = 10;
    const STRING_INDEX: usize = 0x20;
    const STRINGS: usize = 0x28;
    let names = &mut bytes[NAMES..FALLBACKS];
    LE::write_u16(&mut names[POOL_OFFSET..], STRINGS as u16);
    LE::write_u16(&mut names[POOL_USED..], (LIST_SIZE / WCHAR) as u16);
    LE::write_u16(&mut names[STRING_INDEX + WCHAR..], 1);
    // The string pool starts with the empty name. The MULTI_SZ starts with the locale.
    for (index, unit) in LANGUAGE.encode_utf16().enumerate() {
        LE::write_u16(&mut names[STRINGS + WCHAR + index * WCHAR..], unit);
    }
    bytes.copy_within(
        NAMES + STRINGS + WCHAR..NAMES + STRINGS + LIST_SIZE,
        SUPPORTED,
    );
    bytes
}

pub(crate) fn mui_registry_info(emu: &mut Emu, call: WindowsAbi) {
    let [flags, size, data] = api_try!(emu, call.args(emu));
    log_orange!(
        emu,
        "NtGetMUIRegistryInfo flags={flags:#x} size={size:#x} data={data:#x}"
    );
    if flags as u32 != 0 {
        return policy::unsupported_with_abi(emu, "ntdll", "NtGetMUIRegistryInfo", emu.pc(), call);
    }
    let Some(available) = emu.maps.read_dword(size) else {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    };
    let status = if !emu.maps.write_dword(size, MUI_SIZE as u32) {
        STATUS_ACCESS_VIOLATION
    } else if data == 0 {
        STATUS_SUCCESS
    } else if available < MUI_SIZE as u32 {
        STATUS_BUFFER_TOO_SMALL
    } else if !emu.maps.validate_write_range(data, MUI_SIZE as u64)
        || !emu.maps.write_bytes(data, &mui_tables())
    {
        STATUS_ACCESS_VIOLATION
    } else {
        STATUS_SUCCESS
    };
    call.set_return(emu, status);
}

/// `NtInitializeNlsFiles(PVOID *BaseAddress, PLCID DefaultLocaleId, PLARGE_INTEGER DefaultCasingTableSize)`.
///
/// Loads `locale.nls` from `cfg.maps_folder` and writes its mapped base back
/// to the caller. ntdll uses this to find the Unicode case-mapping tables.
pub(crate) fn nt_initialize_nls_files(emu: &mut Emu, call: WindowsAbi) {
    let [base_address_out, locale_id_out, casing_size_out] = api_try!(emu, call.args(emu));
    if !writable_pointer(emu, base_address_out)
        || !emu.maps.validate_write_range(locale_id_out, 4)
        || (casing_size_out != 0 && !emu.maps.validate_write_range(casing_size_out, 8))
    {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }

    let path = emu.cfg.get_maps_folder("locale.nls");
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(_) => {
            log::warn!(
                "NtInitializeNlsFiles: missing {} — falling back to STATUS_FILE_INVALID",
                path
            );
            call.set_return(emu, STATUS_FILE_INVALID);
            return;
        }
    };

    let base = match map_nls_blob(emu, "locale.nls", &bytes) {
        Some((base, _)) => base,
        None => {
            call.set_return(emu, STATUS_FILE_INVALID);
            return;
        }
    };

    if !write_pointer(emu, base_address_out, base)
        || !emu.maps.write_dword(locale_id_out, EN_US_LOCALE)
        || (casing_size_out != 0 && !emu.maps.write_qword(casing_size_out, bytes.len() as u64))
    {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }

    log::trace!(
        "NtInitializeNlsFiles: locale.nls mapped at 0x{:x} ({} bytes), LCID = 0x{:x}",
        base,
        bytes.len(),
        EN_US_LOCALE,
    );
    call.set_return(emu, STATUS_SUCCESS);
}

/// `NtGetNlsSectionPtr(ULONG SectionType, ULONG SectionData, PVOID ContextData,
///                    PVOID *SectionPointer, PSIZE_T SectionSize)`.
///
/// `SectionType == 11` is the codepage-section variant; `SectionData` holds
/// the codepage number (1252, 437, …). Maps the corresponding `C_<n>.NLS`
/// from `cfg.maps_folder`.
pub(crate) fn nt_get_nls_section_ptr(emu: &mut Emu, call: WindowsAbi) {
    let [
        section_type,
        section_data,
        context,
        section_ptr_out,
        section_size_out,
    ] = api_try!(emu, call.args(emu));
    if context != 0 {
        return call.set_return(emu, STATUS_INVALID_PARAMETER);
    }
    if section_type as u32 != NLS_SECTION_TYPE_CODEPAGE {
        return call.set_return(emu, STATUS_NOT_SUPPORTED);
    }
    if !writable_pointer(emu, section_ptr_out)
        || (section_size_out != 0 && !writable_pointer(emu, section_size_out))
    {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    let section_data = section_data as u32;
    let file_name = format!("C_{}.NLS", section_data);
    let path = emu.cfg.get_maps_folder(&file_name);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(_) => {
            log::warn!("NtGetNlsSectionPtr: missing {}", path);
            call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
            return;
        }
    };

    let (base, size) = match map_nls_blob(emu, &file_name.to_lowercase(), &bytes) {
        Some(b) => b,
        None => {
            call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
            return;
        }
    };

    if !write_pointer(emu, section_ptr_out, base)
        || (section_size_out != 0 && !write_pointer(emu, section_size_out, size))
    {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }

    log::trace!(
        "NtGetNlsSectionPtr: {} mapped at 0x{:x} ({} bytes)",
        file_name,
        base,
        bytes.len()
    );
    call.set_return(emu, STATUS_SUCCESS);
}

/// Return the base and mapped size of the read-only NLS section.
fn map_nls_blob(emu: &mut Emu, name: &str, bytes: &[u8]) -> Option<(u64, u64)> {
    let map_name = format!("nls_{}", name);
    if let Some(existing) = emu.maps.get_map_by_name(&map_name) {
        return Some((existing.get_base(), existing.size() as u64));
    }

    let size = align_up(bytes.len() as u64, PAGE_SIZE)?;
    let base = emu.maps.alloc(size)?;
    let mem = emu
        .maps
        .create_map(&map_name, base, size, Permission::READ_WRITE)
        .ok()?;
    mem.memcpy(bytes, bytes.len());
    // Drop write permission once populated to mirror real Windows
    // (the NLS section is read-only mapped).
    if let Some(m) = emu.maps.get_map_by_name_mut(&map_name) {
        m.set_permission(Permission::READ);
    }
    Some((base, size))
}

/// The installed and current UI languages share the emulated system locale.
pub(crate) fn query_language(emu: &mut Emu, call: WindowsAbi, locale: bool) {
    let out = api_try!(emu, call.arg(emu, usize::from(locale)));
    let written = out != 0
        && if locale {
            emu.maps.write_dword(out, EN_US_LOCALE)
        } else {
            emu.maps.write_word(out, EN_US_LOCALE as u16)
        };
    call.set_return(
        emu,
        if written {
            STATUS_SUCCESS
        } else {
            STATUS_ACCESS_VIOLATION
        },
    );
}
