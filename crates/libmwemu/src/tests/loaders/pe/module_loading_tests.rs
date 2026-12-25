use std::collections::HashSet;
use std::fs;
use std::mem::offset_of;

use goblin::pe::PE;
use goblin::pe::data_directories::SIZEOF_DATA_DIRECTORY;
use goblin::pe::dll_characteristic::IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE;
use goblin::pe::header::{
    COFF_MACHINE_X86, COFF_MACHINE_X86_64, DOS_MAGIC, Header, PE_MAGIC, PE_POINTER_OFFSET,
    SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{
    SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64, SIZEOF_WINDOWS_FIELDS_32,
    SIZEOF_WINDOWS_FIELDS_64, StandardFields32,
};
use goblin::pe::section_table::IMAGE_SCN_MEM_WRITE;
use goblin::pe::section_table::SIZEOF_SECTION_TABLE;
use itertools::iproduct;
use rs_header::pe::IMAGE_FILE_MACHINE_ARM64;
use rs_header::pe::shared::{IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_DIRECTORY_ENTRY_TLS};
use tempfile::tempdir;

use crate::arch::OperatingSystem;
use crate::emu::Emu;
use crate::emu::loaders::pe_stub_exports::get_stub_exports;
use crate::emu_aarch64;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{
    ALLOCATION_GRANULARITY, Allocation, MemoryKind, PAGE_SIZE, PageState,
};
use crate::tests::helpers::{
    self, WINAPI_MODULE_BASE, call_winapi_export as call, prepare_winapi as prepare,
    roundtrip_snapshot,
};
use crate::winapi::catalog::{Kernel32, KernelBase};
use crate::winapi::common::file_names::read_path;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::policy::{ApiDisposition, ApiStopReason};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::MAX_PATH;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::*;
use crate::windows::peb::{peb32, peb64};
use crate::windows::structures::{self, Structure};
use crate::{ApiMode, emu32, emu64};

#[cfg(feature = "asset-tests")]
use std::path::Path;

const MAX_LDR_ENTRIES: usize = 4096;
const LDR64_LOAD_ORDER_LIST_OFFSET: u64 = 0x10;
const LDR64_MEMORY_ORDER_LINKS_OFFSET: u64 = 0x10;
const LDR32_MEMORY_ORDER_LINKS_OFFSET: u32 = 0x08;

const CORE_MODULES: [&str; 4] = ["loader.exe", "ntdll.dll", "kernel32.dll", "kernelbase.dll"];

fn assert_module_image(emu: &Emu, name: &str, base: u64) {
    assert!(base != 0, "{} must have a nonzero DllBase", name);
    assert_eq!(
        emu.maps.read_word(base),
        Some(u16::from_le_bytes(*b"MZ")),
        "{} DllBase 0x{:x} must point to an MZ image",
        name,
        base
    );

    let map_name = format!(
        "{}.pe",
        name.strip_suffix(".dll")
            .or_else(|| name.strip_suffix(".exe"))
            .unwrap_or(name)
    );
    let map = emu
        .maps
        .get_map_by_name(&map_name)
        .unwrap_or_else(|| panic!("{} must have map {}", name, map_name));
    assert_eq!(
        map.get_base(),
        base,
        "{} LDR DllBase must match {} base",
        name,
        map_name
    );
}

fn assert_x64_loader_order(emu: &Emu) {
    let peb_map = emu.maps.get_mem("peb");
    let peb_addr = peb_map.get_base();
    let ldr_map = emu.maps.get_mem("ldr");
    let ldr_addr = ldr_map.get_base();
    let peb = structures::Peb64::load(peb_addr, &emu.maps).unwrap();
    let ldr = structures::PebLdrData64::load(ldr_addr, &emu.maps).unwrap();

    assert_eq!(peb.ldr, ldr_addr, "PEB.Ldr must point to the LDR map");
    assert_ne!(ldr.initializated, 0, "PEB_LDR_DATA must be initialized");

    let sentinel = ldr_addr + LDR64_LOAD_ORDER_LIST_OFFSET;
    let mut current = ldr.in_load_order_module_list.flink;
    let mut visited = HashSet::new();
    let mut names = Vec::new();
    let mut bases = Vec::new();

    while current != sentinel {
        assert!(current != 0, "x64 LDR list reached a null entry");
        assert!(visited.insert(current), "x64 LDR list contains a cycle");
        assert!(
            visited.len() <= MAX_LDR_ENTRIES,
            "x64 LDR list exceeded the traversal guard"
        );

        let entry = structures::LdrDataTableEntry64::load(current, &emu.maps).unwrap();
        let name = emu.maps.read_wide_string(entry.base_dll_name.buffer);
        assert_eq!(
            entry.in_memory_order_links.flink,
            entry.in_load_order_links.flink + LDR64_MEMORY_ORDER_LINKS_OFFSET,
            "x64 {} memory-order Flink is inconsistent",
            name
        );
        assert_eq!(
            entry.in_memory_order_links.blink,
            entry.in_load_order_links.blink + LDR64_MEMORY_ORDER_LINKS_OFFSET,
            "x64 {} memory-order Blink is inconsistent",
            name
        );

        if names.len() < CORE_MODULES.len() {
            assert_eq!(
                name,
                CORE_MODULES[names.len()],
                "x64 LDR prefix so far: {:?}",
                names
            );
            assert_module_image(emu, &name, entry.dll_base);
        }
        bases.push(entry.dll_base);
        names.push(name);
        current = entry.in_load_order_links.flink;
    }

    assert!(
        names.len() >= CORE_MODULES.len(),
        "x64 LDR list has only {:?}; expected the core prefix {:?}",
        names,
        CORE_MODULES
    );
    assert_dll_init_order(emu, &bases[1..]);
}

fn assert_x86_loader_order(emu: &Emu) {
    let peb_map = emu.maps.get_mem("peb");
    let peb_addr = peb_map.get_base();
    let ldr_map = emu.maps.get_mem("ldr");
    let ldr_addr = ldr_map.get_base();
    let peb = structures::Peb::load(peb_addr, &emu.maps).unwrap();
    let ldr = structures::PebLdrData::load(ldr_addr, &emu.maps).unwrap();

    assert_eq!(
        peb.ldr as u64, ldr_addr,
        "PEB.Ldr must point to the LDR map"
    );
    assert_ne!(ldr.initializated, 0, "PEB_LDR_DATA must be initialized");

    let first = ldr.in_load_order_module_list.flink as u64;
    assert_ne!(first, 0, "x86 LDR list must have a first entry");
    let mut current = ldr.in_load_order_module_list.flink as u64;
    let mut visited = HashSet::new();
    let mut names = Vec::new();
    let mut bases = Vec::new();
    let mut last_entry = 0;

    loop {
        assert!(current != 0, "x86 LDR list reached a null entry");
        if current == first && !names.is_empty() {
            break;
        }
        assert!(
            visited.insert(current),
            "x86 LDR list contains an invalid cycle"
        );
        assert!(
            visited.len() <= MAX_LDR_ENTRIES,
            "x86 LDR list exceeded the traversal guard"
        );

        let entry = structures::LdrDataTableEntry::load(current, &emu.maps).unwrap();
        last_entry = current;
        let name = emu.maps.read_wide_string(entry.base_dll_name.buffer as u64);
        assert_eq!(
            entry.in_memory_order_links.flink,
            entry.in_load_order_links.flink + LDR32_MEMORY_ORDER_LINKS_OFFSET,
            "x86 {} memory-order Flink is inconsistent",
            name
        );
        assert_eq!(
            entry.in_memory_order_links.blink,
            entry.in_load_order_links.blink + LDR32_MEMORY_ORDER_LINKS_OFFSET,
            "x86 {} memory-order Blink is inconsistent",
            name
        );

        if names.len() < CORE_MODULES.len() {
            assert_eq!(
                name,
                CORE_MODULES[names.len()],
                "x86 LDR prefix so far: {:?}",
                names
            );
            assert_module_image(emu, &name, entry.dll_base as u64);
        }
        bases.push(u64::from(entry.dll_base));
        names.push(name);
        current = entry.in_load_order_links.flink as u64;
    }

    assert_eq!(
        ldr.in_load_order_module_list.blink as u64, last_entry,
        "x86 load-order list head Blink must point to the tail"
    );

    assert!(
        names.len() >= CORE_MODULES.len(),
        "x86 LDR list has only {:?}; expected the core prefix {:?}",
        names,
        CORE_MODULES
    );
    assert_dll_init_order(emu, &bases[1..]);
}

#[cfg(feature = "asset-tests")]
#[test]
fn loader_exe_peb_module_order_x86() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    let loader = Path::new(&emu.cfg.maps_folder).join("loader.exe");
    assert!(
        loader.is_file(),
        "missing support executable: {}",
        loader.display()
    );

    emu.load_code(loader.to_str().expect("loader path must be UTF-8"))
        .unwrap();
    assert_x86_loader_order(&emu);
}

