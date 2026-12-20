use std::sync::atomic::{AtomicU32, Ordering};

use goblin::pe::header::PE_POINTER_OFFSET;

use crate::emu;
use crate::err::MwemuError;
use crate::maps::mem64::Permission;
use crate::winapi::common::modules::main_module_path;
use crate::winapi::winapi64::kernel32::resolve_forwarded_export_string_depth;
use crate::windows::peb::{
    ENTRY_POINT_RVA_OFFSET, EXPORT_DIRECTORY_OFFSET64, LDR_NAME_RESERVE, LdrNames, link_ldr_hash,
    named_export, unlink_dynamic_entry,
};
use crate::windows::structures::{
    ImageExportDirectory, LdrDataTableEntry64, ListEntry64, OrdinalTable, Peb64, PebLdrData64,
    Structure, UnicodeString64,
};

const LDR_SYSTEM_MODULE_FLAGS: u32 = 0x000c_4004;

const DDAG_NODE_SIZE: u64 = 0x60;
const DDAG_LOAD_COUNT_OFFSET: u64 = 0x18;
const DDAG_STATE_OFFSET: u64 = 0x38;
const LDR_MODULES_READY_TO_RUN: u32 = 9;

#[derive(Debug)]
pub struct Flink {
    flink_addr: u64,
    pub mod_base: u64,
    pub mod_name: String,
    pub pe_hdr: u64,
    pub export_table_rva: u64,
    pub export_dir_size: u64,
    pub export_table: u64,
    pub num_of_funcs: u64,
    pub func_name_tbl_rva: u64,
    pub func_name_tbl: u64,
}

impl Flink {
    pub fn new(emu: &mut emu::Emu) -> Flink {
        let flink = emu
            .maps
            .get_map_by_name("peb")
            .and_then(|peb| emu.maps.read_qword(peb.get_base() + Peb64::LDR_OFFSET))
            .and_then(|ldr| ldr.checked_add(PebLdrData64::IN_LOAD_ORDER_MODULE_LIST_OFFSET))
            .and_then(|head| emu.maps.read_qword(head))
            .unwrap_or(0);
        Flink {
            flink_addr: flink,
            mod_base: 0,
            mod_name: String::new(),
            pe_hdr: 0,
            export_table_rva: 0,
            export_dir_size: 0,
            export_table: 0,
            num_of_funcs: 0,
            func_name_tbl_rva: 0,
            func_name_tbl: 0,
        }
    }

    pub fn print(&self) {
        log::trace!("{:#x?}", self);
    }

    pub fn get_ptr(&self) -> u64 {
        self.flink_addr
    }

    pub fn set_ptr(&mut self, addr: u64) {
        self.flink_addr = addr;
    }

    pub fn load(&mut self, emu: &mut emu::Emu) {
        self.get_mod_base(emu);
        self.get_mod_name(emu);
        self.get_pe_hdr(emu);
        self.get_export_table(emu);
    }

    pub fn get_mod_base(&mut self, emu: &mut emu::Emu) {
        self.mod_base = self
            .flink_addr
            .checked_add(LdrDataTableEntry64::DLL_BASE_OFFSET)
            .and_then(|address| emu.maps.read_qword(address))
            .unwrap_or(0);
    }

    pub fn set_mod_base(&mut self, base: u64, emu: &mut emu::Emu) {
        self.mod_base = base;
        emu.maps
            .write_qword(self.flink_addr + LdrDataTableEntry64::DLL_BASE_OFFSET, base);
    }

    pub fn get_mod_name(&mut self, emu: &mut emu::Emu) {
        let offset = LdrDataTableEntry64::BASE_DLL_NAME_OFFSET + UnicodeString64::BUFFER_OFFSET;
        self.mod_name = self
            .flink_addr
            .checked_add(offset)
            .and_then(|address| emu.maps.read_qword(address))
            .filter(|&buffer| buffer != 0)
            .map(|buffer| emu.maps.read_wide_string(buffer))
            .unwrap_or_default();
    }

    pub fn has_module(&self) -> bool {
        self.mod_base != 0 && self.flink_addr != 0
    }

    pub fn get_pe_hdr(&mut self, emu: &mut emu::Emu) {
        self.pe_hdr = self
            .mod_base
            .checked_add(PE_POINTER_OFFSET as u64)
            .and_then(|address| emu.maps.read_dword(address))
            .map(u64::from)
            .unwrap_or(0);
    }

