use crate::windows::structures::UnicodeString;
use std::fs;
use std::path::Path;

use byteorder::{ByteOrder, LE};
use goblin::pe::PE;
use goblin::pe::header::COFF_MACHINE_X86_64;
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use rs_header::pe::pe64::PE64;

use super::alpc;
use crate::api::abi::windows::{WindowsAbi, WindowsAbi::WinSyscall};
use crate::api::windows::common::{memory as memory_api, ntdll, object_manager};
use crate::emu::Emu;
use crate::emu::loaders::image_regions;
use crate::emu::object_handle::{FileImageSection, SectionHandle};
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, MemoryKind, PAGE_SIZE, align_up};
use crate::syscall::windows::syscall64::sync::next_handle;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::process::require_memory_access;
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::{PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION};
use crate::windows::constants::syscalls::*;
use crate::windows::structures::{Structure, UnicodeString64};

/// Runs immediately before `mov rax, qword ptr [rsi]` inside **ntdll** while `RSI` points at
/// emulated heap backing (`ALLOC64_*`).  ntdll `memset`s after `NtAllocateVirtualMemory*` and
/// clears Flink/Blink; self-link when both are still zero.
///
/// Does NOT apply when the instruction that immediately follows the load is a null-check of the
/// destination register (`test reg,reg` or `cmp reg,0`).  In that case the calling code handles
/// an empty/null LIST_ENTRY explicitly and the self-link would send execution down the wrong path
/// (e.g. the loader worker-thread list in `LdrInitializeThunk`).
pub fn ntdll_heap_list_walk_fixup(emu: &mut Emu, ins: &Instruction, rip: u64) {
    if !emu.cfg.emulate_winapi {
        return;
    }
    // Cheap instruction-shape checks FIRST (they run per-instruction, so the
    // expensive map lookup below must only happen for the handful of candidates).
    // We only care about `mov r64, [rsi]`.
    if ins.mnemonic() != Mnemonic::Mov || ins.op_count() < 2 {
        return;
    }
    if ins.op1_kind() != OpKind::Memory {
        return;
    }
    if ins.memory_base() != Register::RSI || ins.memory_index() != Register::None {
        return;
    }
    if ins.memory_displacement64() != 0 {
        return;
    }
    // Code lives in per-section maps (`ntdll.text`, …), not only the small `ntdll.pe` header map.
    let in_ntdll = emu
        .maps
        .get_mem_by_addr(rip)
        .map(|m| {
            let n = m.get_name();
            n == "ntdll.pe" || n.starts_with("ntdll.")
        })
        .unwrap_or(false);
    if !in_ntdll {
        return;
    }

    let rsi = emu.regs().rsi;
    if !(ALLOC64_MIN..ALLOC64_MAX).contains(&rsi) {
        return;
    }
    if !emu.maps.is_mapped(rsi) || !emu.maps.is_mapped(rsi + 8) {
        return;
    }
    if emu.maps.read_qword(rsi).unwrap_or(1) != 0 || emu.maps.read_qword(rsi + 8).unwrap_or(1) != 0
    {
        return;
    }

    // If the next instruction is a null-check on the loaded value the caller handles the
    // empty-list case itself — applying the self-link fixup here would bypass that branch.
    //   test r64,r64  =>  48 85 xx
    //   test r32,r32  =>  85 xx
    //   cmp  r64,imm8 =>  48 83 Fx xx  (e.g. cmp rax,0 = 48 83 F8 00)
    let next = rip.wrapping_add(ins.len() as u64);
    let b0 = emu.maps.read_byte(next).unwrap_or(0);
    let b1 = emu.maps.read_byte(next.wrapping_add(1)).unwrap_or(0);
    let next_is_null_check = (b0 == 0x48 && b1 == 0x85)  // test r64,r64
        || b0 == 0x85                                      // test r32,r32
        || (b0 == 0x48 && b1 == 0x83); // cmp r64,imm8
    if next_is_null_check {
        return;
    }

    let _ = emu.maps.write_qword(rsi, rsi);
    let _ = emu.maps.write_qword(rsi + 8, rsi);
}