#[cfg(feature = "asset-tests")]
#[test]
fn loader_exe_peb_module_order_x64() {
    helpers::setup();

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();
    let loader = Path::new(&emu.cfg.maps_folder).join("loader.exe");
    assert!(
        loader.is_file(),
        "missing support executable: {}",
        loader.display()
    );

    emu.load_code(loader.to_str().expect("loader path must be UTF-8"))
        .unwrap();
    assert_x64_loader_order(&emu);
}

const MARKER: u32 = 0xcccc_cccc;
const UNKNOWN_MODULE_FLAG: u64 = 1 << 3;

#[test]
fn module_handles_are_image_bases_and_extended_outputs_have_pointer_width() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let main = if is64 { 0x1_4000_0000 } else { 0x0040_0000 };
        emu.base = main;
        emu.regs_mut().rip = WINAPI_MODULE_BASE; // A call from a DLL still returns the main image.
        emu.maps
            .create_map("module.with.dots", main, 0x2000, Permission::READ_EXECUTE)
            .unwrap();
        emu.maps.register_allocation(Allocation::new(
            main,
            0x2000,
            PAGE_EXECUTE_READ,
            MemoryKind::Image,
            PageState::committed(PAGE_EXECUTE_READ, Permission::READ_EXECUTE),
        ));
        let (plain, extended) = if wide {
            ("GetModuleHandleW", "GetModuleHandleExW")
        } else {
            ("GetModuleHandleA", "GetModuleHandleExA")
        };
        let output = data + 0x200;
        let pointer_size = if is64 { 8 } else { 4 };
        assert_eq!(call(&mut emu, library, plain, &[0]), main);
        for (flags, name) in [
            (0, 0),
            (GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS as u64, main + 0x1234),
        ] {
            emu.maps.write_dword(output + pointer_size, MARKER);
            assert_eq!(call(&mut emu, library, extended, &[flags, name, output]), 1);
            let base = if is64 {
                emu.maps.read_qword(output).unwrap()
            } else {
                emu.maps.read_dword(output).unwrap() as u64
            };
            assert_eq!(base, main);
            assert_eq!(emu.maps.read_dword(output + pointer_size), Some(MARKER));
        }
        call(&mut emu, "kernel32.dll", plain, &[0]);
        for module in [
            "KERNEL32.DLL",
            "kernel32",
            "C:\\Windows\\System32\\KERNEL32.dll",
            "C:/Windows/System32/kernel32.dll",
        ] {
            if wide {
                emu.maps.write_wide_string(data, module);
            } else {
                emu.maps.write_string(data, module);
            }
            assert_eq!(call(&mut emu, library, plain, &[data]), WINAPI_MODULE_BASE);
        }
        if wide {
            emu.maps.write_wide_string(data, "missing.dll");
        } else {
            emu.maps.write_string(data, "missing.dll");
        }
        assert_eq!(call(&mut emu, library, plain, &[data]), 0);
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        for (flags, name, error) in [
            (0, data, ERROR_MOD_NOT_FOUND),
            (
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS as u64,
                data,
                ERROR_MOD_NOT_FOUND,
            ),
            (
                (GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT)
                    as u64,
                0,
                ERROR_INVALID_PARAMETER,
            ),
            (
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS as u64,
                0,
                ERROR_INVALID_PARAMETER,
            ),
            (UNKNOWN_MODULE_FLAG, 0, ERROR_INVALID_PARAMETER),
        ] {
            emu.maps.write_qword(output, u64::MAX);
            assert_eq!(call(&mut emu, library, extended, &[flags, name, output]), 0);
            assert_eq!(emu.maps.read_dword(output), Some(0));
            assert_eq!(emu.get_last_error(), error);
        }
        assert_eq!(call(&mut emu, library, extended, &[0, 0, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
    }
}

#[test]
fn module_file_names_honor_capacity_and_report_utf16_lengths() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        emu.base = 0x0040_0000;
        emu.cfg.exe_name = if wide { "test-🦀.exe" } else { "café.exe" }.into();
        let path = format!("C:\\{}", emu.cfg.exe_name);
        let name = if wide {
            "GetModuleFileNameW"
        } else {
            "GetModuleFileNameA"
        };
        let length = if wide {
            path.encode_utf16().count()
        } else {
            path.chars().count()
        };
        let width = if wide { 2 } else { 1 };
        for capacity in [0, 1, 4, length, length + 1, length + 8] {
            emu.maps.memset(data, 0xcc, 256);
            emu.set_last_error(0);
            let returned = call(&mut emu, library, name, &[0, data, capacity as u64]);
            assert_eq!(returned, length.min(capacity) as u64);
            assert_eq!(
                emu.maps.read_byte(data + (capacity * width) as u64),
                Some(0xcc)
            );
            if capacity != 0 {
                let end = data + (length.min(capacity - 1) * width) as u64;
                assert_eq!(emu.maps.read_byte(end), Some(0));
                if wide {
                    assert_eq!(emu.maps.read_byte(end + 1), Some(0));
                }
            }
            if capacity <= length {
                assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
            }
        }
        assert_eq!(
            call(&mut emu, library, name, &[0, data, (length + 1) as u64]),
            length as u64
        );
        let actual = if wide {
            emu.maps.read_wide_string(data)
        } else {
            assert_eq!(emu.maps.read_byte(data + 6), Some(0xe9));
            read_path(&emu, data, false).unwrap()
        };
        assert_eq!(actual, path);
        assert_eq!(call(&mut emu, library, name, &[0xdead, data, 256]), 0);
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
    }
}