    pub fn get_export_table(&mut self, emu: &mut emu::Emu) {
        self.export_table_rva = 0;
        self.export_dir_size = 0;
        self.export_table = 0;
        self.num_of_funcs = 0;
        self.func_name_tbl_rva = 0;
        self.func_name_tbl = 0;
        if self.pe_hdr == 0 || self.mod_base == 0 {
            return;
        }
        let Some(directory) = self
            .mod_base
            .checked_add(self.pe_hdr)
            .and_then(|nt| nt.checked_add(EXPORT_DIRECTORY_OFFSET64))
            .and_then(|slot| emu.maps.read_qword(slot))
        else {
            return;
        };
        let rva = directory & u32::MAX as u64;
        let Some(table) = self.mod_base.checked_add(rva).filter(|_| rva != 0) else {
            return;
        };
        let field = |offset| {
            table
                .checked_add(offset)
                .and_then(|address| emu.maps.read_dword(address))
        };
        let Some(count) = field(ImageExportDirectory::NUMBER_OF_NAMES_OFFSET) else {
            return;
        };
        if count > 0 {
            let Some(names) =
                field(ImageExportDirectory::ADDRESS_OF_NAMES_OFFSET).filter(|&value| value != 0)
            else {
                return;
            };
            let Some(names_table) = self.mod_base.checked_add(names as u64) else {
                return;
            };
            self.func_name_tbl_rva = names as u64;
            self.func_name_tbl = names_table;
        }
        self.export_table_rva = rva;
        self.export_dir_size = directory >> u32::BITS;
        self.export_table = table;
        self.num_of_funcs = count as u64;
    }

    pub fn get_function_ordinal(&self, emu: &mut emu::Emu, function_id: u64) -> OrdinalTable {
        self.get_function_ordinal_depth(emu, function_id, 0)
    }

    pub fn get_function_ordinal_depth(
        &self,
        emu: &mut emu::Emu,
        function_id: u64,
        forward_depth: u32,
    ) -> OrdinalTable {
        let Some(mut ordinal) = named_export(
            &emu.maps,
            self.mod_base,
            self.export_table,
            self.func_name_tbl,
            function_id,
        ) else {
            return OrdinalTable::new();
        };
        if self.export_dir_size > 0
            && ordinal.func_rva >= self.export_table_rva
            && ordinal.func_rva < self.export_table_rva.saturating_add(self.export_dir_size)
        {
            let forwarder = emu.maps.read_string(self.mod_base + ordinal.func_rva);
            let resolved = resolve_forwarded_export_string_depth(
                emu,
                &forwarder,
                forward_depth.saturating_add(1),
            );
            if resolved != 0 {
                ordinal.func_va = resolved;
            }
        }
        ordinal
    }

    pub fn get_next_flink(&self, emu: &mut emu::Emu) -> u64 {
        emu.maps.read_qword(self.flink_addr).unwrap_or(0)
    }

    pub fn get_prev_flink(&self, emu: &mut emu::Emu) -> u64 {
        emu.maps
            .read_qword(self.flink_addr + ListEntry64::BLINK_OFFSET)
            .unwrap_or(0)
    }

    pub fn next(&mut self, emu: &mut emu::Emu) -> bool {
        let next = self.get_next_flink(emu);
        if next == 0 || next == self.flink_addr {
            return false;
        }
        self.flink_addr = next;
        self.load(emu);
        true
    }
}

pub fn get_module_base(libname: &str, emu: &mut emu::Emu) -> Option<u64> {
    let mut libname2 = libname.to_string().to_lowercase();
    if !libname2.ends_with(".dll") {
        libname2.push_str(".dll");
    }

    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first_flink = flink.get_ptr();
    let mut iters = 0usize;
    loop {
        if libname.to_string().to_lowercase() == flink.mod_name.to_string().to_lowercase()
            || libname2 == flink.mod_name.to_string().to_lowercase()
        {
            return Some(flink.mod_base);
        }
        if !flink.next(emu) {
            break;
        }
        iters += 1;

        if flink.get_ptr() == first_flink || iters > 4096 {
            break;
        }
    }
    None
}