pub fn nt_query_virtual_memory(emu: &mut Emu, call: WindowsAbi) {
    let class = api_try!(emu, call.arg(emu, 2));
    if class == MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION {
        NtApi::NtQueryVirtualMemory.invoke(emu, call);
        return;
    }

    let process = api_try!(emu, call.arg(emu, 0));
    let address = api_try!(emu, call.arg(emu, 1));
    let output = api_try!(emu, call.arg(emu, 3));
    let length = api_try!(emu, call.arg(emu, 4));
    let returned = api_try!(emu, call.arg(emu, 5));
    log_orange!(
        emu,
        "NtQueryVirtualMemory process={process:#x} address={address:#x} class={class:#x} output={output:#x} length={length:#x} return_length={returned:#x}"
    );

    if let Err(status) = require_memory_access(emu, process, PROCESS_QUERY_INFORMATION) {
        return call.set_return(emu, status);
    }
    if returned != 0 && !memory_api::writable_pointer(emu, returned) {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }

    let result = match class {
        MEMORY_INFORMATION_CLASS_MEMORY_PRIVILEGED_BASIC_INFORMATION => {
            memory_api::query(emu, address, output, length)
        }
        MEMORY_INFORMATION_CLASS_MEMORY_REGION_INFORMATION
        | MEMORY_INFORMATION_CLASS_MEMORY_REGION_INFORMATION_EX => {
            let extended = class == MEMORY_INFORMATION_CLASS_MEMORY_REGION_INFORMATION_EX;
            query_region(emu, address, output, length, extended)
        }
        MEMORY_INFORMATION_CLASS_MEMORY_WORKING_SET_EX_INFORMATION => {
            query_working_set(emu, output, length)
        }
        MEMORY_INFORMATION_CLASS_MEMORY_IMAGE_INFORMATION
        | MEMORY_INFORMATION_CLASS_MEMORY_IMAGE_EXTENSION_INFORMATION => {
            query_image(emu, address, output, length)
        }
        MEMORY_INFORMATION_CLASS_MEMORY_MAPPED_FILENAME_INFORMATION => {
            // Even a truncated name reports the length of the full path.
            let status = query_mapped_filename(emu, address, output, length, returned);
            return call.set_return(emu, status);
        }
        _ => Err(STATUS_INVALID_INFO_CLASS),
    };
    let status = match result {
        Err(status) => status,
        Ok(size) if returned != 0 && !memory_api::write_pointer(emu, returned, size) => {
            STATUS_ACCESS_VIOLATION
        }
        Ok(_) => STATUS_SUCCESS,
    };
    call.set_return(emu, status);
}

fn write_query(emu: &mut Emu, output: u64, bytes: &[u8]) -> Result<u64, u64> {
    let size = bytes.len() as u64;
    if !emu.maps.validate_write_range(output, size) || !emu.maps.write_bytes(output, bytes) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    Ok(size)
}

fn query_region(
    emu: &mut Emu,
    address: u64,
    output: u64,
    length: u64,
    extended: bool,
) -> Result<u64, u64> {
    let pointer = memory_api::pointer_size(emu) as usize;
    let protection = pointer;
    let region_type_offset = protection + size_of::<u32>();
    let size_offset = region_type_offset + size_of::<u32>();
    let commit = size_offset + pointer;
    let size = commit + pointer + if extended { 2 * pointer } else { 0 };
    if length < size as u64 {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }

    let info = emu.maps.query_memory(address);
    let Some(state) = info.state else {
        return Err(STATUS_INVALID_ADDRESS);
    };
    let (region_size, committed) = if let Some(allocation) = emu.maps.allocation_at(address) {
        let committed = allocation
            .runs(allocation.base, allocation.size)
            .into_iter()
            .filter(|(_, _, state)| state.committed)
            .map(|(_, size, _)| size)
            .sum();
        (allocation.size, committed)
    } else {
        let size = emu
            .maps
            .find_pe_image_info(address)
            .map(|(_, size)| size)
            .or_else(|| {
                emu.maps
                    .get_mem_by_addr(address)
                    .map(|mem| mem.size() as u64)
            })
            .ok_or(STATUS_INVALID_ADDRESS)?;
        (size, if state.committed { size } else { 0 })
    };
    let region_type = match info.kind {
        MemoryKind::Private => MEMORY_REGION_PRIVATE,
        MemoryKind::Mapped => MEMORY_REGION_MAPPED_DATA_FILE,
        MemoryKind::Image => MEMORY_REGION_MAPPED_IMAGE,
    };
    // The guest has a single memory partition and no NUMA preference.
    const MAX_BYTES: usize = 6 * size_of::<u64>();
    let mut bytes = [0; MAX_BYTES];
    for (field, value) in [
        (0, info.allocation_base),
        (size_offset, region_size),
        (commit, committed),
    ] {
        bytes[field..field + pointer].copy_from_slice(&value.to_le_bytes()[..pointer]);
    }
    LE::write_u32(&mut bytes[protection..], info.allocation_protection);
    LE::write_u32(&mut bytes[region_type_offset..], region_type);
    write_query(emu, output, &bytes[..size])
}