#[test]
fn get_module_handle_64() {
    helpers::setup();
    let mut emu = emu64();

    // HMODULE GetModuleHandleA(
    //   LPCSTR lpModuleName
    // );

    // "kernel32.dll"
    let name_addr = 0x20000;
    emu.maps
        .create_map("data", name_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(name_addr, "kernel32.dll");

    // Create the expected module map "kernel32.pe"
    emu.maps
        .create_map(
            "kernel32.pe",
            0x7FF10000000,
            0x10000,
            Permission::READ_EXECUTE,
        )
        .unwrap();

    let h_mod =
        helpers::call_winapi_export(&mut emu, "kernelbase.dll", "GetModuleHandleA", &[name_addr]);
    assert_eq!(
        h_mod, 0x7FF10000000,
        "GetModuleHandleA('kernel32.dll') returned incorrect base"
    );
}

#[test]
fn get_module_handle_32() {
    helpers::setup();
    let mut emu = emu32();

    let name_addr = 0x20000u64;
    emu.maps
        .create_map("data", name_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(name_addr, "kernel32.dll");

    emu.maps
        .create_map(
            "kernel32.dll",
            0x70000000,
            0x10000,
            Permission::READ_EXECUTE,
        )
        .unwrap();

    let h_mod =
        helpers::call_winapi_export(&mut emu, "kernelbase.dll", "GetModuleHandleA", &[name_addr]);
    assert_eq!(
        h_mod, 0x70000000,
        "GetModuleHandleA('kernel32.dll') returned incorrect base"
    );
}

#[test]
fn free_library_rejects_unknown_modules_and_preserves_pinned_system_images() {
    for wide in [false, true] {
        let (mut emu, _) = prepare(wide);
        let lib = "kernel32.dll";
        assert_eq!(
            helpers::call_winapi_export(&mut emu, lib, "FreeLibrary", &[0x7ff00000]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        let base = emu.export_indexes.get_by_name(lib).unwrap().base;
        assert_eq!(
            helpers::call_winapi_export(&mut emu, lib, "FreeLibrary", &[base]),
            1
        );
        assert!(emu.export_indexes.get_by_base(base).is_some());
    }
}

#[test]
fn resource_updates_and_activation_contexts_use_policy() {
    let (mut emu, data) = prepare(true);
    let path = data + 128;
    emu.maps.write_wide_string(path, r"C:\guest-resource.dll");
    emu.maps.write_dword(data, 56);
    emu.maps.write_qword(data + 8, path);
    emu.set_api_mode(ApiMode::Strict);
    for (api, args) in [
        ("BeginUpdateResourceW", &[path, 0][..]),
        ("CreateActCtxW", &[data][..]),
    ] {
        helpers::with_winapi_args(
            &mut emu,
            |emu| helpers::invoke_winapi_export(emu, "kernel32.dll", api),
            args,
        );
        assert_eq!(
            emu.api_policy
                .last_outcome
                .as_ref()
                .map(|outcome| &outcome.disposition),
            Some(&ApiDisposition::Stopped(ApiStopReason::StrictPolicy))
        );
        emu.api_policy.clear_outcome();
    }
}

const GUEST_CALLER: u64 = 0x0040_0000;
const GUEST_DLL_MAIN: u32 = 0x1080;

fn guest_dll_image(is64: bool, preferred: u64, accept_attach: bool) -> Vec<u8> {
    let mut template = if is64 { emu64() } else { emu32() };
    let base = if is64 {
        template.create_stub_pe64("probe.dll", &["Answer"])
    } else {
        template.create_stub_pe32("probe.dll", &["Answer"]) as u64
    };
    let size = template.maps.allocation_at(base).unwrap().size as usize;
    // Stub images use RVAs as their file offsets, so the mapped bytes form a PE file.
    let mut raw = template
        .maps
        .try_read_bytes(base, size)
        .unwrap()
        .into_owned();
    let pointer = PE_POINTER_OFFSET as usize;
    let nt = u32::from_le_bytes(raw[pointer..pointer + 4].try_into().unwrap()) as usize;
    let opt = nt + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
    let entry = opt + offset_of!(StandardFields32, address_of_entry_point);
    raw[entry..entry + 4].copy_from_slice(&GUEST_DLL_MAIN.to_le_bytes());
    if is64 {
        let base = opt + SIZEOF_STANDARD_FIELDS_64;
        raw[base..base + 8].copy_from_slice(&preferred.to_le_bytes());
    } else {
        let base = opt + SIZEOF_STANDARD_FIELDS_32;
        raw[base..base + 4].copy_from_slice(&(preferred as u32).to_le_bytes());
    }

    let answer = (template.export_indexes.resolve_name_by_base(base, "Answer") - base) as usize;
    raw[answer..answer + 6].copy_from_slice(&[0xb8, 42, 0, 0, 0, 0xc3]); // mov eax,42; ret
    let entry = GUEST_DLL_MAIN as usize;
    raw[entry..entry + 5].copy_from_slice(&[0xb8, u8::from(accept_attach), 0, 0, 0]);
    let ret = if is64 {
        &[0xc3][..]
    } else {
        &[0xc2, 12, 0][..]
    };
    raw[entry + 5..entry + 5 + ret.len()].copy_from_slice(ret);
    raw
}

#[test]
fn synthetic_exports_keep_native_code_and_ordinals_in_name_order() {
    const ARM64_RET: u32 = 0xd65f_03c0;
    const X86_RET: u32 = 0xc3;
    for (mut emu, machine, ret) in [
        (emu32(), COFF_MACHINE_X86, X86_RET),
        (emu64(), COFF_MACHINE_X86_64, X86_RET),
        (emu_aarch64(), IMAGE_FILE_MACHINE_ARM64, ARM64_RET),
    ] {
        let exports = get_stub_exports("advapi32.dll", emu.cfg.arch).unwrap();
        let base = if machine == COFF_MACHINE_X86 {
            emu.create_stub_pe32("advapi32.dll", &exports) as u64
        } else {
            emu.create_stub_pe64("advapi32.dll", &exports)
        };
        let size = emu.maps.allocation_at(base).unwrap().size;
        let data = emu.maps.try_read_bytes(base, size as usize).unwrap();
        let pe = PE::parse(&data).unwrap();
        assert_eq!(pe.header.coff_header.machine, machine);
        let directory = pe.export_data.as_ref().unwrap();
        assert!(
            directory
                .export_name_pointer_table
                .iter()
                .map(|&rva| emu.maps.read_string(base + rva as u64))
                .is_sorted()
        );
        for (index, &name) in exports.iter().enumerate() {
            let address = emu.export_indexes.resolve_name_by_base(base, name);
            assert_eq!(emu.maps.read_dword(address), Some(ret), "{name}");
            let entry = pe.exports.iter().find(|e| e.name == Some(name)).unwrap();
            assert_eq!(address, base + entry.rva as u64, "{name}");
            assert_eq!(entry.rva, PAGE_SIZE as usize + 4 * index);
        }
        if machine == IMAGE_FILE_MACHINE_ARM64 {
            for name in [
                "RegOpenKeyExA",
                "RegOpenKeyExW",
                "RegQueryValueExA",
                "RegQueryValueExW",
                "RegGetValueA",
                "RegGetValueW",
            ] {
                assert!(exports.contains(&name), "{name}");
            }
        }
    }
}

#[test]
fn arm64_delay_load_can_resolve_ole_and_user_objects() {
    let mut emu = emu_aarch64();
    let sockets = get_stub_exports("ws2_32.dll", emu.cfg.arch).unwrap();
    assert!(sockets.contains(&"WSAEnumProtocolsW"));
    assert_eq!(
        sockets
            .iter()
            .filter(|name| **name == "WSAEnumProtocolsW")
            .count(),
        1
    );
    let exports = get_stub_exports("shell32.dll", emu.cfg.arch).unwrap();
    let shell = emu.create_stub_pe64("shell32.dll", &exports);
    assert!(
        emu.export_indexes
            .resolve_name_by_base(shell, "SHGetMalloc")
            > shell
    );
    peb64::init_peb(&mut emu).unwrap();
    let contract = "api-ms-win-core-winrt-l1-1-0.dll";
    let combase = emu.link_library(contract);
    assert_ne!(combase, 0);
    for name in ["RoInitialize", "RoUninitialize"] {
        assert!(emu.export_indexes.resolve_name_by_base(combase, name) > combase);
    }
    let exports = get_stub_exports("ole32.dll", emu.cfg.arch).unwrap();
    let ole = emu.create_stub_pe64("ole32.dll", &exports);
    for name in ["OleInitialize", "OleUninitialize"] {
        assert!(emu.export_indexes.resolve_name_by_base(ole, name) > ole);
    }
    let exports = get_stub_exports("user32.dll", emu.cfg.arch).unwrap();
    let base = emu.create_stub_pe64("user32.dll", &exports);
    for name in [
        "LoadIconW",
        "GetUserObjectInformationA",
        "GetUserObjectInformationW",
        "SetUserObjectInformationA",
        "SetUserObjectInformationW",
    ] {
        assert!(
            emu.export_indexes.resolve_name_by_base(base, name) > base,
            "{name}"
        );
    }
}

fn arm64_guest_dll_image(base: u64) -> Vec<u8> {
    const MOV_W0_TRUE: u32 = 0x5280_0020;
    const MOV_W0_42: u32 = 0x5280_0540;
    const RET: u32 = 0xd65f_03c0;

    let mut image = guest_dll_image(true, base, true);
    let pe = PE::parse(&image).unwrap();
    let answer = pe.exports[0].rva;
    let coff = pe.header.dos_header.pe_pointer as usize + SIZEOF_PE_MAGIC;
    image[coff..coff + size_of::<u16>()].copy_from_slice(&IMAGE_FILE_MACHINE_ARM64.to_le_bytes());
    for (offset, mov) in [(GUEST_DLL_MAIN as usize, MOV_W0_TRUE), (answer, MOV_W0_42)] {
        let (instructions, _) = image[offset..].as_chunks_mut::<{ size_of::<u32>() }>();
        for (slot, word) in instructions.iter_mut().zip([mov, RET]) {
            slot.copy_from_slice(&word.to_le_bytes());
        }
    }
    image
}

#[test]
fn arm64_dynamic_dll_calls_the_export_and_unloads_after_detach() {
    const BLR_X1: u32 = 0xd63f_0020;
    const NOP: u32 = 0xd503_201f;
    const LIBRARY: &str = r"C:\app\probe.dll";
    let mut emu = emu_aarch64();
    emu.set_os(OperatingSystem::Windows);
    emu.load_code_bytes(&[BLR_X1.to_le_bytes(), NOP.to_le_bytes()].concat())
        .unwrap();
    emu.init_stack_aarch64();
    let caller = emu.pc();
    let preferred = LIBS64_MIN + 0x0100_0000;
    assert!(
        emu.load_guest_dll(LIBRARY, guest_dll_image(true, preferred, true))
            .is_err()
    );
    let base = emu
        .load_guest_dll(LIBRARY, arm64_guest_dll_image(preferred))
        .unwrap();
    assert_eq!(emu.pc(), caller);
    let target = emu.export_indexes.resolve_name_by_base(base, "Answer");
    assert!(target >= LIBS64_MIN);
    emu.regs_aarch64_mut().x[1] = target;
    assert!(emu.step());
    assert_eq!(emu.pc(), target);
    emu.run(Some(caller + 4)).unwrap();
    assert_eq!(emu.regs_aarch64().x[0], 42);
    assert_eq!(emu.release_guest_dll(base), Some(true));
    assert!(emu.guest_dll_base(LIBRARY).is_none());
    assert!(emu.export_indexes.get_by_base(base).is_none());
}

#[cfg(feature = "asset-tests")]
#[test]
fn arm64_dll_attach_returns_to_the_image_base() {
    helpers::fixture_maps_arm64();
    let image = arm64_guest_dll_image(0x1_8000_0000);
    let dir = tempdir().unwrap();
    let path = dir.path().join("probe.dll");
    fs::write(&path, image).unwrap();
    let mut emu = emu_aarch64();
    emu.cfg.max_instructions = Some(8);
    emu.load_code(path.to_str().unwrap()).unwrap();
    let base = emu.base;
    assert_eq!(
        &emu.regs_aarch64().x[..3],
        &[base, DLL_PROCESS_ATTACH as u64, 0]
    );
    emu.run(Some(base)).unwrap();
    assert_eq!(emu.pc(), base);
    assert_eq!(emu.regs_aarch64().x[0], 1);
    assert!(!emu.process_terminated);
}

fn guest_dll_caller(is64: bool) -> (Emu, u64, u64) {
    let (mut emu, data) = prepare(is64);
    if is64 {
        peb64::init_peb(&mut emu).unwrap();
    } else {
        peb32::init_peb(&mut emu).unwrap();
    }
    emu.maps
        .create_map(
            "caller",
            GUEST_CALLER,
            PAGE_SIZE,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    assert!(emu.maps.write_bytes(GUEST_CALLER, &[0xff, 0xd0, 0x90])); // call eax/rax; nop
    emu.set_pc(GUEST_CALLER);
    let base = if is64 { LIBS64_MIN } else { LIBS32_MIN } + 0x0100_0000;
    (emu, data, base)
}

fn assert_ldr_bucket(emu: &Emu, bucket: u64, modules: &[u64]) {
    let width = pointer_size(emu);
    let links_offset = if emu.cfg.arch.is_64bits() {
        structures::LdrDataTableEntry64::HASH_LINKS_OFFSET
    } else {
        structures::LdrDataTableEntry::HASH_LINKS_OFFSET
    };
    let table = emu
        .maps
        .get_map_by_name("ldr_hash_table")
        .expect("WinAPI loader table");
    assert_ldr_list(
        emu,
        table.get_base() + bucket * 2 * width,
        links_offset,
        modules,
    );
}

fn assert_dll_init_order(emu: &Emu, modules: &[u64]) {
    let (head_offset, links_offset) = if emu.cfg.arch.is_64bits() {
        (
            structures::PebLdrData64::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET,
            structures::LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
        )
    } else {
        (
            structures::PebLdrData::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET,
            structures::LdrDataTableEntry::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
        )
    };
    assert_ldr_list(
        emu,
        emu.maps.get_mem("ldr").get_base() + head_offset,
        links_offset,
        modules,
    );
}

fn assert_ldr_list(emu: &Emu, head: u64, links_offset: u64, modules: &[u64]) {
    let width = pointer_size(emu);
    let base_offset = if emu.cfg.arch.is_64bits() {
        structures::LdrDataTableEntry64::DLL_BASE_OFFSET
    } else {
        structures::LdrDataTableEntry::DLL_BASE_OFFSET
    };
    let mut prev = head;
    for &base in modules {
        let node = read_pointer(emu, prev).unwrap();
        assert_ne!(node, head);
        assert_eq!(
            read_pointer(emu, node - links_offset + base_offset),
            Some(base)
        );
        assert_eq!(read_pointer(emu, node + width), Some(prev));
        prev = node;
    }
    assert_eq!(read_pointer(emu, prev), Some(head));
    assert_eq!(read_pointer(emu, head + width), Some(prev));
}

#[test]
fn load_library_finds_a_guest_file_without_nt_hooks() {
    for is64 in [false, true] {
        let (mut emu, name, base) = guest_dll_caller(is64);
        let root = tempdir().unwrap();
        let drive = root.path().join("c");
        fs::create_dir_all(&drive).unwrap();
        emu.init_file_system(Some(root.path())).unwrap();
        emu.cfg.exe_name = "host.exe".into();
        emu.cfg.cwd_path = r"C:\other".into();
        let library = "plugin.probe.dll";
        let path = drive.join(library);
        let image = guest_dll_image(is64, base, true);
        fs::write(&path, &image).unwrap();
        emu.maps.write_string(name, library);
        let load = |emu: &mut Emu| call(emu, "kernel32.dll", "LoadLibraryA", &[name]);
        assert_eq!(load(&mut emu), base);
        assert_eq!(emu.guest_dll_base(library), Some(base));
        let out = name + 512;
        let length = call(
            &mut emu,
            "kernel32.dll",
            "GetModuleFileNameW",
            &[base, out, MAX_PATH as u64],
        );
        let expected = format!(r"C:\{library}");
        assert_eq!(length, expected.len() as u64);
        assert_eq!(emu.maps.read_wide_string(out), expected);
        emu.maps.write_string(name, r"\\?\C:\PLUGIN.PROBE.DLL");
        assert_eq!(load(&mut emu), base);
        assert_eq!(call(&mut emu, "kernel32.dll", "FreeLibrary", &[base]), 1);
        assert_eq!(emu.guest_dll_base(library), Some(base));
        assert_eq!(call(&mut emu, "kernel32.dll", "FreeLibrary", &[base]), 1);
        emu.maps.write_string(name, library);
        assert!(emu.guest_dll_base(library).is_none());
        fs::write(&path, b"incomplete image").unwrap();
        assert_eq!(load(&mut emu), 0);
        assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
        assert!(emu.guest_dll_base(library).is_none());
    }
}

#[test]
fn pc_to_file_header_reports_only_image_allocations() {
    for is64 in [false, true] {
        let (mut emu, output, base) = guest_dll_caller(is64);
        emu.load_guest_dll(r"C:\runtime\plugin.dll", guest_dll_image(is64, base, true))
            .unwrap();
        let width = pointer_size(&emu);
        for library in ["kernel32.dll", "ntdll.dll"] {
            for (pc, expected) in [(base + GUEST_DLL_MAIN as u64, base), (output, 0), (0, 0)] {
                emu.maps.write_dword(output + width, MARKER);
                assert_eq!(
                    call(&mut emu, library, "RtlPcToFileHeader", &[pc, output]),
                    expected
                );
                assert_eq!(read_pointer(&emu, output), Some(expected));
                assert_eq!(emu.maps.read_dword(output + width), Some(MARKER));
            }
        }
        assert_eq!(emu.release_guest_dll(base), Some(true));
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "RtlPcToFileHeader",
                &[base, output]
            ),
            0
        );
    }
}

#[test]
fn guest_dll_static_tls_preserves_the_main_image_and_initializes_each_thread() {
    const DIRECTORY: usize = 0x2200;
    const INDEX: usize = 0x2240;
    const TEMPLATE: usize = 0x2250;
    const INITIAL: u32 = 0x1234;
    const ZERO_FILL: u32 = 4;
    for is64 in [false, true] {
        let (mut emu, data, base) = guest_dll_caller(is64);
        let width = pointer_size(&emu) as usize;
        let mut raw = guest_dll_image(is64, base, true);
        let hdr = Header::parse(&raw).unwrap();
        let opt = hdr.dos_header.pe_pointer as usize + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
        let (fields, tls_offset) = if is64 {
            (
                SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64,
                structures::TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
            )
        } else {
            (
                SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32,
                structures::TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
            )
        };
        let edata_end =
            opt + hdr.coff_header.size_of_optional_header as usize + 2 * SIZEOF_SECTION_TABLE;
        let entry = opt + fields + IMAGE_DIRECTORY_ENTRY_TLS * SIZEOF_DATA_DIRECTORY;
        let size = 4 * width + 2 * size_of::<u32>();
        raw[entry..entry + 4].copy_from_slice(&(DIRECTORY as u32).to_le_bytes());
        raw[entry + 4..entry + 8].copy_from_slice(&(size as u32).to_le_bytes());
        let flags = &mut raw[edata_end - 4..edata_end];
        let current = u32::from_le_bytes(flags[..].try_into().unwrap());
        flags.copy_from_slice(&(current | IMAGE_SCN_MEM_WRITE).to_le_bytes());
        for (i, offset) in [TEMPLATE, TEMPLATE + size_of::<u32>(), INDEX]
            .into_iter()
            .enumerate()
        {
            let at = DIRECTORY + i * width;
            raw[at..at + width].copy_from_slice(&(base + offset as u64).to_le_bytes()[..width]);
        }
        let fill = DIRECTORY + 4 * width;
        raw[fill..fill + 4].copy_from_slice(&ZERO_FILL.to_le_bytes());
        raw[TEMPLATE..TEMPLATE + 4].copy_from_slice(&INITIAL.to_le_bytes());
        let parent = emu.windows_teb().unwrap() + tls_offset;
        assert!(write_pointer(&mut emu, parent, data));
        assert!(write_pointer(&mut emu, data, GUEST_CALLER));
        let load = emu.load_guest_dll(r"C:\runtime\plugin.dll", raw).unwrap();
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::DisableThreadLibraryCalls, &[load]),
            0
        );
        let index = emu.maps.read_dword(load + INDEX as u64).unwrap();
        assert_ne!(index, 0);
        let slot = index as u64 * width as u64;
        let vector = read_pointer(&emu, parent).unwrap();
        assert_eq!(read_pointer(&emu, vector), Some(GUEST_CALLER));
        let block = read_pointer(&emu, vector + slot).unwrap();
        assert_eq!(emu.maps.read_qword(block), Some(INITIAL as u64));
        assert!(emu.maps.write_dword(block, 12));
        let handle = helpers::call_winapi(
            &mut emu,
            Kernel32::CreateThread,
            &[0, 0, GUEST_CALLER, 0, CREATE_SUSPENDED, 0],
        );
        assert_ne!(handle, 0);
        let child = emu.windows_thread_teb(1).unwrap() + tls_offset;
        let child_vector = read_pointer(&emu, child).unwrap();
        let other = read_pointer(&emu, child_vector + slot).unwrap();
        assert_ne!(other, block);
        assert_eq!(emu.maps.read_qword(other), Some(INITIAL as u64));
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(emu.release_guest_dll(load), Some(true));
        assert_eq!(read_pointer(&emu, vector + slot), Some(0));
        assert_eq!(read_pointer(&emu, vector), Some(GUEST_CALLER));
        assert!(!emu.maps.is_mapped(block));
        assert!(!emu.maps.is_mapped(other));
    }
}

fn plugin_importing_neighbor(is64: bool, base: u64) -> (Vec<u8>, u64) {
    const DESCRIPTORS: usize = 0x2300;
    const DESCRIPTOR_SIZE: usize = 5 * size_of::<u32>();
    const LIBRARY: usize = 0x2340;
    const SYMBOL: usize = 0x2360;
    const LOOKUP: usize = 0x2380;
    const IAT: usize = 0x23a0;
    let mut image = guest_dll_image(is64, base, true);
    let fields = if is64 {
        SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64
    } else {
        SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32
    };
    let pe = Header::parse(&image).unwrap().dos_header.pe_pointer as usize;
    let optional = pe + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
    let dir = optional + fields + IMAGE_DIRECTORY_ENTRY_IMPORT * SIZEOF_DATA_DIRECTORY;
    let mut put = |offset: usize, n: usize| {
        image[offset..offset + 4].copy_from_slice(&(n as u32).to_le_bytes());
    };
    put(dir, DESCRIPTORS);
    put(dir + 4, DESCRIPTOR_SIZE * 2);
    put(DESCRIPTORS, LOOKUP);
    put(DESCRIPTORS + 3 * size_of::<u32>(), LIBRARY);
    put(DESCRIPTORS + 4 * size_of::<u32>(), IAT);
    put(LOOKUP, SYMBOL);
    put(IAT, SYMBOL);
    for (offset, text) in [
        (LIBRARY, b"neighbor.dll\0".as_slice()),
        (SYMBOL + size_of::<u16>(), b"Answer\0".as_slice()),
    ] {
        image[offset..offset + text.len()].copy_from_slice(text);
    }
    (image, base + IAT as u64)
}

#[test]
fn pe32_imports_can_refer_to_the_library_being_bound() {
    let (mut emu, _, base) = guest_dll_caller(false);
    let dll = "neighbor.dll";
    let (image, iat) = plugin_importing_neighbor(false, base);
    let root = tempdir().unwrap();
    fs::write(root.path().join(dll), image).unwrap();
    emu.cfg.maps_folder = root.path().to_string_lossy().into_owned();
    emu.cfg.emulate_winapi = true;
    let iat_rva = iat - base;
    let base = emu.link_library(dll);
    assert_ne!(base, 0);
    let iat = base + iat_rva;
    let target = emu.export_indexes.resolve_name_by_base(base, "Answer");
    assert!(target > base);
    assert_eq!(read_pointer(&emu, iat), Some(target));
    assert_eq!(peb32::get_module_base(dll, &mut emu), Some(base));
    assert_eq!(emu.link_library(dll), base);
}

#[test]
fn dll_load_directory_requires_a_qualified_path_and_is_scoped_to_one_load() {
    let flags = (LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) as u64;
    for is64 in [false, true] {
        let (mut emu, name, base) = guest_dll_caller(is64);
        emu.set_api_mode(ApiMode::Strict);
        let root = tempdir().unwrap();
        let dir = root.path().join("C/runtime");
        fs::create_dir_all(&dir).unwrap();
        let (plugin, iat) = plugin_importing_neighbor(is64, base);
        let neighbor = base + ALLOCATION_GRANULARITY;
        fs::write(dir.join("plugin.dll"), plugin).unwrap();
        fs::write(
            dir.join("neighbor.dll"),
            guest_dll_image(is64, neighbor, true),
        )
        .unwrap();
        emu.init_file_system(Some(root.path())).unwrap();

        let load = |emu: &mut Emu, path: &str| {
            emu.maps.write_wide_string(name, path);
            helpers::call_winapi(emu, Kernel32::LoadLibraryExW, &[name, 0, flags])
        };
        assert_eq!(load(&mut emu, r"C:\runtime\plugin.dll"), base);
        assert_eq!(emu.guest_dll_base("neighbor.dll"), Some(neighbor));
        let target = emu.export_indexes.resolve_name_by_base(neighbor, "Answer");
        assert!(target > neighbor);
        assert_eq!(read_pointer(&emu, iat), Some(target));
        assert_ne!(
            helpers::call_winapi(&mut emu, Kernel32::FreeLibrary, &[base]),
            0
        );
        assert!(emu.guest_dll_base("neighbor.dll").is_none());

        // A failed attach must release the reference to the imported DLL.
        let (mut rejected, _) = plugin_importing_neighbor(is64, base);
        rejected[GUEST_DLL_MAIN as usize + 1] = 0;
        fs::write(dir.join("rejected.dll"), rejected).unwrap();
        assert_eq!(load(&mut emu, r"C:\runtime\rejected.dll"), 0);
        assert!(emu.guest_dll_base("neighbor.dll").is_none());
        for path in [
            "plugin.dll",
            r"C:runtime\plugin.dll",
            r"\runtime\plugin.dll",
        ] {
            assert_eq!(load(&mut emu, path), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        }
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::SetDefaultDllDirectories, &[flags]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        emu.maps.write_wide_string(name, "plugin.dll");
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::LoadLibraryW, &[name]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        assert!(!emu.api_stopped());
    }
}

#[test]
fn guest_dll_exports_execute_and_unload_at_the_last_reference() {
    // Both base names, PLUGIN.PROBE.DLL and SERVICE.DLL, hash to bucket 11.
    const SHARED_BUCKET: u64 = 11;
    for is64 in [false, true] {
        const DLL_CHARACTERISTICS_OFFSET: usize = 70;
        let (mut emu, data, preferred) = guest_dll_caller(is64);
        assert_dll_init_order(&emu, &[]);
        emu.set_seed(1);
        let mut plugin = guest_dll_image(is64, preferred, true);
        let header = Header::parse(&plugin).unwrap();
        let flags = header.dos_header.pe_pointer as usize
            + SIZEOF_PE_MAGIC
            + SIZEOF_COFF_HEADER
            + DLL_CHARACTERISTICS_OFFSET;
        plugin[flags..flags + 2]
            .copy_from_slice(&IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE.to_le_bytes());
        let path = r"C:\app\plugin.probe.dll";
        let base = emu.load_guest_dll(path, plugin).unwrap();
        assert_ne!(base, preferred);
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::DisableThreadLibraryCalls, &[base]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::DisableThreadLibraryCalls, &[base + 1]),
            0
        );
        assert_ldr_bucket(&emu, SHARED_BUCKET, &[base]);
        assert_dll_init_order(&emu, &[base]);
        assert_eq!(emu.retain_guest_dll("PLUGIN.PROBE.DLL"), Some(base));
        let sibling = preferred;
        assert_eq!(
            emu.load_guest_dll(r"C:\app\Service.dll", guest_dll_image(is64, sibling, true))
                .unwrap(),
            sibling
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_ldr_bucket(&emu, SHARED_BUCKET, &[base, sibling]);
        assert_dll_init_order(&emu, &[base, sibling]);
        emu.maps.write_string(data, "Answer");
        let address = call(&mut emu, "kernel32.dll", "GetProcAddress", &[base, data]);
        assert!(address > base);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetProcAddress", &[base, 1]),
            address
        );
        emu.regs_mut().rax = address;
        emu.set_pc(GUEST_CALLER);
        assert_eq!(emu.run(Some(GUEST_CALLER + 2)).unwrap(), GUEST_CALLER + 2);
        assert_eq!(emu.regs().rax, 42);
        assert_eq!(call(&mut emu, "kernel32.dll", "FreeLibrary", &[base]), 1);
        assert!(emu.maps.is_mapped(address));
        assert_ldr_bucket(&emu, SHARED_BUCKET, &[base, sibling]);
        assert_dll_init_order(&emu, &[base, sibling]);
        assert_eq!(call(&mut emu, "kernel32.dll", "FreeLibrary", &[base]), 1);
        assert!(!emu.maps.is_mapped(address));
        assert!(emu.export_indexes.get_by_base(base).is_none());
        assert!(emu.maps.allocation_at(base).is_none());
        let find = if is64 {
            peb64::get_module_base
        } else {
            peb32::get_module_base
        };
        assert_eq!(find("plugin.probe.dll", &mut emu), None);
        assert_eq!(find("service.dll", &mut emu), Some(sibling));
        assert_ldr_bucket(&emu, SHARED_BUCKET, &[sibling]);
        assert_dll_init_order(&emu, &[sibling]);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetProcAddress", &[base, data]),
            0
        );
        assert_eq!(call(&mut emu, "kernel32.dll", "FreeLibrary", &[sibling]), 1);
        assert_ldr_bucket(&emu, SHARED_BUCKET, &[]);
        assert_dll_init_order(&emu, &[]);
    }
}

