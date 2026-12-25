use super::{
    EXPORT_DIRECTORY_OFFSET32, LDR_NAME_RESERVE, LdrNames, append_ldr_node, command_line,
    init_activation_stack, init_api_set_map, init_ldr_hash_table, link_ldr_hash, named_export,
    unicode_capacity, unlink_dynamic_entry,
};
use crate::emu;
use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::modules::main_module_path;
use crate::winapi::environment_store;
use crate::windows::constants::exceptions::EXCEPTION_CHAIN_END;
use crate::windows::structures::UnicodeString;
use crate::windows::structures::{
    ImageExportDirectory, LdrDataTableEntry, ListEntry, OrdinalTable, Peb, Peb64, PebLdrData,
    RtlUserProcessParameters32, Structure, TEB, TEB64, heap32,
};
use goblin::pe::header::PE_POINTER_OFFSET;

const MAX_LOADER_ENTRIES: usize = 4096;

pub fn init_ldr(emu: &mut emu::Emu) -> Result<u64, MwemuError> {
    let ldr_sz = PebLdrData::size() + 100;
    let ldr_addr = emu
        .maps
        .lib32_alloc(ldr_sz as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the LDR"))?;
    log::debug!("LDR ALLOCATED AT: 0x{:x}", ldr_addr);
    emu.maps
        .create_map("ldr", ldr_addr, ldr_sz as u64, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    let image_path = main_module_path(emu);
    let module_entry = create_ldr_entry(emu, 0, 0, &image_path, 0, 0)? as u32;
    let mut ldr = PebLdrData::new();
    ldr.initializated = 1;
    ldr.in_load_order_module_list.flink = module_entry;
    ldr.in_load_order_module_list.blink = module_entry;
    ldr.in_memory_order_module_list.flink =
        module_entry + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
    ldr.in_memory_order_module_list.blink =
        module_entry + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
    // Only DLLs participate in initialization order. The EXE remains in load and memory order.
    let init_head = (ldr_addr + PebLdrData::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET) as u32;
    ldr.in_initialization_order_module_list.flink = init_head;
    ldr.in_initialization_order_module_list.blink = init_head;
    ldr.save(ldr_addr, &mut emu.maps)?;
    init_ldr_hash_table(emu, module_entry as u64, &image_path)?;

    Ok(ldr_addr)
}

pub(crate) fn current_parameters(maps: &Maps) -> Option<u64> {
    if let Some(peb) = maps.get_map_by_name("peb")
        && let Some(base) = maps.read_dword(peb.get_base() + Peb::PROCESS_PARAMETERS_OFFSET)
        && base != 0
    {
        return Some(base as u64);
    }
    maps.get_map_by_name("RtlUserProcessParameters32")
        .map(|map| map.get_base())
}

pub fn init_arguments(emu: &mut emu::Emu) -> Result<u64, MwemuError> {
    let image_path = main_module_path(emu);
    let params = command_line(emu, &image_path);
    let mut params_struct = RtlUserProcessParameters32::new();
    let mut block_size = RtlUserProcessParameters32::size() as u32;
    // LdrInitializeThunk relocates the block and rebases all four string buffers.
    let mut strings = [
        (
            &mut params_struct.current_directory,
            emu.cfg.cwd_path.as_str(),
        ),
        (&mut params_struct.dll_path, ""),
        (&mut params_struct.image_path_name, image_path.as_str()),
        (&mut params_struct.command_line, params.as_str()),
    ];
    for (descriptor, text) in &mut strings {
        let capacity = unicode_capacity(text)?;
        **descriptor = UnicodeString {
            length: capacity - size_of::<u16>() as u16,
            maximum_length: capacity,
            buffer: block_size,
        };
        block_size += capacity as u32;
    }
    let block = emu
        .maps
        .alloc_rw_pages("RtlUserProcessParameters32", block_size as u64)
        .ok_or_else(|| MwemuError::new("cannot allocate the x86 process parameters"))?;
    let addr = block.get_base();
    for (descriptor, text) in strings {
        let buffer = addr + descriptor.buffer as u64;
        descriptor.buffer = u32::try_from(buffer)
            .map_err(|_| MwemuError::new("process parameter exceeds x86 address space"))?;
        block.write_wide_string(buffer, text);
    }
    params_struct.length = block_size;
    params_struct.maximum_length = block_size;
    params_struct.save(addr, &mut emu.maps)?;
    environment_store::initialize(emu).map_err(|error| {
        MwemuError::new(&format!(
            "cannot initialize the process environment: {error}"
        ))
    })?;
    Ok(addr)
}

fn init_process_heap(emu: &mut emu::Emu) -> Result<u32, MwemuError> {
    let heap_sz = heap32::HEADER_SIZE;
    let h = emu
        .maps
        .lib32_alloc(heap_sz)
        .ok_or_else(|| MwemuError::new("cannot alloc fake ProcessHeap (32-bit)"))?;
    let heap = emu
        .maps
        .create_map("process_heap", h, heap_sz, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    heap32::initialize(heap)?;
    Ok(h as u32)
}

/// WoW64 clients use the signed WowTebOffset to read shared native state, including GDI handles.
pub(crate) fn init_wow64(emu: &mut emu::Emu, teb: u64, peb: u64) -> Result<(), MwemuError> {
    let native = emu
        .maps
        .get_map_by_name("wow64_teb")
        .ok_or_else(|| MwemuError::new("missing native WoW64 TEB"))?
        .get_base();
    let native_peb = emu
        .maps
        .map("wow64_peb", Peb64::size() as u64, Permission::READ_WRITE);
    if native_peb == 0 {
        return Err(MwemuError::new("cannot allocate the native WoW64 PEB"));
    }
    let guest = TEB::load(teb, &emu.maps)?;
    let mut thread = TEB64::new(native_peb);
    thread.nt_tib.self_pointer = native;
    thread.nt_tib.exception_list = teb;
    thread.process_id = guest.process_id as u64;
    thread.thread_id = guest.thread_id as u64;
    thread.save(native, &mut emu.maps)?;
    let image = emu
        .maps
        .read_dword(peb + Peb::IMAGE_BASE_ADDR_OFFSET)
        .ok_or_else(|| MwemuError::new("missing x86 image base"))?;
    let session = emu
        .maps
        .read_dword(peb + Peb::SESSION_ID_OFFSET)
        .ok_or_else(|| MwemuError::new("missing x86 session"))?;
    const WOW64_TLS_WOW64INFO: u64 = 10;
    const WOW64_CPUFLAGS_MSFT64: u32 = 1;
    let info = peb + Peb::WOW64_INFO_OFFSET;
    let slot = native + TEB64::TLS_SLOTS_OFFSET + WOW64_TLS_WOW64INFO * size_of::<u64>() as u64;
    let offset = (teb - native) as u32;
    if !emu.maps.write_dword(info, PAGE_SIZE as u32)
        || !emu
            .maps
            .write_dword(info + size_of::<u32>() as u64, WOW64_CPUFLAGS_MSFT64)
        || !emu.maps.write_qword(slot, info)
        || !emu
            .maps
            .write_dword(teb + TEB::WOW_TEB_OFFSET, offset.wrapping_neg())
        || !emu.maps.write_dword(native + TEB64::WOW_TEB_OFFSET, offset)
        || !emu
            .maps
            .write_qword(native_peb + Peb64::IMAGE_BASE_ADDR_OFFSET, image as u64)
        || !emu
            .maps
            .write_dword(native_peb + Peb64::SESSION_ID_OFFSET, session)
    {
        return Err(MwemuError::new(
            "cannot link the WoW64 process and thread environments",
        ));
    }
    Ok(())
}

pub fn init_peb(emu: &mut emu::Emu) -> Result<(), MwemuError> {
    let ldr = init_ldr(emu)?;
    let args_addr = init_arguments(emu)?;
    let heap_addr = init_process_heap(emu)?;
    init_process_blocks(emu, args_addr, ldr as u32, heap_addr, false)
}

/// In SSDT mode ntdll creates the loader lists and process heap itself.
pub(crate) fn init_peb_teb_empty(emu: &mut emu::Emu, wow64: bool) -> Result<(), MwemuError> {
    let args = init_arguments(emu)?;
    init_process_blocks(emu, args, 0, 0, wow64)
}

fn init_process_blocks(
    emu: &mut emu::Emu,
    args_addr: u64,
    ldr: u32,
    heap_addr: u32,
    wow64: bool,
) -> Result<(), MwemuError> {
    let peb_addr = emu
        .maps
        .lib32_alloc(Peb::size() as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the PEB32"))?;
    emu.maps
        .create_map("peb", peb_addr, Peb::size() as u64, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    let peb = Peb::new(0, ldr, args_addr as u32, heap_addr);
    peb.save(peb_addr, &mut emu.maps)?;

    // Reserve room for the native TEB immediately below the WoW64 TEB.
    let native_size = if wow64 { TEB64::map_size() as u64 } else { 0 };
    let native = emu
        .maps
        .lib32_alloc(native_size + TEB::map_size() as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the TEB32"))?;
    let teb_addr = native + native_size;
    if native_size != 0 {
        emu.maps
            .create_map("wow64_teb", native, native_size, Permission::READ_WRITE)
            .map_err(|error| MwemuError::new(&error))?;
    }
    emu.maps
        .create_map(
            "teb",
            teb_addr,
            TEB::map_size() as u64,
            Permission::READ_WRITE,
        )
        .map_err(|error| MwemuError::new(&error))?;
    emu.maps.memset(teb_addr, 0, TEB::map_size());
    let mut teb = TEB::new(peb_addr as u32);
    teb.nt_tib.exception_list = EXCEPTION_CHAIN_END;
    teb.nt_tib.self_pointer = teb_addr as u32;
    if let Some(child) = &emu.windows_child {
        teb.process_id = child.pid;
    }
    teb.thread_id = emu.current_thread().id as u32;
    teb.save(teb_addr, &mut emu.maps)?;
    init_activation_stack(emu, teb_addr)?;
    if emu.cfg.emulate_winapi {
        init_api_set_map(emu)?;
    }
    Ok(())
}

pub fn update_peb_image_base(emu: &mut emu::Emu, base: u32) {
    let peb = emu.maps.get_mem("peb");
    let peb_base = peb.get_base();
    emu.maps
        .write_dword(peb_base + Peb::IMAGE_BASE_ADDR_OFFSET, base);
}

#[derive(Debug, Default)]
pub struct Flink {
    flink_addr: u64,
    pub mod_base: u64,
    pub mod_name: String,
    pub pe_hdr: u64,

    pub export_table_rva: u64,
    pub export_table: u64,
    pub num_of_funcs: u64,
    pub func_name_tbl_rva: u64,
    pub func_name_tbl: u64,
}

impl Flink {
    pub fn save(&mut self, emu: &mut emu::Emu) {}

    pub fn new(emu: &mut emu::Emu) -> Flink {
        let first = emu
            .maps
            .get_map_by_name("peb")
            .and_then(|peb| emu.maps.read_dword(peb.get_base() + Peb::LDR_OFFSET))
            .and_then(|ldr| {
                emu.maps
                    .read_dword(ldr as u64 + PebLdrData::IN_LOAD_ORDER_MODULE_LIST_OFFSET)
            })
            .and_then(|head| emu.maps.read_dword(head as u64))
            .map(u64::from);
        Flink {
            flink_addr: first.unwrap_or(0),
            ..Self::default()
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

    pub fn load(&mut self, emu: &mut emu::Emu) -> bool {
        if self.flink_addr == 0 {
            *self = Self::default();
            return false;
        }
        let entry = match LdrDataTableEntry::load(self.flink_addr, &emu.maps) {
            Ok(entry) => entry,
            Err(error) => {
                log::debug!("stopping loader walk: {error}");
                *self = Self::default();
                return false;
            }
        };
        self.mod_base = entry.dll_base as u64;
        self.mod_name = emu.maps.read_wide_string(entry.base_dll_name.buffer as u64);
        self.get_pe_hdr(emu);
        self.get_export_table(emu)
    }

    pub fn set_mod_base(&mut self, base: u64, emu: &mut emu::Emu) {
        if self.flink_addr != 0
            && let Some(address) = self
                .flink_addr
                .checked_add(LdrDataTableEntry::DLL_BASE_OFFSET)
            && emu.maps.write_dword(address, base as u32)
        {
            self.mod_base = base;
        }
    }

    pub fn has_module(&self) -> bool {
        !(self.mod_base == 0 || self.flink_addr == 0)
    }

    pub fn get_pe_hdr(&mut self, emu: &mut emu::Emu) {
        self.pe_hdr = match emu
            .maps
            .read_dword(self.mod_base + PE_POINTER_OFFSET as u64)
        {
            Some(hdr) => hdr as u64,
            None => 0,
        };
    }

    pub fn get_export_table(&mut self, emu: &mut emu::Emu) -> bool {
        self.export_table = 0;
        self.export_table_rva = 0;
        self.num_of_funcs = 0;
        self.func_name_tbl = 0;
        self.func_name_tbl_rva = 0;
        if self.pe_hdr == 0 || self.mod_base == 0 {
            return false;
        }
        let Some(rva) = emu
            .maps
            .read_dword(self.mod_base + self.pe_hdr + EXPORT_DIRECTORY_OFFSET32)
            .filter(|&value| value != 0)
        else {
            return false;
        };
        let table = self.mod_base + rva as u64;
        let Some(count) = emu
            .maps
            .read_dword(table + ImageExportDirectory::NUMBER_OF_NAMES_OFFSET)
        else {
            return false;
        };
        if count > 0 {
            let Some(names) = emu
                .maps
                .read_dword(table + ImageExportDirectory::ADDRESS_OF_NAMES_OFFSET)
                .filter(|&value| value != 0)
            else {
                return false;
            };
            self.func_name_tbl_rva = names as u64;
            self.func_name_tbl = self.mod_base + names as u64;
        }
        self.export_table = table;
        self.export_table_rva = rva as u64;
        self.num_of_funcs = count as u64;
        true
    }

    pub fn get_function_ordinal(&self, emu: &mut emu::Emu, function_id: u64) -> OrdinalTable {
        named_export(
            &emu.maps,
            self.mod_base,
            self.export_table,
            self.func_name_tbl,
            function_id,
        )
        .unwrap_or_default()
    }

    pub fn get_next_flink(&self, emu: &mut emu::Emu) -> u64 {
        emu.maps.read_dword(self.flink_addr).unwrap_or(0) as u64
    }

    pub fn get_prev_flink(&self, emu: &mut emu::Emu) -> u64 {
        emu.maps
            .read_dword(self.flink_addr + ListEntry::BLINK_OFFSET)
            .unwrap_or(0) as u64
    }

    pub fn next(&mut self, emu: &mut emu::Emu) {
        self.flink_addr = self.get_next_flink(emu);
        self.load(emu);
    }
}

pub fn get_module_base(libname: &str, emu: &mut emu::Emu) -> Option<u64> {
    let mut dll_name = libname.to_lowercase();
    if !dll_name.ends_with(".dll") {
        dll_name.push_str(".dll");
    }

    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first_flink = flink.get_ptr();
    for _ in 0..MAX_LOADER_ENTRIES {
        if flink.get_ptr() == 0 {
            break;
        }
        if flink.mod_name.eq_ignore_ascii_case(libname)
            || flink.mod_name.eq_ignore_ascii_case(&dll_name)
        {
            return Some(flink.mod_base);
        }
        flink.next(emu);

        if flink.get_ptr() == first_flink || flink.get_ptr() == 0 {
            break;
        }
    }
    None
}

pub fn show_linked_modules(emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first_flink = flink.get_ptr();

    for _ in 0..MAX_LOADER_ENTRIES {
        if flink.get_ptr() == 0 {
            return;
        }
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
        flink.next(emu);
        if flink.get_ptr() == first_flink || flink.get_ptr() == 0 {
            return;
        }
    }
}

pub fn update_ldr_entry_base(libname: &str, base: u64, emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    let first = flink.get_ptr();
    flink.load(emu);
    for _ in 0..MAX_LOADER_ENTRIES {
        if flink.get_ptr() == 0 {
            break;
        }
        if flink.mod_name.eq_ignore_ascii_case(libname) {
            flink.set_mod_base(base, emu);
            return;
        }
        flink.next(emu);
        if flink.get_ptr() == first {
            break;
        }
    }
}

pub fn dynamic_unlink_module(libname: &str, emu: &mut emu::Emu) {
    let mut flink = Flink::new(emu);
    flink.load(emu);
    let first = flink.get_ptr();
    for _ in 0..MAX_LOADER_ENTRIES {
        if flink.get_ptr() == 0 {
            break;
        }
        if flink.mod_name.eq_ignore_ascii_case(libname) {
            unlink_dynamic_entry(emu, flink.get_ptr());
            break;
        }
        flink.next(emu);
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
    let peb_addr = emu.maps.get_mem("peb").get_base();
    let ldr_addr = emu.maps.read_dword(peb_addr + Peb::LDR_OFFSET).unwrap_or(0) as u64;
    if ldr_addr == 0 {
        return Err(MwemuError::new("missing PEB loader data"));
    }

    // The 32-bit load and memory lists are circular through the image entry.
    let first_flink = emu
        .maps
        .read_dword(ldr_addr + PebLdrData::IN_LOAD_ORDER_MODULE_LIST_OFFSET)
        .unwrap_or(0) as u64;
    if first_flink == 0 {
        return Err(MwemuError::new("missing load order list"));
    }
    let mut tail = first_flink;
    for _ in 0..MAX_LOADER_ENTRIES {
        let next = emu.maps.read_dword(tail).unwrap_or(0) as u64;
        if next == 0 {
            return Err(MwemuError::new("broken load order list"));
        }
        if next == first_flink {
            break;
        }
        tail = next;
    }

    let space_addr = create_ldr_entry(
        emu,
        base as u32,
        pe_off,
        libname,
        first_flink as u32,
        tail as u32,
    )?;

    let sentinel_init = ldr_addr + PebLdrData::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET;
    if let Err(error) = append_ldr_node(
        emu,
        sentinel_init,
        space_addr + LdrDataTableEntry::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
    ) {
        unlink_dynamic_entry(emu, space_addr);
        return Err(error);
    }

    // Link the new entry after the current tail and before the first entry.
    emu.maps.write_dword(tail, space_addr as u32);
    emu.maps.write_dword(
        tail + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET,
        (space_addr + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET) as u32,
    );
    emu.maps
        .write_dword(first_flink + ListEntry::BLINK_OFFSET, space_addr as u32);
    emu.maps.write_dword(
        first_flink + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET + ListEntry::BLINK_OFFSET,
        (space_addr + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET) as u32,
    );

    // Keep the list-head Blink values synchronized with the circular entries.
    emu.maps.write_dword(
        ldr_addr + PebLdrData::IN_LOAD_ORDER_MODULE_LIST_OFFSET + ListEntry::BLINK_OFFSET,
        space_addr as u32,
    );
    emu.maps.write_dword(
        ldr_addr + PebLdrData::IN_MEMORY_ORDER_MODULE_LIST_OFFSET + ListEntry::BLINK_OFFSET,
        (space_addr + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET) as u32,
    );
    Ok(space_addr)
}

pub fn create_ldr_entry(
    emu: &mut emu::Emu,
    base: u32,
    entry_point: u32,
    libname: &str,
    next_flink: u32,
    prev_flink: u32,
) -> Result<u64, MwemuError> {
    let names = LdrNames::new(libname)
        .ok_or_else(|| MwemuError::new("module path exceeds the UNICODE_STRING length limit"))?;
    let libname = names.base;
    let sz = LdrDataTableEntry::size() as u64 + names.storage_size().max(LDR_NAME_RESERVE);
    let space_addr = emu
        .maps
        .alloc(sz)
        .ok_or_else(|| MwemuError::new(&format!("cannot allocate loader entry for {libname}")))?;
    let lib = format!("{libname}.ldr");

    // Loader placeholders have a list entry but no mapped image header.
    let (base_addr, image_sz) = if base != 0 {
        (
            base,
            emu.maps.pe_image_size(base as u64).unwrap_or_default(),
        )
    } else {
        let Ok(address) = u32::try_from(space_addr) else {
            return Err(MwemuError::new(
                "loader entry exceeds the x86 address space",
            ));
        };
        (address, 0)
    };
    let image_name = names
        .image_basename(emu, base as u64)
        .and_then(|addr| u32::try_from(addr).ok());
    let mem = emu
        .maps
        .create_map(&lib, space_addr, sz, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    mem.write_byte(space_addr + sz - 1, 0x61);

    let mut ldr = LdrDataTableEntry::new();
    if next_flink != 0 {
        ldr.in_load_order_links.flink = next_flink;
        ldr.in_load_order_links.blink = prev_flink;
        ldr.in_memory_order_links.flink =
            next_flink + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
        ldr.in_memory_order_links.blink =
            prev_flink + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
    } else {
        ldr.in_load_order_links.flink = space_addr as u32;
        ldr.in_load_order_links.blink = space_addr as u32;
        ldr.in_memory_order_links.flink =
            space_addr as u32 + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
        ldr.in_memory_order_links.blink =
            space_addr as u32 + LdrDataTableEntry::IN_MEMORY_ORDER_LINKS_OFFSET as u32;
    }
    ldr.dll_base = base_addr;
    ldr.entry_point = entry_point;
    ldr.size_of_image = image_sz;
    ldr.full_dll_name.length = names.full_capacity - 2;
    ldr.full_dll_name.maximum_length = names.full_capacity;
    ldr.full_dll_name.buffer = space_addr as u32 + LdrDataTableEntry::size() as u32;
    ldr.base_dll_name.length = names.base_capacity - 2;
    ldr.base_dll_name.maximum_length = names.base_capacity;
    ldr.base_dll_name.buffer =
        image_name.unwrap_or(ldr.full_dll_name.buffer + names.basename_offset() as u32);
    ldr.flags = 0;
    ldr.load_count = 0;
    ldr.tls_index = 0;
    let hash_links_addr = (space_addr + LdrDataTableEntry::HASH_LINKS_OFFSET) as u32;
    ldr.hash_links.flink = hash_links_addr;
    ldr.hash_links.blink = hash_links_addr;
    mem.write_wide_string(u64::from(ldr.full_dll_name.buffer), &names.full);
    ldr.save(space_addr, &mut emu.maps)?;
    if next_flink != 0
        && let Err(error) = link_ldr_hash(emu, space_addr, libname)
    {
        emu.maps.dealloc(space_addr);
        return Err(error);
    }

    Ok(space_addr)
}