pub fn show_linked_modules(emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first_flink = flink.get_ptr();

    loop {
        let pe1 = emu
            .maps
            .read_byte(flink.mod_base + flink.pe_hdr)
            .unwrap_or_default();
        let pe2 = emu
            .maps
            .read_byte(flink.mod_base + flink.pe_hdr + 1)
            .unwrap_or_default();
        log::trace!(
            "0x{:x} {} flink:{:x} blink:{:x} base:{:x} pe_hdr:{:x} {:x}{:x}",
            flink.get_ptr(),
            flink.mod_name,
            flink.get_next_flink(emu),
            flink.get_prev_flink(emu),
            flink.mod_base,
            flink.pe_hdr,
            pe1,
            pe2
        );
        if !flink.next(emu) || flink.get_ptr() == first_flink {
            return;
        }
    }
}

pub fn update_ldr_entry_base(libname: &str, base: u64, emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first = flink.get_ptr();
    loop {
        if flink.mod_name.to_lowercase() == libname.to_lowercase() {
            flink.set_mod_base(base, emu);
            return;
        }
        if !flink.next(emu) || flink.get_ptr() == first {
            break;
        }
    }
}

pub fn dynamic_unlink_module(libname: &str, emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first = flink.get_ptr();
    for _ in 0..4096 {
        if flink.mod_name.eq_ignore_ascii_case(libname) {
            unlink_dynamic_entry(emu, flink.get_ptr());
            break;
        }
        if !flink.next(emu) {
            break;
        }
        if flink.get_ptr() == first || flink.get_ptr() == 0 {
            break;
        }
    }
    emu.export_indexes.remove(libname);
}

pub fn dynamic_link_module(base: u64, pe_off: u32, libname: &str, emu: &mut emu::Emu) {
    if let Err(error) = link_dynamic_entry(base, pe_off, libname, emu) {
        log::error!("cannot link {libname}: {error}");
    }
}

pub(crate) fn link_dynamic_entry(
    base: u64,
    pe_off: u32,
    libname: &str,
    emu: &mut emu::Emu,
) -> Result<u64, MwemuError> {
    let peb_base = emu.maps.get_mem("peb").get_base();
    let ldr_addr = emu
        .maps
        .read_qword(peb_base + Peb64::LDR_OFFSET)
        .unwrap_or(0);
    if ldr_addr == 0 {
        return Err(MwemuError::new("missing PEB loader data"));
    }

    // Sentinel LIST_ENTRY nodes inside PEB_LDR_DATA (address, not value).
    let sentinel_load = ldr_addr + PebLdrData64::IN_LOAD_ORDER_MODULE_LIST_OFFSET;
    let sentinel_mem = ldr_addr + PebLdrData64::IN_MEMORY_ORDER_MODULE_LIST_OFFSET;
    let sentinel_init = ldr_addr + PebLdrData64::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET;

    // Tail = sentinel.Blink (the last real entry in each ordered list).
    let last_load = emu
        .maps
        .read_qword(sentinel_load + ListEntry64::BLINK_OFFSET)
        .unwrap_or(sentinel_load);
    let last_mem = emu
        .maps
        .read_qword(sentinel_mem + ListEntry64::BLINK_OFFSET)
        .unwrap_or(sentinel_mem);
    let last_init = emu
        .maps
        .read_qword(sentinel_init + ListEntry64::BLINK_OFFSET)
        .unwrap_or(sentinel_init);

    // Derive the real DLL entry point from the PE optional header.
    let entry_point = if base > 0 {
        let pe_hdr = emu
            .maps
            .read_dword(base + PE_POINTER_OFFSET as u64)
            .unwrap_or(0) as u64;
        if pe_hdr > 0 {
            let ep_rva = emu
                .maps
                .read_dword(base + pe_hdr + ENTRY_POINT_RVA_OFFSET)
                .unwrap_or(0) as u64;
            base + ep_rva
        } else {
            pe_off as u64
        }
    } else {
        pe_off as u64
    };

    // New entry: Flink = sentinel (end of list), Blink = current tail.
    let space_addr = create_ldr_entry(emu, base, entry_point, libname, sentinel_load, last_load)?;

    // Patch the old tail to point forward to the new entry.
    emu.maps.write_qword(last_load, space_addr);
    emu.maps.write_qword(
        last_mem,
        space_addr + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET,
    );
    emu.maps.write_qword(
        last_init,
        space_addr + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
    );

    // Patch sentinel.Blink to the new entry (it is now the new tail).
    emu.maps
        .write_qword(sentinel_load + ListEntry64::BLINK_OFFSET, space_addr);
    emu.maps.write_qword(
        sentinel_mem + ListEntry64::BLINK_OFFSET,
        space_addr + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET,
    );
    emu.maps.write_qword(
        sentinel_init + ListEntry64::BLINK_OFFSET,
        space_addr + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
    );

    Ok(space_addr)
}