#[test]
fn guest_dll_load_rolls_back_if_the_hash_table_is_read_only() {
    for is64 in [false, true] {
        let (mut emu, _, base) = guest_dll_caller(is64);
        emu.maps
            .get_map_by_name_mut("ldr_hash_table")
            .unwrap()
            .set_permission(Permission::READ);
        let err = emu
            .load_guest_dll("service.dll", guest_dll_image(is64, base, true))
            .unwrap_err();
        assert_eq!(err.win32_error(), ERROR_DLL_INIT_FAILED);
        assert!(emu.maps.allocation_at(base).is_none());
        assert!(emu.export_indexes.get_by_base(base).is_none());
        assert!(emu.guest_dll_base("service.dll").is_none());

        emu.maps
            .get_map_by_name_mut("ldr_hash_table")
            .unwrap()
            .set_permission(Permission::READ_WRITE);
        assert_eq!(
            emu.load_guest_dll("service.dll", guest_dll_image(is64, base, true))
                .unwrap(),
            base
        );
    }
}

#[test]
fn guest_dll_attach_failure_runs_detach_and_rolls_back_the_load() {
    const REJECTED_BUCKET: u64 = 20;
    for is64 in [false, true] {
        let (mut emu, output, base) = guest_dll_caller(is64);
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == base + GUEST_DLL_MAIN as u64 {
                let reason = if is64 {
                    emu.regs().rdx as u32
                } else {
                    emu.maps.read_dword(emu.sp() + 8).unwrap()
                };
                let count = emu.maps.read_dword(output).unwrap();
                emu.maps.write_dword(output, count + 1);
                emu.maps.write_dword(output + 4 + count as u64 * 4, reason);
            }
            true
        });
        let err = emu
            .load_guest_dll("rejected.dll", guest_dll_image(is64, base, false))
            .unwrap_err();
        assert_eq!(err.win32_error(), ERROR_DLL_INIT_FAILED);
        assert_eq!(emu.maps.read_dword(output), Some(2));
        assert_eq!(emu.maps.read_dword(output + 4), Some(DLL_PROCESS_ATTACH));
        assert_eq!(emu.maps.read_dword(output + 8), Some(DLL_PROCESS_DETACH));
        assert!(emu.maps.allocation_at(base).is_none());
        assert!(emu.export_indexes.get_by_base(base).is_none());
        assert!(emu.guest_dll_base("rejected.dll").is_none());
        assert_ldr_bucket(&emu, REJECTED_BUCKET, &[]);
        assert_eq!(emu.pc(), GUEST_CALLER);
    }
}

