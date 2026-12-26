use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::emu;
use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::modules::main_module_path;
use crate::winapi::environment_store;
use crate::windows::peb::peb64::ldr::create_ldr_entry;
use crate::windows::peb::{
    command_line, init_activation_stack, init_api_set_map, init_ldr_hash_table, init_loader_data,
    unicode_capacity,
};
use crate::windows::structures::{
    LdrDataTableEntry64, Peb64, PebLdrData64, RtlUserProcessParameters64, Structure, TEB64,
    UnicodeString64, heap64,
};

/// `PEB+0x90` (`system_dependent_07`): ntdll reads this as a pointer in loader / API-set helpers.
/// Real CSRSS/kernel fills it; under emulation `LdrInitializeThunk` (and related code) often leaves
/// this NULL, which makes loader code fault. If the slot is NULL or points at unmapped memory,
/// install or reuse a dedicated zero-filled page and write its base to `PEB+0x90`.
pub fn ensure_peb_system_dependent_07(emu: &mut emu::Emu) {
    if !emu.cfg.arch.is_64bits() {
        return;
    }
    let peb_base = match emu.maps.get_map_by_name("peb") {
        Some(m) => m.get_base(),
        None => return,
    };
    let cur = emu
        .maps
        .read_qword(peb_base + Peb64::SYSTEM_DEPENDENT_07_OFFSET)
        .unwrap_or(0);
    if cur != 0 && emu.maps.is_mapped(cur) {
        return;
    }

    const SD07_NAME: &str = "peb_system_dependent_07";
    const SD07_SZ: u64 = PAGE_SIZE;
    let sd07 = if let Some(m) = emu.maps.get_map_by_name(SD07_NAME) {
        m.get_base()
    } else {
        let base = emu.maps.map(SD07_NAME, SD07_SZ, Permission::READ_WRITE);
        emu.maps.memset(base, 0, SD07_SZ as usize);
        base
    };
    emu.maps
        .write_qword(peb_base + Peb64::SYSTEM_DEPENDENT_07_OFFSET, sd07);
}