pub fn create_ldr_entry(
    emu: &mut emu::Emu,
    base: u64,
    entry_point: u64,
    libname: &str,
    next_flink: u64,
    prev_flink: u64,
) -> Result<u64, MwemuError> {
    let names = LdrNames::new(libname)
        .ok_or_else(|| MwemuError::new("module path exceeds the UNICODE_STRING length limit"))?;
    let libname = names.base;
    let sz = LdrDataTableEntry64::size() + names.storage_size().max(LDR_NAME_RESERVE);
    let space_addr = emu
        .maps
        .alloc(sz)
        .ok_or_else(|| MwemuError::new(&format!("cannot allocate loader entry for {libname}")))?;
    let mut lib = format!("{}.ldr", libname);
    if emu.maps.exists_mapname(&lib) {
        static LDR_SEQ: AtomicU32 = AtomicU32::new(0);
        lib = format!(
            "{}.ldr.{}",
            libname,
            LDR_SEQ.fetch_add(1, Ordering::Relaxed)
        );
    }
    // Loader placeholders have a list entry but no mapped image header.
    let (base_addr, image_sz) = if base != 0 {
        (base, emu.maps.pe_image_size(base).unwrap_or_default())
    } else {
        (space_addr, 0)
    };
    let mem = emu
        .maps
        .create_map(&lib, space_addr, sz, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    mem.write_byte(space_addr + sz - 1, 0x61);

    let mut ldr = LdrDataTableEntry64::new();
    if next_flink != 0 {
        ldr.in_load_order_links.flink = next_flink;
        ldr.in_load_order_links.blink = prev_flink;
        ldr.in_memory_order_links.flink =
            next_flink + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
        ldr.in_memory_order_links.blink =
            prev_flink + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
        ldr.in_initialization_order_links.flink =
            next_flink + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET;
        ldr.in_initialization_order_links.blink =
            prev_flink + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET;
    } else {
        ldr.in_load_order_links.flink = space_addr;
        ldr.in_load_order_links.blink = space_addr;
        ldr.in_memory_order_links.flink =
            space_addr + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
        ldr.in_memory_order_links.blink =
            space_addr + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
        ldr.in_initialization_order_links.flink =
            space_addr + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET;
        ldr.in_initialization_order_links.blink =
            space_addr + LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET;
    }
    let hash_links_addr = space_addr + LdrDataTableEntry64::HASH_LINKS_OFFSET;
    ldr.hash_links.flink = hash_links_addr;
    ldr.hash_links.blink = hash_links_addr;
    ldr.dll_base = base_addr;
    ldr.entry_point = entry_point;
    ldr.size_of_image = image_sz;
    ldr.full_dll_name.length = names.full_capacity - 2;
    ldr.full_dll_name.maximum_length = names.full_capacity;
    ldr.full_dll_name.buffer = space_addr + LdrDataTableEntry64::size();
    ldr.base_dll_name.length = names.base_capacity - 2;
    ldr.base_dll_name.maximum_length = names.base_capacity;
    ldr.base_dll_name.buffer = ldr.full_dll_name.buffer + u64::from(names.full_capacity);
    // LDRP_IMAGE_DLL | LDRP_ENTRY_PROCESSED | LDRP_PROCESS_ATTACH_CALLED
    // | LDRP_LOAD_NOTIFICATIONS_SENT — tells the real ntdll loader that
    // this module is fully loaded and doesn't need re-processing.
    ldr.flags = LDR_SYSTEM_MODULE_FLAGS;
    ldr.load_count = u16::MAX;
    ldr.tls_index = 0;
    mem.write_wide_string(ldr.full_dll_name.buffer, &names.full);
    mem.write_wide_string(ldr.base_dll_name.buffer, libname);
    ldr.save(space_addr, &mut emu.maps)?;
    if next_flink != 0
        && let Err(error) = link_ldr_hash(emu, space_addr, libname)
    {
        emu.maps.dealloc(space_addr);
        return Err(error);
    }

    // Create a DDAG node so Win11's parallel loader treats this module as
    // fully loaded (State = 9 = LdrModulesReadyToRun, LoadCount = -1).
    {
        static DDAG_SEQ: AtomicU32 = AtomicU32::new(1000);
        if let Some(ddag_addr) = emu.maps.alloc(DDAG_NODE_SIZE) {
            let seq = DDAG_SEQ.fetch_add(1, Ordering::Relaxed);
            if emu
                .maps
                .create_map(
                    &format!("ddag_node.{}", seq),
                    ddag_addr,
                    DDAG_NODE_SIZE,
                    Permission::READ_WRITE,
                )
                .is_ok()
            {
                emu.maps
                    .write_dword(ddag_addr + DDAG_LOAD_COUNT_OFFSET, u32::MAX);
                emu.maps
                    .write_dword(ddag_addr + DDAG_STATE_OFFSET, LDR_MODULES_READY_TO_RUN);
                emu.maps.write_qword(
                    space_addr + LdrDataTableEntry64::DDAG_NODE_OFFSET,
                    ddag_addr,
                );
            }
        }
    }

    Ok(space_addr)
}

/// Patch the main image's `FullDllName`/`BaseDllName` in its LDR entry.
///
/// Some ntdll versions allocate the EXE module's name buffer during
/// `LdrInitializeThunk` (`LdrpInitializeProcess` → `RtlGetFullPathName_UEx`)
/// but, under emulation, never actually copy the path into it: the
/// UNICODE_STRING ends up pointing at uninitialized heap (the `0xFEEEFEEE`
/// fill), and that heap block is later freed and reused. PEB-walking code that
/// reads the EXE module name then sees garbage. We can't rely on the guest's
/// path-resolution running, so we overwrite the EXE entry's names with a
/// stable, mwemu-owned buffer that the guest heap never recycles.
pub fn fix_exe_module_name(emu: &mut emu::Emu) {
    let exe_base = emu.base;
    if exe_base == 0 {
        return;
    }
    let Some(peb_base) = emu.maps.get_map_by_name("peb").map(|m| m.get_base()) else {
        return;
    };
    let ldr_addr = emu
        .maps
        .read_qword(peb_base + Peb64::LDR_OFFSET)
        .unwrap_or(0);
    if ldr_addr == 0 {
        return;
    }

    // Locate the EXE entry by DllBase, walking InLoadOrderModuleList
    // (sentinel at PEB_LDR_DATA+0x10; cur == &entry.InLoadOrderLinks == entry+0).
    let sentinel = ldr_addr + PebLdrData64::IN_LOAD_ORDER_MODULE_LIST_OFFSET;
    let mut cur = emu.maps.read_qword(sentinel).unwrap_or(0);
    let mut entry = 0u64;
    let mut guard = 0;
    while cur != 0 && cur != sentinel && guard < 64 {
        if emu
            .maps
            .read_qword(cur + LdrDataTableEntry64::DLL_BASE_OFFSET)
            .unwrap_or(0)
            == exe_base
        {
            entry = cur;
            break;
        }
        cur = emu.maps.read_qword(cur).unwrap_or(0);
        guard += 1;
    }
    if entry == 0 {
        return;
    }

    let path = main_module_path(emu);
    let Some(names) = LdrNames::new(&path) else {
        return;
    };

    let total = names.storage_size();
    let buf = if let Some(map) = emu.maps.get_map_by_name("exe_ldr_name")
        && map.size() as u64 >= total
    {
        map.get_base()
    } else {
        let name = emu.maps.unique_map_name("exe_ldr_name");
        emu.maps.map(&name, total, Permission::READ_WRITE)
    };
    if buf == 0 {
        return;
    }
    let base_buf = buf + u64::from(names.full_capacity);
    emu.maps.write_wide_string(buf, &names.full);
    emu.maps.write_wide_string(base_buf, names.base);

    for (offset, buffer, capacity) in [
        (
            LdrDataTableEntry64::FULL_DLL_NAME_OFFSET,
            buf,
            names.full_capacity,
        ),
        (
            LdrDataTableEntry64::BASE_DLL_NAME_OFFSET,
            base_buf,
            names.base_capacity,
        ),
    ] {
        let descriptor = entry + offset;
        emu.maps
            .write_word(descriptor, capacity - size_of::<u16>() as u16);
        emu.maps.write_word(
            descriptor + UnicodeString64::MAXIMUM_LENGTH_OFFSET,
            capacity,
        );
        emu.maps
            .write_qword(descriptor + UnicodeString64::BUFFER_OFFSET, buffer);
    }
}