#[test]
fn malformed_guest_dll_does_not_publish_a_partial_image() {
    for is64 in [false, true] {
        let (mut emu, _, base) = guest_dll_caller(is64);
        let mut raw = guest_dll_image(is64, base, true);
        let header = Header::parse(&raw).unwrap();
        let coff = header.dos_header.pe_pointer as usize + SIZEOF_PE_MAGIC;
        let sections =
            coff + SIZEOF_COFF_HEADER + header.coff_header.size_of_optional_header as usize;
        // A third section aliases the export section without changing its file contents.
        let third = sections + 2 * SIZEOF_SECTION_TABLE;
        raw.copy_within(third - SIZEOF_SECTION_TABLE..third, third);
        raw[coff + 2..coff + 4].copy_from_slice(&3u16.to_le_bytes());
        let err = emu.load_guest_dll("broken.dll", raw).unwrap_err();
        assert_eq!(err.win32_error(), ERROR_BAD_EXE_FORMAT);
        assert!(err.to_string().contains("cannot map PE"), "{err}");
        assert!(emu.maps.is_range_free(base, PAGE_SIZE * 3));
        assert!(emu.guest_dll_base("broken.dll").is_none());
        assert!(emu.export_indexes.get_by_base(base).is_none());
        assert_eq!(emu.pc(), GUEST_CALLER);
    }
}