fn query_working_set(emu: &mut Emu, output: u64, length: u64) -> Result<u64, u64> {
    let pointer_size = memory_api::pointer_size(emu);
    let entry_size = 2 * pointer_size;
    const VALID: u64 = 1;
    const PROTECTION_SHIFT: u32 = 4;
    const PROTECTION_MASK: u32 = 0x7ff;
    const SHARED: u64 = 1 << 15;

    if length == 0 || !length.is_multiple_of(entry_size) {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }
    if output == 0
        || !usize::try_from(length).is_ok_and(|size| {
            emu.maps
                .can_access_range(output, size, Permission::READ_WRITE)
        })
    {
        return Err(STATUS_ACCESS_VIOLATION);
    }

    // The emulator has no page eviction. Committed guest pages count as resident.
    for index in 0..length / entry_size {
        let entry = output + index * entry_size;
        let address = memory_api::read_pointer(emu, entry).ok_or(STATUS_ACCESS_VIOLATION)?;
        let info = emu.maps.query_memory(address);
        let mut attributes = 0;
        if let Some(page) = info.state.filter(|page| page.committed) {
            attributes = VALID | (((page.protection & PROTECTION_MASK) as u64) << PROTECTION_SHIFT);
            if info.kind != MemoryKind::Private {
                attributes |= SHARED;
            }
        }
        if !memory_api::write_pointer(emu, entry + pointer_size, attributes) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
    }
    Ok(length)
}

// Win11 loader startup also asks for the extension class. Model the image
// descriptor with no extension flags until the guest requests finer detail.
fn query_image(emu: &mut Emu, address: u64, output: u64, length: u64) -> Result<u64, u64> {
    let width = memory_api::pointer_size(emu) as usize;
    let required = 3 * width;
    if length < required as u64 {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }
    let (base, size) = emu
        .maps
        .find_pe_image_info(address)
        .ok_or(STATUS_INVALID_ADDRESS)?;
    let mut bytes = [0; 3 * size_of::<u64>()];
    bytes[..width].copy_from_slice(&base.to_le_bytes()[..width]);
    bytes[width..2 * width].copy_from_slice(&size.to_le_bytes()[..width]);
    write_query(emu, output, &bytes[..required])
}