pub fn init_ldr(emu: &mut emu::Emu) -> Result<u64, MwemuError> {
    let ldr_sz = PebLdrData64::size() + 100;
    let ldr_addr = emu
        .maps
        .lib64_alloc(ldr_sz as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the LDR"))?;
    emu.maps
        .create_map("ldr", ldr_addr, ldr_sz as u64, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    let image_path = main_module_path(emu);
    let module_entry = create_ldr_entry(emu, 0, 0, &image_path, 0, 0)?;
    let mut ldr = PebLdrData64::new();
    ldr.initializated = 1;
    ldr.in_load_order_module_list.flink = module_entry;
    ldr.in_load_order_module_list.blink = module_entry;
    ldr.in_memory_order_module_list.flink =
        module_entry + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
    ldr.in_memory_order_module_list.blink =
        module_entry + LdrDataTableEntry64::IN_MEMORY_ORDER_LINKS_OFFSET;
    // Only DLLs participate in initialization order. The EXE remains in load and memory order.
    let init_head = ldr_addr + PebLdrData64::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET;
    ldr.in_initialization_order_module_list.flink = init_head;
    ldr.in_initialization_order_module_list.blink = init_head;
    ldr.save(ldr_addr, &mut emu.maps)?;
    init_ldr_hash_table(emu, module_entry, &image_path)?;

    Ok(ldr_addr)
}

/// Peek the PE Characteristics field of `filename` to tell whether it is a DLL
/// or an EXE without doing the full PE load. Returns `Some(true)` for a DLL
/// (`IMAGE_FILE_DLL = 0x2000`), `Some(false)` for an EXE, or `None` if the
/// file cannot be parsed.
pub fn pe_is_dll(filename: &str) -> Option<bool> {
    if filename.is_empty() {
        return None;
    }
    let mut f = fs::File::open(filename).ok()?;
    let mut hdr = [0u8; 0x140];
    let _ = f.read(&mut hdr).ok()?;
    if hdr[0] != b'M' || hdr[1] != b'Z' {
        return None;
    }
    let e_lfanew = u32::from_le_bytes([hdr[0x3c], hdr[0x3d], hdr[0x3e], hdr[0x3f]]) as usize;
    // COFF FileHeader.Characteristics is at e_lfanew+4 (Signature) +18.
    let char_off = e_lfanew + 4 + 18;
    if char_off + 2 > hdr.len() {
        // Header straddles past the slurped chunk — fetch the bytes directly.
        let mut f = fs::File::open(filename).ok()?;
        f.seek(SeekFrom::Start(char_off as u64)).ok()?;
        let mut buf = [0u8; 2];
        f.read_exact(&mut buf).ok()?;
        let ch = u16::from_le_bytes(buf);
        return Some((ch & 0x2000) != 0);
    }
    let ch = u16::from_le_bytes([hdr[char_off], hdr[char_off + 1]]);
    Some((ch & 0x2000) != 0)
}

/// If `cfg.filename` is an EXE (not a DLL), set `cfg.exe_name` to its
/// basename so PEB/LDR setup uses the real image name instead of the
/// generic "loader.exe" placeholder. Idempotent; safe to call before
/// PEB init. Leaves the default in place for DLLs and shellcode.
pub fn refresh_exe_name_from_filename(emu: &mut emu::Emu) {
    let basename: String = Path::new(&emu.cfg.filename)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_default();
    if basename.is_empty() {
        return;
    }
    if matches!(pe_is_dll(&emu.cfg.filename), Some(false)) {
        emu.cfg.exe_name = basename;
    }
}

pub(crate) fn current_parameters(maps: &Maps) -> Option<u64> {
    if let Some(peb) = maps.get_map_by_name("peb")
        && let Some(params) = maps.read_qword(peb.get_base() + Peb64::PROCESS_PARAMETERS_OFFSET)
        && params != 0
    {
        return Some(params);
    }
    maps.get_map_by_name("RtlUserProcessParameters64")
        .map(|map| map.get_base())
}

pub fn init_arguments(emu: &mut emu::Emu) -> Result<u64, MwemuError> {
    let image_path = main_module_path(emu);
    let command = command_line(emu, &image_path);
    let mut params_struct = RtlUserProcessParameters64::new();
    let mut block_size = RtlUserProcessParameters64::size() as u64;
    // LdrInitializeThunk copies Length bytes and rebases these three string pointers.
    let mut strings = [
        (&mut params_struct.dll_path, ""),
        (&mut params_struct.image_path_name, image_path.as_str()),
        (&mut params_struct.command_line, command.as_str()),
    ];
    for (descriptor, text) in &mut strings {
        let capacity = unicode_capacity(text)?;
        **descriptor = UnicodeString64 {
            length: capacity - size_of::<u16>() as u16,
            maximum_length: capacity,
            buffer: block_size,
            ..Default::default()
        };
        block_size += capacity as u64;
    }
    let Some(block) = emu
        .maps
        .alloc_rw_pages("RtlUserProcessParameters64", block_size)
    else {
        return Err(MwemuError::new(
            "cannot allocate the x64 process parameters",
        ));
    };
    let addr = block.get_base();
    for (descriptor, text) in strings {
        descriptor.buffer += addr;
        block.write_wide_string(descriptor.buffer, text);
    }
    params_struct.length = block_size as u32;
    params_struct.maximum_length = block_size as u32;
    params_struct.save(addr, &mut emu.maps)?;
    environment_store::initialize(emu).map_err(|error| {
        MwemuError::new(&format!(
            "cannot initialize the process environment: {error}"
        ))
    })?;
    Ok(addr)
}

fn init_process_blocks(emu: &mut emu::Emu, bootstrap_heap: bool) -> Result<(), MwemuError> {
    let ldr = init_ldr(emu)?;
    let params_addr = init_arguments(emu)?;

    let peb_addr = emu
        .maps
        .lib64_alloc(Peb64::size() as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the PEB64"))?;
    emu.maps
        .create_map(
            "peb",
            peb_addr,
            Peb64::size() as u64,
            Permission::READ_WRITE,
        )
        .map_err(|error| MwemuError::new(&error))?;
    let process_heap = if bootstrap_heap {
        init_process_heap(emu)?
    } else {
        emu.heap_addr
    };
    let peb = Peb64::new(0, ldr, params_addr, process_heap);
    peb.save(peb_addr, &mut emu.maps)?;

    let teb_addr = emu
        .maps
        .lib64_alloc(TEB64::map_size() as u64)
        .ok_or_else(|| MwemuError::new("cannot alloc the TEB64"))?;
    emu.maps
        .create_map(
            "teb",
            teb_addr,
            TEB64::map_size() as u64,
            Permission::READ_WRITE,
        )
        .map_err(|error| MwemuError::new(&error))?;
    emu.maps.memset(teb_addr, 0, TEB64::map_size());
    let mut teb = TEB64::new(peb_addr);
    if let Some(child) = &emu.windows_child {
        teb.process_id = child.pid as u64;
    }
    teb.thread_id = emu.current_thread().id;
    teb.save(teb_addr, &mut emu.maps)?;

    init_activation_stack(emu, teb_addr)
}

pub fn init_peb(emu: &mut emu::Emu) -> Result<(), MwemuError> {
    init_process_blocks(emu, false)?;
    ensure_peb_system_dependent_07(emu);
    Ok(())
}

/// Allocate and initialize a minimal Windows `_HEAP` (x64) structure.
fn init_process_heap(emu: &mut emu::Emu) -> Result<u64, MwemuError> {
    let heap_sz = PAGE_SIZE;
    let h = emu
        .maps
        .lib64_alloc(heap_sz)
        .ok_or_else(|| MwemuError::new("cannot alloc fake ProcessHeap"))?;
    let heap = emu
        .maps
        .create_map("process_heap", h, heap_sz, Permission::READ_WRITE)
        .map_err(|error| MwemuError::new(&error))?;
    heap64::initialize_bootstrap(heap)?;
    Ok(h)
}

/// Minimal PEB/TEB for `--init` / `ssdt_use_ldr_initialize_thunk`.
pub fn init_peb_teb_empty(emu: &mut emu::Emu) -> Result<(), MwemuError> {
    init_process_blocks(emu, true)?;
    init_api_set_map(emu)?;
    ensure_peb_system_dependent_07(emu);
    init_loader_data(emu)
}

pub fn update_peb_image_base(emu: &mut emu::Emu, base: u64) {
    let peb = emu.maps.get_mem("peb");
    let peb_base = peb.get_base();
    emu.maps
        .write_qword(peb_base + Peb64::IMAGE_BASE_ADDR_OFFSET, base);
}