#[test]
fn dll_search_defaults_are_persistent_and_load_library_ex_can_override_them() {
    let user = LOAD_LIBRARY_SEARCH_USER_DIRS as u64;
    let system = LOAD_LIBRARY_SEARCH_SYSTEM32 as u64;
    for is64 in [false, true] {
        let (mut emu, data, _) = guest_dll_caller(is64);
        emu.set_api_mode(ApiMode::Strict);
        let set = |emu: &mut Emu, flags| {
            helpers::call_winapi_import(emu, "kernelbase.dll", "SetDefaultDllDirectories", &[flags])
        };
        assert_eq!(set(&mut emu, user | system), 1);
        assert_eq!(set(&mut emu, user), 1);
        for invalid in [0, u32::MAX as u64] {
            assert_eq!(set(&mut emu, invalid), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        }
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(emu.dll_search_flags, LOAD_LIBRARY_SEARCH_USER_DIRS);
        emu.maps.write_wide_string(data, "ws2_32.dll");
        assert_eq!(call(&mut emu, "kernel32.dll", "LoadLibraryW", &[data]), 0);
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        let base = call(
            &mut emu,
            "kernel32.dll",
            "LoadLibraryExW",
            &[data, 0, system],
        );
        assert_ne!(base, 0);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "LoadLibraryW", &[data]),
            base
        );
        emu.maps.write_string(data, "winhttp.dll");
        assert_eq!(
            call(&mut emu, "kernel32.dll", "LoadLibraryExA", &[data, 0, 0]),
            0
        );
        assert_eq!(set(&mut emu, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS as u64), 1);
        assert_ne!(
            call(&mut emu, "kernelbase.dll", "LoadLibraryExA", &[data, 0, 0]),
            0
        );
    }
}