fn query_mapped_filename(
    emu: &mut Emu,
    address: u64,
    output: u64,
    length: u64,
    returned: u64,
) -> u64 {
    let base = emu
        .maps
        .allocation_at(address)
        .map(|allocation| allocation.base)
        .or_else(|| {
            emu.maps
                .get_mem_by_addr(address)
                .map(|region| region.get_base())
        });
    let filename = base
        .and_then(|base| emu.section_view_dll.get(&base))
        .cloned()
        .or_else(|| {
            let (image_base, _) = emu.maps.find_pe_image_info(address)?;
            let stem = emu.maps.get_addr_name(image_base)?.strip_suffix(".pe")?;
            Some(format!("{stem}.dll"))
        });
    let Some(filename) = filename else {
        return STATUS_NOT_MAPPED_VIEW;
    };
    let path = format!(r"\Device\HarddiskVolume2\Windows\System32\{filename}");
    const TERMINATOR: u16 = size_of::<u16>() as u16;
    let mut bytes: Vec<u8> = path
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let descriptor = 2 * memory_api::pointer_size(emu);
    let needed = descriptor + bytes.len() as u64;
    if returned != 0 && !memory_api::write_pointer(emu, returned, needed) {
        return STATUS_ACCESS_VIOLATION;
    }
    if length < descriptor {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    let capacity = length.min(needed) - descriptor;
    let maximum_length = u16::try_from(capacity).unwrap_or(u16::MAX) & !1;
    if maximum_length < TERMINATOR {
        return STATUS_BUFFER_OVERFLOW;
    }
    bytes.truncate(maximum_length as usize);
    let name_length = maximum_length - TERMINATOR;
    bytes[name_length as usize..].fill(0);
    if !emu
        .maps
        .validate_write_range(output, descriptor + maximum_length as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let buffer = output + descriptor;
    let saved = if emu.cfg.arch.is_64bits() {
        UnicodeString64 {
            length: name_length,
            maximum_length,
            padding: 0,
            buffer,
        }
        .save(output, &mut emu.maps)
    } else {
        UnicodeString {
            length: name_length,
            maximum_length,
            buffer: buffer as u32,
        }
        .save(output, &mut emu.maps)
    };
    if saved.is_err() || !emu.maps.write_bytes(buffer, &bytes) {
        return STATUS_ACCESS_VIOLATION;
    }
    if length < needed {
        STATUS_BUFFER_OVERFLOW
    } else {
        STATUS_SUCCESS
    }
}

pub fn nt_allocate_virtual_memory(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtAllocateVirtualMemory.invoke(emu, call);
}

pub fn nt_allocate_virtual_memory_ex(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtAllocateVirtualMemoryEx.invoke(emu, call);
}

pub fn nt_free_virtual_memory(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtFreeVirtualMemory.invoke(emu, call);
}

pub fn nt_protect_virtual_memory(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtProtectVirtualMemory.invoke(emu, call);
}

pub fn nt_read_virtual_memory(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtReadVirtualMemory.invoke(emu, call);
}

pub fn nt_write_virtual_memory(emu: &mut Emu) {
    let call = WinSyscall;
    NtApi::NtWriteVirtualMemory.invoke(emu, call);
}

/// `NtUnmapViewOfSection` — unmaps anonymous section views created by
/// `NtMapViewOfSection`. Resident system DLL images are
/// kept intact because their PE sections, LDR entries, and export indexes
/// must survive; only `section_view_*` regions are actually deallocated.
pub fn nt_unmap_view_of_section(emu: &mut Emu) {
    let process_handle = emu.regs().rcx;
    let base = emu.regs().rdx;

    let map_name = emu
        .maps
        .get_addr_name(base)
        .unwrap_or("<unmapped>")
        .to_string();

    if let Err(status) = require_memory_access(emu, process_handle, PROCESS_VM_OPERATION) {
        log_orange!(
            emu,
            "syscall 0x{:x}: NtUnmapViewOfSection handle=0x{:x} base=0x{:x} [{}] rejected",
            WIN64_NTUNMAPVIEWOFSECTION,
            process_handle,
            base,
            map_name,
        );
        emu.regs_mut().rax = status;
        return;
    }

    if emu
        .maps
        .allocation_at(base)
        .is_some_and(|region| region.kind == MemoryKind::Mapped)
    {
        NtApi::NtUnmapViewOfSection.invoke(emu, WinSyscall);
        return;
    }
    if map_name.starts_with("section_view_") {
        log_orange!(
            emu,
            "syscall 0x{:x}: NtUnmapViewOfSection handle=0x{:x} base=0x{:x} [{}] → unmapped",
            WIN64_NTUNMAPVIEWOFSECTION,
            process_handle,
            base,
            map_name,
        );
        if let Some(allocation) = emu.maps.allocation_at(base)
            && allocation.kind == MemoryKind::Image
        {
            let start = allocation.base;
            let size = allocation.size;
            emu.maps.unmap_range(start, size);
            emu.section_view_dll.remove(&start);
        } else {
            emu.maps.dealloc(base);
            emu.section_view_dll.remove(&base);
        }
    } else {
        log_orange!(
            emu,
            "syscall 0x{:x}: NtUnmapViewOfSection handle=0x{:x} base=0x{:x} [{}] → kept (DLL image)",
            WIN64_NTUNMAPVIEWOFSECTION,
            process_handle,
            base,
            map_name,
        );
    }

    emu.regs_mut().rax = STATUS_SUCCESS;
}

fn mapped_dll(emu: &Emu, address: u64) -> Option<String> {
    let map = emu.maps.get_mem_by_addr(address)?;
    let base = emu
        .maps
        .allocation_at(address)
        .map_or(map.get_base(), |image| image.base);
    if let Some(name) = emu.section_view_dll.get(&base) {
        return Some(name.clone());
    }
    // Loaded images have a header map and separately named sections.
    let (stem, _) = map.get_name().rsplit_once('.')?;
    emu.maps.get_map_by_name(&format!("{stem}.pe"))?;
    Some(format!("{stem}.dll"))
}

pub fn nt_are_mapped_files_the_same(emu: &mut Emu) {
    let call = WinSyscall;
    let [image, view] = api_try!(emu, call.args(emu));
    let same = mapped_dll(emu, image)
        .zip(mapped_dll(emu, view))
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(&right));
    let status = if same {
        STATUS_SUCCESS
    } else {
        STATUS_NOT_SAME_DEVICE
    };
    log_orange!(
        emu,
        "NtAreMappedFilesTheSame image={image:#x} view={view:#x} => {status:#x}"
    );
    call.set_return(emu, status);
}

fn section_view_base(emu: &mut Emu, size: u64, requested_base: u64) -> Result<u64, u64> {
    Ok(if requested_base == 0 {
        emu.maps.lib64_alloc(size).ok_or(STATUS_NO_MEMORY)?
    } else {
        if !requested_base.is_multiple_of(ALLOCATION_GRANULARITY) {
            return Err(STATUS_MAPPED_ALIGNMENT);
        }
        if requested_base
            .checked_add(size)
            .is_none_or(|end| end > USER64_ADDRESS_LIMIT)
            || emu.maps.overlaps(requested_base, size)
        {
            return Err(STATUS_CONFLICTING_ADDRESSES);
        }
        requested_base
    })
}

/// Build a minimal stub PE image for a virtual SYSTEM32 DLL.
/// The image has a single .text section whose DllMain returns TRUE so the
/// loader's LdrpInitializeNode succeeds without executing real DLL code.
fn map_stub_dll(emu: &mut Emu, dll: &str, requested_base: u64) -> Result<(u64, u64), u64> {
    const STUB_IMAGE_SIZE: u64 = 0x2000; // 2 pages: headers + .text
    let size = align_up(STUB_IMAGE_SIZE, PAGE_SIZE).ok_or(STATUS_INVALID_IMAGE_FORMAT)?;
    let base = section_view_base(emu, size, requested_base)?;
    let name = format!("section_view_{base:x}");
    emu.maps
        .create_map(&name, base, size, Permission::READ_WRITE_EXECUTE)
        .map_err(|_| STATUS_NO_MEMORY)?;

    // --- DOS header ---
    emu.maps.write_word(base, 0x5A4D); // e_magic = "MZ"
    emu.maps.write_dword(base + 0x3C, 0x80); // e_lfanew

    // --- PE signature ---
    let pe = base + 0x80;
    emu.maps.write_dword(pe, 0x0000_4550); // "PE\0\0"

    // --- COFF header (20 bytes) ---
    let coff = pe + 4;
    emu.maps.write_word(coff, 0x8664); // Machine = AMD64
    emu.maps.write_word(coff + 2, 1); // NumberOfSections
    emu.maps.write_word(coff + 16, 0xF0); // SizeOfOptionalHeader
    emu.maps.write_word(coff + 18, 0x2022); // Characteristics = DLL | EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

    // --- Optional header 64 (240 = 0xF0 bytes) ---
    let opt = coff + 20;
    emu.maps.write_word(opt, 0x020B); // Magic = PE32+
    // AddressOfEntryPoint: points to DllMain stub in .text at RVA 0x1000
    emu.maps.write_dword(opt + 16, 0x1000);
    emu.maps.write_qword(opt + 24, base); // ImageBase
    emu.maps.write_dword(opt + 32, 0x1000); // SectionAlignment
    emu.maps.write_dword(opt + 36, 0x200); // FileAlignment
    emu.maps.write_dword(opt + 56, STUB_IMAGE_SIZE as u32); // SizeOfImage
    emu.maps.write_dword(opt + 60, 0x200); // SizeOfHeaders
    emu.maps.write_dword(opt + 64, 0); // CheckSum
    emu.maps.write_word(opt + 68, 2); // Subsystem = GUI
    emu.maps.write_word(opt + 70, 0x160); // DllCharacteristics = DYNAMIC_BASE | NX_COMPAT | HIGH_ENTROPY_VA
    emu.maps.write_dword(opt + 108, 16); // NumberOfRvaAndSizes

    // --- Section header (.text) ---
    let sect = opt + 0xF0;
    // Name: ".text\0\0\0"
    emu.maps.write_dword(sect, 0x7865_742E); // ".tex"
    emu.maps.write_byte(sect + 4, b't');
    emu.maps.write_dword(sect + 8, 0x10); // VirtualSize
    emu.maps.write_dword(sect + 12, 0x1000); // VirtualAddress (RVA)
    emu.maps.write_dword(sect + 16, 0x200); // SizeOfRawData
    emu.maps.write_dword(sect + 20, 0x200); // PointerToRawData
    emu.maps.write_dword(sect + 36, 0x6000_0020); // Characteristics = CODE | EXECUTE | READ

    // --- DllMain stub at RVA 0x1000 ---
    // BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) { return TRUE; }
    // x64:  mov eax, 1  /  ret
    let entry = base + 0x1000;
    emu.maps.write_byte(entry, 0xB8); // mov eax, ...
    emu.maps.write_dword(entry + 1, 1); // ... 1
    emu.maps.write_byte(entry + 5, 0xC3); // ret

    log::trace!("map_stub_dll: mapped virtual DLL {dll:?} at 0x{base:x} size=0x{size:x}",);

    emu.section_view_dll.insert(base, dll.to_string());
    Ok((base, size))
}

fn map_file_section(
    emu: &mut Emu,
    section: &FileImageSection,
    requested_base: u64,
) -> Result<(u64, u64), u64> {
    let dll = section.name.as_str();
    let stem = dll.strip_suffix(".dll").unwrap_or(dll);
    let Some(source) = emu
        .maps
        .get_map_by_name(&format!("{stem}.pe"))
        .map(|map| map.get_base())
    else {
        // NtOpenFile records the basename in the guest DLL cache. The image can be
        // mapped as a file section before any module by this name has been loaded.
        if dll.is_empty() || dll.contains(['/', '\\', ':']) || !dll.ends_with(".dll") {
            return Err(STATUS_INVALID_IMAGE_FORMAT);
        }
        let raw = match emu.ensure_maps_dll(dll) {
            Some(path) => fs::read(path).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?,
            None if emu.virtual_system32_dlls.contains(dll) => {
                // Virtual SYSTEM32 stub: the DLL is not in maps_folder but
                // was opened successfully (NtOpenFile returned SUCCESS for a
                // virtual SYSTEM32 DLL). Build a minimal PE image whose
                // DllMain immediately returns TRUE so the loader proceeds.
                let result = map_stub_dll(emu, dll, requested_base)?;
                if section.no_execute
                    && let Some(map) = emu.maps.get_mem_by_addr_mut(result.0)
                {
                    map.set_permission(Permission::READ);
                }
                return Ok(result);
            }
            None => return Err(STATUS_INVALID_IMAGE_FORMAT),
        };
        let pe = PE::parse(&raw).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?;
        if !pe.is_64 || pe.header.coff_header.machine != COFF_MACHINE_X86_64 {
            return Err(STATUS_INVALID_IMAGE_FORMAT);
        }
        let image = PE64::parse(dll, &raw).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?;
        let layout = image.image_layout();
        let size = layout.mapped_size();
        if size == 0 || size > emu.maps.max_alloc_size {
            return Err(STATUS_INVALID_IMAGE_FORMAT);
        }
        let requested_base = if section.no_execute || image.can_relocate(&raw) {
            requested_base
        } else if requested_base == 0 || requested_base == image.opt.image_base {
            image.opt.image_base
        } else {
            return Err(STATUS_CONFLICTING_ADDRESSES);
        };
        let base = section_view_base(emu, size, requested_base)?;
        let mut regions = image_regions(&format!("section_view_{base:x}"), &raw, layout);
        if section.no_execute {
            for region in &mut regions {
                region.permission = Permission::READ;
            }
        }
        emu.maps
            .map_image(base, size, &regions)
            .map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?;
        if !section.no_execute {
            image.apply_relocations(&raw, emu, base);
        }
        emu.section_view_dll.insert(base, dll.to_string());
        return Ok((base, size));
    };
    let image_size = emu
        .maps
        .pe_image_size(source)
        .ok_or(STATUS_INVALID_IMAGE_FORMAT)? as u64;
    let size = align_up(image_size, PAGE_SIZE)
        .filter(|&size| size <= emu.maps.max_alloc_size)
        .ok_or(STATUS_NO_MEMORY)?;
    let base = section_view_base(emu, size, requested_base)?;
    if source.checked_add(image_size).is_none() {
        return Err(STATUS_INVALID_IMAGE_FORMAT);
    }
    let name = format!("section_view_{base:x}");
    emu.maps
        .create_map(&name, base, size, Permission::READ_WRITE)
        .map_err(|_| STATUS_NO_MEMORY)?;
    // Copy mapped image bytes; gaps between image sections remain zero-filled.
    for offset in 0..image_size {
        let byte = emu.maps.read_byte(source + offset).unwrap_or(0);
        emu.maps.write_byte(base + offset, byte);
    }
    if section.no_execute
        && let Some(map) = emu.maps.get_map_by_name_mut(&name)
    {
        map.set_permission(Permission::READ);
    }
    emu.section_view_dll.insert(base, dll.to_string());
    Ok((base, size))
}

// The guest loader binds imports and publishes KnownDlls in its own PEB lists.
fn map_known_dll(emu: &mut Emu, dll: &str) -> Result<(u64, u64), u64> {
    let stem = dll
        .strip_suffix(".dll")
        .ok_or(STATUS_INVALID_IMAGE_FORMAT)?;
    if stem.is_empty() || stem.contains(['/', '\\', ':']) {
        return Err(STATUS_INVALID_IMAGE_FORMAT);
    }
    if let Some(header) = emu.maps.get_map_by_name(&format!("{stem}.pe")) {
        let image = emu
            .maps
            .allocation_at(header.get_base())
            .filter(|image| image.kind == MemoryKind::Image)
            .ok_or(STATUS_INVALID_IMAGE_FORMAT)?;
        return Ok((image.base, image.size));
    }
    let path = emu.cfg.get_maps_folder(dll);
    if !emu.cfg.arch.is_64bits() {
        return emu.map_dll_pe32(&path).map_err(|error| {
            log::trace!("NtMapViewOfSection: cannot map {dll}: {error}");
            STATUS_INVALID_IMAGE_FORMAT
        });
    }
    let mapped = emu.map_dll_pe64(&path).map_err(|error| {
        log::trace!("NtMapViewOfSection: cannot map {dll}: {error}");
        STATUS_INVALID_IMAGE_FORMAT
    })?;
    Ok((mapped.base, mapped.image.image_layout().mapped_size()))
}

pub fn nt_map_view_of_section(emu: &mut Emu, call: WindowsAbi) {
    let section_handle = api_try!(emu, call.arg(emu, 0));
    if !emu.section_handles.contains_key(&section_handle)
        && !emu.file_image_sections.contains_key(&section_handle)
    {
        NtApi::NtMapViewOfSection.invoke(emu, call);
        return;
    }
    let process_handle = api_try!(emu, call.arg(emu, 1));
    let base_addr_ptr = api_try!(emu, call.arg(emu, 2));
    let view_size_ptr = api_try!(emu, call.arg(emu, 6));
    let protect = api_try!(emu, call.arg_u32(emu, 9));

    if !memory_api::writable_pointer(emu, base_addr_ptr)
        || !memory_api::writable_pointer(emu, view_size_ptr)
    {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    }

    let Some(requested_base) = memory_api::read_pointer(emu, base_addr_ptr) else {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    };
    let Some(view_size) = memory_api::read_pointer(emu, view_size_ptr) else {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    };
    let Some(size) = align_up(view_size.max(PAGE_SIZE), PAGE_SIZE)
        .filter(|&size| size <= emu.maps.max_alloc_size)
    else {
        call.set_return(emu, STATUS_NO_MEMORY);
        return;
    };

    log_orange!(
        emu,
        "syscall 0x{:x}: NtMapViewOfSection sh=0x{:x} base_ptr=0x{:x} req_base=0x{:x} size=0x{:x} prot=0x{:x}",
        WIN64_NTMAPVIEWOFSECTION,
        section_handle,
        base_addr_ptr,
        requested_base,
        size,
        protect,
    );

    if let Err(status) = require_memory_access(emu, process_handle, PROCESS_VM_OPERATION) {
        call.set_return(emu, status);
        return;
    }

    let view = if let Some(dll) = emu.section_handles.get(&section_handle).cloned() {
        map_known_dll(emu, &dll)
    } else if let Some(section) = emu.file_image_sections.get(&section_handle).cloned() {
        map_file_section(emu, &section, requested_base)
    } else {
        Err(STATUS_INVALID_IMAGE_FORMAT)
    };
    match view {
        Ok((base, size)) => {
            memory_api::write_pointer(emu, base_addr_ptr, base);
            memory_api::write_pointer(emu, view_size_ptr, size);
            call.set_return(emu, STATUS_SUCCESS);
        }
        Err(status) => call.set_return(emu, status),
    }
}

pub fn nt_open_section(emu: &mut Emu, call: WindowsAbi) {
    let [handle_out, desired_access, obj_attr] = api_try!(emu, call.args(emu));
    let object_manager::NamedObject {
        root: root_dir,
        name: section_name,
        ..
    } = match object_manager::read_object(emu, obj_attr) {
        Ok(attributes) => attributes,
        Err(status) => return call.set_return(emu, status),
    };

    log_orange!(
        emu,
        "syscall 0x{:x}: NtOpenSection handle_out=0x{:x}, access=0x{:x}, obj_attr=0x{:x} name={:?}",
        WIN64_NTOPENSECTION,
        handle_out,
        desired_access,
        obj_attr,
        section_name,
    );

    if !memory_api::writable_pointer(emu, handle_out) {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    }

    if root_dir == 0 && alpc::session_object(emu, &section_name, "SharedSection") {
        if desired_access != SECTION_MAP_READ as u64 {
            return call.set_return(emu, STATUS_ACCESS_DENIED);
        }
        let name = section_name.to_ascii_lowercase();
        let section = if let Some(section) = emu.handle_management.named_section(&name) {
            section.clone()
        } else if let Some(map) = emu.maps.get_map_by_name("peb_ro_shared") {
            if emu.maps.budget.check_growth(map.size() as u64).is_err() {
                return call.set_return(emu, STATUS_NO_MEMORY);
            }
            let bytes = map.get_bytes().into_owned();
            let max_size = bytes.len() as u64;
            let Ok(storage) = emu.maps.create_shared_storage(bytes) else {
                return call.set_return(emu, STATUS_NO_MEMORY);
            };
            SectionHandle {
                name,
                max_size,
                protection: PAGE_READONLY,
                storage,
                access: Some(Permission::READ),
            }
        } else {
            return call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
        };
        let handle = emu.handle_management.insert_section_handle(section);
        memory_api::write_pointer(emu, handle_out, handle as u64);
        return call.set_return(emu, STATUS_SUCCESS);
    }

    // The loader can address KnownDll sections two ways:
    //   1. Absolute path:  ObjectName = `\KnownDlls\kernel32.dll`, RootDirectory = NULL.
    //   2. Relative open:  ObjectName = `kernel32.dll`, RootDirectory = handle from
    //      a previous `NtOpenDirectoryObject("\KnownDlls")`. ntdll's LdrpFindKnownDll
    //      uses this form, so we must resolve it too.
    let is_known_dll_dir = if root_dir == 0 {
        false
    } else {
        match object_manager::known_dll_directory(emu, root_dir) {
            Ok(_) => true,
            Err(status) => {
                call.set_return(emu, status);
                return;
            }
        }
    };
    let dll_name = if is_known_dll_dir {
        if !section_name.is_empty() {
            Some(section_name.to_lowercase())
        } else {
            None
        }
    } else {
        extract_known_dll_name(&section_name)
    };

    // KnownDlls open with an empty/invalid section name. These are produced
    // when ntdll's RtlAnsiStringToUnicodeString / ApiSet resolver fails to
    // populate a destination buffer (yields `[zeros..., '.', 'D', 'L', 'L']`)
    // — typically for `ext-ms-*` dependencies of kernelbase that real Windows
    // redirects via the API-set schema. Returning STATUS_OBJECT_NAME_NOT_FOUND
    // here causes ntdll to fall through to disk lookup, which also fails, and
    // terminate the process with STATUS_DLL_NOT_FOUND.
    //
    // The former kernelbase fallback is disabled: an unbounded fake fallback
    // causes ntdll to re-init phantom modules (TLS callbacks, DllMain) in a
    // tight loop and exhaust the stack.
    if is_known_dll_dir && dll_name.is_none() {
        call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
        return;
    }

    // For KnownDll opens, only grant a handle if we actually have the file.
    // Otherwise the subsequent NtMapViewOfSection produces an empty section
    // and ntdll's LdrLoadDll bails with STATUS_INVALID_IMAGE_FORMAT.
    // Returning OBJECT_NAME_NOT_FOUND here lets the loader fall through to
    // the disk-file path, which fails cleanly with STATUS_DLL_NOT_FOUND.
    if let Some(ref name) = dll_name {
        let path = emu.cfg.get_maps_folder(name);
        // KnownDlls contains filenames, not guest paths or host drive prefixes.
        if name.contains(['\\', '/', ':'])
            || matches!(name.as_str(), "." | "..")
            || !Path::new(&path).exists()
        {
            log::trace!(
                "NtOpenSection: KnownDll {} not in maps_folder → OBJECT_NAME_NOT_FOUND",
                name
            );
            call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
            return;
        }
    }

    let effective_dll = dll_name.or_else(|| {
        let lc = section_name.to_lowercase();
        if lc.ends_with(".dll") {
            let stem = lc.strip_suffix(".dll").unwrap_or(&lc);
            let pe_name = format!("{}.pe", stem);
            if emu.maps.get_map_by_name(&pe_name).is_some() {
                return Some(lc);
            }
        }
        None
    });

    let Some(dll_name) = effective_dll else {
        return call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
    };
    let handle = next_handle();
    memory_api::write_pointer(emu, handle_out, handle);
    emu.section_handles.insert(handle, dll_name);
    call.set_return(emu, STATUS_SUCCESS);
}

/// Extract the DLL filename from a KnownDlls section path, e.g.:
/// `\KnownDlls\kernel32.dll`  → `kernel32.dll`
/// `\KnownDlls32\kernel32.dll` → `kernel32.dll`
/// Returns `None` if the path is not a KnownDlls path.
fn extract_known_dll_name(path: &str) -> Option<String> {
    // Case-insensitive match for \KnownDlls\ prefix.
    let lower = path.to_lowercase();
    let prefix = if lower.starts_with("\\knowndlls32\\") {
        "\\knowndlls32\\"
    } else if lower.starts_with("\\knowndlls\\") {
        "\\knowndlls\\"
    } else {
        return None;
    };
    let rest = &path[prefix.len()..];
    if rest.is_empty() {
        return None;
    }
    Some(rest.to_lowercase())
}

pub(crate) fn file_attributes(emu: &Emu, address: u64) -> Result<(u64, String), u64> {
    let slot = memory_api::pointer_size(emu);
    let field = |offset| {
        address
            .checked_add(offset)
            .and_then(|field| memory_api::read_pointer(emu, field))
            .ok_or(STATUS_ACCESS_VIOLATION)
    };
    let root = field(slot)?;
    let descriptor = field(2 * slot)?;
    let name = if descriptor == 0 {
        String::new()
    } else {
        ntdll::read_unicode_string(emu, descriptor)?
    };
    Ok((root, name))
}

pub fn nt_create_section(emu: &mut Emu) {
    let call = WinSyscall;
    if !emu
        .file_handles
        .contains_key(&api_try!(emu, call.arg(emu, 6)))
    {
        NtApi::NtCreateSection.invoke(emu, call);
        return;
    }
    let [
        handle_out,
        desired_access,
        object_attributes,
        max_size,
        page_protection,
        alloc_attributes,
        file_handle,
    ] = api_try!(emu, call.args(emu));
    let attributes = alloc_attributes as u32;
    if !matches!(attributes, SEC_IMAGE | SEC_IMAGE_NO_EXECUTE)
        || object_attributes != 0
        || max_size != 0
    {
        return policy::unsupported_with_abi(emu, "ntdll", "NtCreateSection", emu.pc(), call);
    }
    let no_execute = attributes == SEC_IMAGE_NO_EXECUTE;
    if (no_execute && page_protection as u32 != PAGE_READONLY)
        || memory_api::permissions(page_protection as u32).is_none()
    {
        return call.set_return(emu, STATUS_INVALID_PAGE_PROTECTION);
    }

    log_orange!(
        emu,
        "syscall 0x{:x}: NtCreateSection handle_out=0x{:x}, access=0x{:x}, max_size=0x{:x}, prot=0x{:x}, alloc=0x{:x}, file=0x{:x}",
        WIN64_NTCREATESECTION,
        handle_out,
        desired_access,
        max_size,
        page_protection,
        alloc_attributes,
        file_handle,
    );

    if !emu.maps.validate_write_range(handle_out, 8) {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    let Some(dll_name) = emu.file_handles.get(&file_handle).cloned() else {
        return call.set_return(emu, STATUS_INVALID_HANDLE);
    };
    let handle = next_handle();
    emu.file_image_sections.insert(
        handle,
        FileImageSection {
            name: dll_name,
            no_execute,
        },
    );
    emu.maps.write_qword(handle_out, handle);
    call.set_return(emu, STATUS_SUCCESS);
}
