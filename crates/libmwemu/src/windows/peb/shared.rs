//! Process data consumed by the guest loader on both Windows ABIs.

use std::fs;

use super::unicode_capacity;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::memory::{read_pointer, write_pointer};
use crate::windows::constants::system::{SYSTEM_DIRECTORY, WINDOWS_DIRECTORY};
use crate::windows::structures::{Peb, Peb64, Structure, UnicodeString64};

pub(crate) fn init_loader_data(emu: &mut Emu) -> Result<(), MwemuError> {
    let peb = emu
        .maps
        .get_map_by_name("peb")
        .ok_or_else(|| MwemuError::new("missing process environment block"))?
        .get_base();
    let offsets = if emu.cfg.arch.is_64bits() {
        [
            Peb64::ANSI_CODE_PAGE_DATA_OFFSET,
            Peb64::OEM_CODE_PAGE_DATA_OFFSET,
            Peb64::UNICODE_CASE_TABLE_DATA_OFFSET,
        ]
    } else {
        [
            Peb::ANSI_CODE_PAGE_DATA_OFFSET,
            Peb::OEM_CODE_PAGE_DATA_OFFSET,
            Peb::UNICODE_CASE_TABLE_DATA_OFFSET,
        ]
    };
    let tables = [
        ("peb_nls_ansi", "C_1252.NLS"),
        ("peb_nls_oem", "C_437.NLS"),
        ("peb_nls_unicode", "locale.nls"),
    ];
    for (offset, (name, filename)) in offsets.into_iter().zip(tables) {
        let slot = peb + offset;
        if read_pointer(emu, slot).is_some_and(|p| p != 0 && emu.maps.is_mapped(p)) {
            continue;
        }
        let base = if let Some(existing) = emu.maps.get_map_by_name(name) {
            existing.get_base()
        } else {
            let path = emu.cfg.get_maps_folder(filename);
            let bytes = fs::read(&path).unwrap_or_else(|error| {
                // Minimal symbol sets may omit individual code pages.
                log::warn!("cannot load {path} ({error}), using an empty {name} page");
                Vec::new()
            });
            let map = emu
                .maps
                .alloc_rw_pages(name, (bytes.len() as u64).max(PAGE_SIZE))
                .ok_or_else(|| MwemuError::new("cannot map NLS data"))?;
            if !bytes.is_empty() {
                map.memcpy(&bytes, bytes.len());
            }
            map.get_base()
        };
        if !write_pointer(emu, slot, base) {
            return Err(MwemuError::new("cannot publish NLS table"));
        }
    }
    init_server_data(emu, peb)
}

fn init_server_data(emu: &mut Emu, peb: u64) -> Result<(), MwemuError> {
    const SIZE: u64 = 2 * PAGE_SIZE;
    const BASE_SERVER_SLOT: u64 = size_of::<u64>() as u64;
    const BASE_SERVER_SELF: u64 = 0x9e8;
    const WINDOWS_PATH: u64 = 0x300;
    const SYSTEM_PATH: u64 = 0x200;
    const VERSION: u64 = 0x30;
    const WIN11_VERSION: [u16; 3] = [10, 0, 26100];

    // The WoW64 client reads native server records through 32-bit PEB pointers.
    let (base, table) = if emu.cfg.arch.is_64bits() {
        let base = emu
            .maps
            .read_qword(peb + Peb64::READ_ONLY_SHARED_MEMORY_BASE_OFFSET);
        let table = emu
            .maps
            .read_qword(peb + Peb64::READ_ONLY_STATIC_SERVER_DATA_OFFSET);
        base.zip(table)
            .ok_or_else(|| MwemuError::new("missing CSRSS section pointers"))?
    } else {
        let base = Peb64::CSR_SERVER_BASE;
        let table = base + Peb64::CSR_STATIC_TABLE_OFFSET;
        for (offset, value) in [
            (Peb::READ_ONLY_SHARED_MEMORY_BASE_OFFSET, base),
            (Peb::READ_ONLY_STATIC_SERVER_DATA_OFFSET, table),
            (Peb::CSR_SERVER_READ_ONLY_SHARED_MEMORY_BASE_OFFSET, base),
        ] {
            if !write_pointer(emu, peb + offset, value) {
                return Err(MwemuError::new("cannot publish CSRSS section"));
            }
        }
        (base, table)
    };
    if base == 0
        || emu
            .maps
            .get_map_by_name("peb_ro_shared")
            .is_some_and(|view| view.get_base() == base)
    {
        return Ok(());
    }
    if table
        .checked_sub(base)
        .is_none_or(|offset| offset > SIZE - 2 * BASE_SERVER_SLOT)
    {
        return Err(MwemuError::new("invalid CSRSS table address"));
    }
    emu.maps
        .create_map("peb_ro_shared", base, SIZE, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    for (offset, buffer, text) in [
        (0, WINDOWS_PATH, WINDOWS_DIRECTORY),
        (UnicodeString64::size(), SYSTEM_PATH, SYSTEM_DIRECTORY),
    ] {
        let maximum_length = unicode_capacity(text)?;
        let name = UnicodeString64 {
            length: maximum_length - size_of::<u16>() as u16,
            maximum_length,
            buffer: base + buffer,
            ..Default::default()
        };
        name.save(base + offset, &mut emu.maps)?;
        emu.maps.write_wide_string(name.buffer, text);
    }
    for (index, value) in WIN11_VERSION.into_iter().enumerate() {
        emu.maps
            .write_word(base + VERSION + (index * size_of::<u16>()) as u64, value);
    }
    if !emu.maps.write_qword(table + BASE_SERVER_SLOT, base)
        || !emu.maps.write_qword(base + BASE_SERVER_SELF, base)
    {
        return Err(MwemuError::new("cannot initialize the Base server table"));
    }
    emu.maps
        .get_map_by_name_mut("peb_ro_shared")
        .ok_or_else(|| MwemuError::new("missing CSRSS section"))?
        .set_permission(Permission::READ);
    Ok(())
}