#[test]
fn image_nt_header_follows_the_dos_pointer_on_both_abis() {
    const NT_OFFSET: u32 = 0x80;
    for is64 in [false, true] {
        let (mut emu, data, _) = guest_dll_caller(is64);
        let header = data + NT_OFFSET as u64;
        let lookup = |emu: &mut Emu, library| {
            helpers::call_winapi_import(emu, library, "ImageNtHeader", &[data])
        };
        emu.maps.write_word(data, DOS_MAGIC);
        emu.maps
            .write_dword(data + PE_POINTER_OFFSET as u64, NT_OFFSET);
        assert_eq!(lookup(&mut emu, "dbghelp.dll"), 0);
        emu.maps.write_dword(header, PE_MAGIC);
        assert_eq!(lookup(&mut emu, "dbghelp.dll"), header);
        assert_eq!(lookup(&mut emu, "imagehlp.dll"), header);
        emu.maps
            .write_dword(data + PE_POINTER_OFFSET as u64, u32::MAX);
        assert_eq!(lookup(&mut emu, "dbghelp.dll"), 0);
    }
}

#[test]
fn altered_search_path_respects_explicit_guest_paths_and_rejects_mixed_flags() {
    let altered = LOAD_WITH_ALTERED_SEARCH_PATH as u64;
    let mixed = altered | LOAD_LIBRARY_SEARCH_SYSTEM32 as u64;
    for is64 in [false, true] {
        let (mut emu, data, _) = guest_dll_caller(is64);
        emu.set_api_mode(ApiMode::Strict);
        let load =
            |emu: &mut Emu, flags| call(emu, "kernel32.dll", "LoadLibraryExW", &[data, 0, flags]);
        emu.maps.write_wide_string(data, r"C:\missing\ws2_32.dll");
        assert_eq!(load(&mut emu, altered), 0);
        assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        emu.maps
            .write_wide_string(data, r"C:\Windows\System32\ws2_32.dll");
        assert_eq!(load(&mut emu, mixed), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        let base = load(&mut emu, altered);
        assert_ne!(base, 0);
        emu.maps
            .write_string(data, r"C:\Windows\System32\ws2_32.dll");
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "LoadLibraryExA",
                &[data, 0, altered]
            ),
            base
        );
    }
}

#[test]
fn qualified_system_dll_paths_respect_the_guest_directories_and_architecture() {
    for (is64, custom) in iproduct!([false, true], [false, true]) {
        let (mut emu, data, _) = guest_dll_caller(is64);
        emu.set_api_mode(ApiMode::Strict);
        let (windows, system) = if custom {
            emu.cfg.set_windows_directory(r"D:\GuestOS\");
            emu.cfg.set_system_directory(r"D:\GuestOS\Bin\");
            (r"D:\GuestOS", r"D:\GuestOS\Bin")
        } else {
            (r"C:\Windows", r"C:\Windows\System32")
        };
        let load = |emu: &mut Emu, path: &str| {
            emu.maps.write_wide_string(data, path);
            helpers::call_winapi(emu, Kernel32::LoadLibraryW, &[data])
        };
        let expected = format!(r"{system}\ws2_32.dll");
        let base = load(&mut emu, &expected);
        assert_ne!(base, 0);
        assert_eq!(load(&mut emu, r"C:\Windows\System32\ws2_32.dll"), base);
        assert_eq!(load(&mut emu, &format!(r"\\?\{system}\WS2_32.DLL")), base);
        emu.maps.write_string(data, &expected.replace('\\', "/"));
        assert_eq!(
            helpers::call_winapi(&mut emu, KernelBase::LoadLibraryA, &[data]),
            base
        );
        for path in [
            format!(r"{windows}\SysWOW64\ws2_32.dll"),
            format!(r"\\?\{windows}\syswow64\WS2_32.DLL"),
        ] {
            let wow = load(&mut emu, &path);
            if is64 {
                assert_eq!(wow, 0, "{path}");
                assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
            } else {
                assert_eq!(wow, base, "{path}");
            }
        }
        for other in [
            format!(r"\\?\{windows}\Temp\ws2_32.dll"),
            format!(r"{system}.old\ws2_32.dll"),
            format!(r"{windows}\SysWOW64\missing.dll"),
        ] {
            assert_eq!(load(&mut emu, &other), 0, "{other}");
            assert_eq!(emu.get_last_error(), ERROR_MOD_NOT_FOUND);
        }
        let length = helpers::call_winapi(
            &mut emu,
            Kernel32::GetModuleFileNameW,
            &[base, data, MAX_PATH as u64],
        );
        assert_eq!(emu.maps.read_wide_string(data), expected);
        assert_eq!(length, expected.len() as u64);
    }
}

#[test]
fn dll_directory_tracks_empty_reset_and_capacity_across_snapshots() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let path = r"C:\plugins";
        let length = path.len() as u64;
        emu.maps.write_wide_string(data, path);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "SetDllDirectoryW", &[data]),
            1
        );
        let mut emu = roundtrip_snapshot(&emu);
        let output = data + 256;
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "GetDllDirectoryA", &[0, 0]),
            length + 1
        );
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "GetDllDirectoryA",
                &[length + 1, output]
            ),
            length
        );
        assert_eq!(emu.maps.read_string(output), path);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "SetDllDirectoryA", &[output]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "GetDllDirectoryW",
                &[length + 1, output]
            ),
            length
        );
        assert_eq!(emu.maps.read_wide_string(output), path);
        emu.maps.write_word(data, 0);
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "SetDllDirectoryW", &[data]),
            1
        );
        assert_eq!(emu.dll_directory.as_deref(), Some(""));
        assert_eq!(call(&mut emu, "kernel32.dll", "SetDllDirectoryA", &[0]), 1);
        assert_eq!(emu.dll_directory, None);
    }
}
