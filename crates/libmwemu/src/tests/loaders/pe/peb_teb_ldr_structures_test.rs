use std::mem::offset_of;

use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::tests::helpers;
use crate::winapi::common::memory::read_pointer;
use crate::windows::constants::errors::STATUS_DLL_INIT_FAILED;
use crate::windows::peb::{peb32, peb64};
use crate::windows::structures::{self, ImageExportDirectory, Structure};
use crate::{emu32, emu64};

#[test]
fn export_lookup_does_not_substitute_ordinal_zero_for_a_missing_slot() {
    const IMAGE: u64 = 0x1000_0000;
    const DIRECTORY: u64 = IMAGE + 0x100;
    const NAMES: u64 = IMAGE + 0x200;
    const ORDINALS: u64 = IMAGE + 0x1000;
    const FUNCTIONS: u64 = IMAGE + 0x300;
    const NAME: u64 = IMAGE + 0x400;
    const ENTRY: u64 = IMAGE + 0x500;
    for is_64 in [false, true] {
        let mut emu = if is_64 { emu64() } else { emu32() };
        emu.maps
            .create_map("peb", 0x2000_0000, 0x1000, Permission::READ_WRITE)
            .unwrap();
        emu.maps
            .create_map("exports", IMAGE, ORDINALS - IMAGE, Permission::READ_WRITE)
            .unwrap();
        let rva = |va: u64| (va - IMAGE) as u32;
        // IMAGE_EXPORT_DIRECTORY with one name, one function and a missing ordinal.
        for (address, value) in [
            (
                DIRECTORY + ImageExportDirectory::NUMBER_OF_FUNCTIONS_OFFSET,
                1,
            ),
            (DIRECTORY + ImageExportDirectory::NUMBER_OF_NAMES_OFFSET, 1),
            (
                DIRECTORY + ImageExportDirectory::ADDRESS_OF_FUNCTIONS_OFFSET,
                rva(FUNCTIONS),
            ),
            (
                DIRECTORY + ImageExportDirectory::ADDRESS_OF_NAMES_OFFSET,
                rva(NAMES),
            ),
            (
                DIRECTORY + ImageExportDirectory::ADDRESS_OF_ORDINALS_OFFSET,
                rva(ORDINALS),
            ),
            (NAMES, rva(NAME)),
            (FUNCTIONS, rva(ENTRY)),
        ] {
            assert!(emu.maps.write_dword(address, value));
        }
        emu.maps.write_string(NAME, "Export");
        let lookup = |emu: &mut Emu| {
            if is_64 {
                let mut module = peb64::Flink::new(emu);
                module.mod_base = IMAGE;
                module.export_table = DIRECTORY;
                module.func_name_tbl = NAMES;
                module.num_of_funcs = 1;
                module.get_function_ordinal(emu, 0)
            } else {
                let mut module = peb32::Flink::new(emu);
                module.mod_base = IMAGE;
                module.export_table = DIRECTORY;
                module.func_name_tbl = NAMES;
                module.num_of_funcs = 1;
                module.get_function_ordinal(emu, 0)
            }
        };
        assert_eq!(lookup(&mut emu).func_va, 0, "is_64={is_64}");
        emu.maps
            .create_map("ordinal", ORDINALS, 2, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(lookup(&mut emu).func_va, ENTRY);
        assert!(emu.maps.write_dword(FUNCTIONS, 0));
        assert_eq!(lookup(&mut emu).func_va, 0);
    }
}

#[test]
fn process_parameters_reject_strings_that_cannot_fit_a_unicode_descriptor() {
    for mut emu in [emu32(), emu64()] {
        emu.cfg.arguments = "x".repeat(u16::MAX as usize / size_of::<u16>());
        let result = if emu.cfg.arch.is_64bits() {
            peb64::init_arguments(&mut emu)
        } else {
            peb32::init_arguments(&mut emu)
        };
        assert!(result.is_err(), "{:?}", emu.cfg.arch);
    }
}

#[test]
fn loader_walk_discards_the_last_module_when_the_next_record_is_incomplete() {
    let mut emu = emu32();
    let base = 0x10000;
    let size = structures::LdrDataTableEntry::size() as u64;
    let next = base + size;
    emu.maps
        .create_map("ldr", base, size + 1, Permission::READ_WRITE)
        .unwrap();
    let mut entry = structures::LdrDataTableEntry::new();
    entry.in_load_order_links.flink = next as u32;
    entry.dll_base = 0x400000;
    entry.save(base, &mut emu.maps).unwrap();
    let mut cursor = peb32::Flink::new(&mut emu);
    cursor.set_ptr(base);
    cursor.load(&mut emu);
    assert_eq!(cursor.mod_base, entry.dll_base as u64);
    cursor.next(&mut emu);
    assert_eq!(cursor.get_ptr(), 0);
    assert_eq!(cursor.mod_base, 0);
    assert!(cursor.mod_name.is_empty());
}

#[test]
fn ssdt_loaders_publish_the_api_set_namespace_and_activation_stack() {
    const API_SET_MAP32: u64 = 0x38;
    const API_SET_MAP64: u64 = 0x68;
    const SCHEMA_VERSION: u32 = 6;
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.cfg.emulate_winapi = true;
        if is64 {
            peb64::init_peb_teb_empty(&mut emu).unwrap();
        } else {
            peb32::init_peb(&mut emu).unwrap();
        }
        let peb = emu.maps.get_map_by_name("peb").unwrap().get_base();
        let pointer = if is64 {
            emu.maps.read_qword(peb + API_SET_MAP64).unwrap()
        } else {
            emu.maps.read_dword(peb + API_SET_MAP32).unwrap() as u64
        };
        assert_ne!(pointer, 0);
        assert_eq!(emu.maps.read_dword(pointer), Some(SCHEMA_VERSION));
        let size = emu.maps.read_dword(pointer + 4).unwrap() as usize;
        assert!(size > 0 && emu.maps.can_access_range(pointer, size, Permission::READ));
        assert!(!emu.maps.can_access_range(pointer, 1, Permission::WRITE));
        let teb = emu.maps.get_mem("teb").get_base();
        let (stack, slot, width) = if is64 {
            (teb + 0x290, teb + 0x2c8, 8)
        } else {
            (teb + 0x184, teb + 0x1a8, 4)
        };
        assert_eq!(read_pointer(&emu, slot), Some(stack));
        let head = stack + width;
        assert_eq!(read_pointer(&emu, stack), Some(0));
        assert_eq!(read_pointer(&emu, head), Some(head));
        assert_eq!(read_pointer(&emu, head + width), Some(head));
        assert_eq!(emu.maps.read_dword(stack + 3 * width + 4), Some(1));
    }
}

#[test]
fn fresh_teb_has_no_tls_values_or_active_heap_walk() {
    // Independent offsets for the Windows 11 x64 TEB.
    const FIRST_TLS_SLOT: u64 = 0x1480;
    const HEAP_WALK_CONTEXT: u64 = 0x1858;

    for init in [peb64::init_peb, peb64::init_peb_teb_empty] {
        let mut emu = emu64();
        init(&mut emu).unwrap();
        let teb = emu.maps.get_mem("teb").get_base();
        assert_eq!(emu.maps.read_qword(teb + FIRST_TLS_SLOT), Some(0));
        assert_eq!(emu.maps.read_qword(teb + HEAP_WALK_CONTEXT), Some(0));
    }
}

#[test]
fn peb_round_trip_preserves_guest_layout_on_both_architectures() {
    const INPUT: u64 = 0x10000;
    const OUTPUT: u64 = 0x20000;
    const API_SET_MAP32: u64 = 0x38;
    const POST_INIT32: u64 = 0x14c;
    const SESSION32: u64 = 0x1d4;
    const POST_INIT64: u64 = 0x230;
    const TLS_BITMAP64: u64 = 0x238;
    const TLS_BITS64: u64 = 0x240;
    const SESSION64: u64 = 0x2c0;
    const DECOMMIT_TOTAL64: u64 = 0xd8;
    const DECOMMIT_BLOCK64: u64 = 0xe0;

    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        let size = if is64 {
            structures::Peb64::size()
        } else {
            structures::Peb::size()
        };
        for (name, address) in [("peb_input", INPUT), ("peb_output", OUTPUT)] {
            emu.maps
                .create_map(name, address, size as u64, Permission::READ_WRITE)
                .unwrap();
        }
        emu.maps.memset(OUTPUT, 0xcc, size);
        if is64 {
            let fields = [
                (DECOMMIT_TOTAL64, 0x1000),
                (DECOMMIT_BLOCK64, 0x2000),
                (POST_INIT64, 0x1234_5000),
                (TLS_BITMAP64, 0x7777_8000),
            ];
            for (offset, value) in fields {
                emu.maps.write_qword(INPUT + offset, value);
            }
            emu.maps.write_dword(INPUT + TLS_BITS64, 1);
            emu.maps.write_dword(INPUT + SESSION64 - 4, 0x8000_0000);
            emu.maps.write_dword(INPUT + SESSION64, 7);
            let peb = structures::Peb64::load(INPUT, &emu.maps).unwrap();
            peb.save(OUTPUT, emu.maps.get_mem_mut("peb_output"))
                .unwrap();
            for (offset, value) in fields {
                assert_eq!(emu.maps.read_qword(OUTPUT + offset), Some(value));
            }
            for (offset, value) in [
                (TLS_BITS64, 1),
                (SESSION64 - 4, 0x8000_0000),
                (SESSION64, 7),
                (SESSION64 + 4, 0xcccc_cccc),
            ] {
                assert_eq!(emu.maps.read_dword(OUTPUT + offset), Some(value));
            }
        } else {
            emu.maps.write_dword(INPUT + API_SET_MAP32, 0x1234_0000);
            emu.maps.write_dword(INPUT + POST_INIT32, 0x1234_5000);
            emu.maps.write_dword(INPUT + SESSION32, 7);
            let peb = structures::Peb::load(INPUT, &emu.maps).unwrap();
            peb.save(OUTPUT, emu.maps.get_mem_mut("peb_output"))
                .unwrap();
            assert_eq!(emu.maps.read_dword(OUTPUT + POST_INIT32), Some(0x1234_5000));
            assert_eq!(emu.maps.read_dword(OUTPUT + SESSION32), Some(7));
            assert_eq!(
                emu.maps.read_dword(OUTPUT + API_SET_MAP32),
                Some(0x1234_0000)
            );
            assert_eq!(
                emu.maps.read_dword(OUTPUT + API_SET_MAP32 + 4),
                Some(0xcccc_cccc)
            );
        }
    }
}

const NTDLL_IMAGE_BASE: u64 = 0x1_8000_0000;
const NTDLL_IMAGE_SIZE: usize = 2 * 1024 * 1024;

fn loader_with_returning_thunk(guest_loader: bool) -> (Emu, u64, u64) {
    const RET: u8 = 0xc3;
    let (mut emu, entry_point) = helpers::prepare_winapi(true);
    emu.cfg.emulate_winapi = guest_loader;
    peb64::init_peb(&mut emu).unwrap();
    emu.maps
        .create_map(
            "ntdll.pe",
            NTDLL_IMAGE_BASE,
            NTDLL_IMAGE_SIZE as u64,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    let thunk = helpers::register_single_export(
        &mut emu,
        "ntdll.dll",
        NTDLL_IMAGE_BASE,
        "LdrInitializeThunk",
    );
    assert!(emu.maps.write_byte(thunk, RET));
    (emu, entry_point, thunk)
}

#[test]
fn x64_loader_does_not_enter_the_exe_after_a_bootstrap_stop() {
    for exit_code in [None, Some(STATUS_DLL_INIT_FAILED)] {
        let (mut emu, entry, thunk) = loader_with_returning_thunk(true);
        peb64::dynamic_link_module(NTDLL_IMAGE_BASE, 0, "ntdll.dll", &mut emu);
        emu.hooks.on_pre_instruction(move |emu, pc, _, _| {
            assert_eq!(pc, thunk);
            emu.current_thread_mut().exit_value = exit_code;
            emu.stop();
            false
        });
        assert!(emu.bootstrap_loader_init(entry).is_err());
        assert!(!emu.ldr_init_done);
        assert!(emu.process_terminated);
        assert_eq!(emu.current_thread().exit_value, exit_code);
        assert_ne!(emu.regs().rip, entry);
    }
}

#[test]
fn x64_loader_leaves_private_ntdll_state_to_the_guest() {
    for guest_loader in [false, true] {
        let (mut emu, entry_point, _) = loader_with_returning_thunk(guest_loader);
        let before = emu
            .maps
            .read_bytes(NTDLL_IMAGE_BASE, NTDLL_IMAGE_SIZE)
            .into_owned();

        peb64::dynamic_link_module(NTDLL_IMAGE_BASE, 0, "ntdll.dll", &mut emu);
        assert_eq!(
            peb64::get_module_base("ntdll.dll", &mut emu),
            Some(NTDLL_IMAGE_BASE)
        );
        assert_eq!(emu.maps.exists_mapname("ldr_hash_table"), !guest_loader);
        if guest_loader {
            emu.bootstrap_loader_init(entry_point).unwrap();
            assert!(emu.ldr_init_done && emu.pos > 0);
            assert_eq!(emu.regs().rip, entry_point);
        }
        peb64::dynamic_unlink_module("ntdll.dll", &mut emu);
        assert_eq!(peb64::get_module_base("ntdll.dll", &mut emu), None);

        // The guest thunk only returns. Any change to its image came from the host loader.
        let after = emu.maps.read_bytes(NTDLL_IMAGE_BASE, NTDLL_IMAGE_SIZE);
        assert_eq!(after.len(), NTDLL_IMAGE_SIZE);
        if let Some(rva) = before.iter().zip(after.iter()).position(|(a, b)| a != b) {
            panic!("host loader wrote to ntdll+{rva:#x}");
        }
    }
}

#[test]
fn repaired_exe_name_has_a_readable_final_vector_without_extending_the_string() {
    const NAME: &str = "sample.exe";
    const PATH: &str = r"C:\sample.exe";
    const CHUNK: u64 = size_of::<u128>() as u64;
    let mut emu = emu64();
    emu.cfg.exe_name = NAME.into();
    peb64::init_peb(&mut emu).unwrap();
    let ldr = emu.maps.get_map_by_name("ldr").unwrap().get_base();
    let entry = structures::PebLdrData64::load(ldr, &emu.maps)
        .unwrap()
        .in_load_order_module_list
        .flink;
    emu.base = structures::LdrDataTableEntry64::load(entry, &emu.maps)
        .unwrap()
        .dll_base;
    peb64::fix_exe_module_name(&mut emu);
    let dll = structures::LdrDataTableEntry64::load(entry, &emu.maps).unwrap();
    let path = dll.full_dll_name;
    assert_eq!(emu.maps.read_wide_string(path.buffer), PATH);
    assert_eq!(path.length as usize, PATH.encode_utf16().count() * 2);
    assert_eq!(path.maximum_length, path.length + 2);
    let end = path.buffer + path.length as u64;
    assert_eq!(
        dll.base_dll_name.buffer + dll.base_dll_name.length as u64,
        end
    );
    assert!(
        emu.maps
            .try_read_bytes(end / CHUNK * CHUNK, CHUNK as usize)
            .is_some()
    );
}

#[test]
fn loader_reuses_the_mapped_ntdll_name_without_writing_to_the_image() {
    const IMAGE: u64 = 0x1000_0000;
    const LITERAL: u64 = IMAGE + PAGE_SIZE + 0x112;
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.maps
            .create_map("ntdll.pe", IMAGE, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let data = emu
            .maps
            .create_map(
                if is64 { "ntdll.rdata" } else { "ntdll.text" },
                IMAGE + PAGE_SIZE,
                PAGE_SIZE,
                Permission::READ_WRITE,
            )
            .unwrap();
        data.write_wide_string(LITERAL, "ntdll.dll");
        data.set_permission(Permission::READ);
        let buffer = if is64 {
            let at = peb64::create_ldr_entry(&mut emu, IMAGE, 0, "ntdll.dll", 0, 0).unwrap();
            structures::LdrDataTableEntry64::load(at, &emu.maps)
                .unwrap()
                .base_dll_name
                .buffer
        } else {
            let at = peb32::create_ldr_entry(&mut emu, IMAGE as u32, 0, "ntdll.dll", 0, 0).unwrap();
            structures::LdrDataTableEntry::load(at, &emu.maps)
                .unwrap()
                .base_dll_name
                .buffer as u64
        };
        assert_eq!(buffer, LITERAL);
        assert_eq!(emu.maps.read_wide_string(buffer), "ntdll.dll");
    }
}

#[test]
fn loader_entries_preserve_guest_image_and_dll_paths() {
    let executable = "tést.exe";
    let process_path = r"C:\tést.exe";
    let dll_path = r"C:\Windows\System32\ntdll.dll";
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.cfg.exe_name = executable.into();
        let (process, dll) = if is64 {
            let ldr = peb64::init_ldr(&mut emu).unwrap();
            let entry = structures::PebLdrData64::load(ldr, &emu.maps)
                .unwrap()
                .in_load_order_module_list
                .flink;
            (
                entry,
                peb64::create_ldr_entry(&mut emu, 0, 0, "ntdll.dll", 0, 0).unwrap(),
            )
        } else {
            let ldr = peb32::init_ldr(&mut emu).unwrap();
            let entry = structures::PebLdrData::load(ldr, &emu.maps)
                .unwrap()
                .in_load_order_module_list
                .flink;
            (
                u64::from(entry),
                peb32::create_ldr_entry(&mut emu, 0, 0, "ntdll.dll", 0, 0).unwrap(),
            )
        };
        for (entry, full, base) in [
            (process, process_path, executable),
            (dll, dll_path, "ntdll.dll"),
        ] {
            let names = if is64 {
                let entry = structures::LdrDataTableEntry64::load(entry, &emu.maps).unwrap();
                [entry.full_dll_name, entry.base_dll_name]
                    .map(|s| (s.buffer, s.length, s.maximum_length))
            } else {
                let entry = structures::LdrDataTableEntry::load(entry, &emu.maps).unwrap();
                [entry.full_dll_name, entry.base_dll_name]
                    .map(|s| (u64::from(s.buffer), s.length, s.maximum_length))
            };
            let [(path, path_len, _), (file, file_len, _)] = names;
            assert_eq!(file, path + (path_len - file_len) as u64);
            for ((buffer, length, capacity), expected) in names.into_iter().zip([full, base]) {
                assert_eq!(emu.maps.read_wide_string(buffer), expected);
                assert_eq!(length as usize, expected.encode_utf16().count() * 2);
                assert_eq!(capacity, length + 2);
            }
        }
    }
}

#[cfg(feature = "asset-tests")]
#[test]
// peb/teb/ldr basic tests
pub fn peb_teb_ldr_structures_test() {
    helpers::setup();

    assert_eq!(structures::TEB::size(), 0x1038);
    assert_eq!(structures::TEB::map_size(), 0x2000);
    assert_eq!(structures::TEB64::size(), 0x1878);
    assert_eq!(structures::TEB64::map_size(), 0x2000);

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.load_code(&sample!("exe32win_minecraft.bin")).unwrap();

    let peb = emu.maps.get_mem("peb");
    let peb_addr = peb.get_base();
    assert!(peb_addr > 0x1000);
    assert!(emu.maps.is_allocated(peb_addr));
    let teb = emu.maps.get_mem("teb");
    let teb_addr = teb.get_base();
    assert!(teb_addr > 0x1000);
    assert!(emu.maps.is_allocated(teb_addr));
    assert_eq!(teb.size(), structures::TEB::map_size());
    for offset in 0x1034..0x1038 {
        assert!(emu.maps.write_byte(teb_addr + offset, offset as u8));
        assert_eq!(emu.maps.read_byte(teb_addr + offset), Some(offset as u8));
    }
    let ldr = emu.maps.get_mem("ldr");
    let ldr_addr = ldr.get_base();
    assert!(ldr_addr > 0x1000);
    assert!(emu.maps.is_allocated(ldr_addr));

    let peb_struct = structures::Peb::load(peb_addr, &emu.maps).unwrap();
    let mut teb_struct = structures::TEB::load(teb_addr, &emu.maps).unwrap();
    let ldr_struct = structures::PebLdrData::load(ldr_addr, &emu.maps).unwrap();

    assert_eq!(
        ldr_struct.in_load_order_module_list.flink,
        ldr_struct.in_memory_order_module_list.flink - 0x8
    );
    assert_eq!(ldr_addr, peb_struct.ldr as u64);

    let mut ldr_entry = structures::LdrDataTableEntry::load(
        ldr_struct.in_load_order_module_list.flink as u64,
        &emu.maps,
    )
    .unwrap();
    let main_base = emu.maps.get_mem("exe32win_minecraft.pe").get_base();

    assert_eq!(peb_struct.image_base_addr, main_base as u32);
    assert_eq!(peb_struct.ldr, ldr_addr as u32);
    assert_eq!(peb_struct.being_debugged, 0);

    assert!(teb_struct.process_id > 0);
    assert!(teb_struct.thread_id > 0);

    assert_eq!(teb_struct.process_environment_block, peb_addr as u32);
    assert_eq!(teb_struct.last_error_value, 0);
    teb_struct.process_id = 0x1122_3344;
    teb_struct.thread_id = 0x5566_7788;
    teb_struct.current_locale = 0x409;
    teb_struct.exception_code = 0xc001_cafe;
    teb_struct.activation_context_stack_pointer = 0xaabb_ccdd;
    teb_struct.user32_reserved[25] = 0x2525_2525;
    teb_struct.user_reserved[4] = 0x4545_4545;
    teb_struct
        .save(teb_addr, emu.maps.get_mem_mut("teb"))
        .unwrap();
    for offset in 0x1034..0x1038 {
        assert_eq!(emu.maps.read_byte(teb_addr + offset), Some(offset as u8));
    }

    let teb_round_trip = structures::TEB::load(teb_addr, &emu.maps).unwrap();
    assert_eq!(teb_round_trip.process_id, 0x1122_3344);
    assert_eq!(teb_round_trip.thread_id, 0x5566_7788);
    assert_eq!(teb_round_trip.process_environment_block, peb_addr as u32);
    assert_eq!(teb_round_trip.current_locale, 0x409);
    assert_eq!(teb_round_trip.exception_code, 0xc001_cafe);
    assert_eq!(teb_round_trip.activation_context_stack_pointer, 0xaabb_ccdd);
    assert_eq!(teb_round_trip.user32_reserved[25], 0x2525_2525);
    assert_eq!(teb_round_trip.user_reserved[4], 0x4545_4545);
    let teb_map_round_trip = structures::TEB::load_map(teb_addr, emu.maps.get_mem("teb")).unwrap();
    assert_eq!(teb_map_round_trip.process_id, 0x1122_3344);
    assert_eq!(teb_map_round_trip.user_reserved[4], 0x4545_4545);
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::CLIENT_ID_PROCESS_ID_OFFSET),
        Some(0x1122_3344)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::CLIENT_ID_THREAD_ID_OFFSET),
        Some(0x5566_7788)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::PROCESS_ENVIRONMENT_BLOCK_OFFSET),
        Some(peb_addr as u32)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::CURRENT_LOCALE_OFFSET),
        Some(0x409)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::EXCEPTION_CODE_OFFSET),
        Some(0xc001_cafe)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,),
        Some(0xaabb_ccdd)
    );
    //assert!(teb_struct.environment_pointer > 0);

    let main_pe_w = emu.maps.get_addr_name(ldr_entry.dll_base as u64);
    assert!(main_pe_w.is_some());
    let main_pe = main_pe_w.unwrap();
    assert_eq!(main_pe, "exe32win_minecraft.pe");

    assert_eq!(
        ldr_entry.in_memory_order_links.flink,
        ldr_entry.in_load_order_links.flink + 0x8
    );
    assert_eq!(ldr_entry.in_initialization_order_links.flink, 0);
    assert_eq!(
        ldr_struct.in_initialization_order_module_list.flink,
        ldr_entry.in_load_order_links.flink
            + structures::LdrDataTableEntry::IN_INITIALIZATION_ORDER_LINKS_OFFSET as u32
    );

    assert_eq!(
        ldr_entry.in_memory_order_links.blink,
        ldr_entry.in_load_order_links.blink + 0x8
    );
    assert_eq!(ldr_entry.in_initialization_order_links.blink, 0);

    let sample_w = emu.maps.get_addr_name(ldr_entry.dll_base as u64);
    assert!(sample_w.is_some());
    let sample = sample_w.unwrap();
    assert_eq!(sample, "exe32win_minecraft.pe");

    // The first DLL links back to the initialization list head.
    for expected in ["ntdll.dll", "kernel32.dll", "kernelbase.dll"] {
        ldr_entry = structures::LdrDataTableEntry::load(
            ldr_entry.in_load_order_links.flink as u64,
            &emu.maps,
        )
        .unwrap();

        assert_eq!(
            ldr_entry.in_memory_order_links.flink,
            ldr_entry.in_load_order_links.flink + 0x8
        );
        assert_eq!(
            ldr_entry.in_initialization_order_links.flink,
            ldr_entry.in_memory_order_links.flink + 0x8
        );
        assert_eq!(
            ldr_entry.in_memory_order_links.blink,
            ldr_entry.in_load_order_links.blink + 0x8
        );
        let previous = if expected == "ntdll.dll" {
            (ldr_addr + structures::PebLdrData::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET) as u32
        } else {
            ldr_entry.in_load_order_links.blink
                + structures::LdrDataTableEntry::IN_INITIALIZATION_ORDER_LINKS_OFFSET as u32
        };
        assert_eq!(ldr_entry.in_initialization_order_links.blink, previous);
        assert_eq!(
            emu.maps
                .read_wide_string(ldr_entry.base_dll_name.buffer as u64),
            expected
        );
    }

    // Dependencies are appended after the core prefix; retain the original
    // netapi32 assertions without requiring it to occupy a fixed position.
    let first_entry = ldr_struct.in_load_order_module_list.flink as u64;
    let mut found_netapi = false;
    for _ in 0..4096 {
        let name = emu
            .maps
            .read_wide_string(ldr_entry.base_dll_name.buffer as u64);
        if name == "netapi32.dll" {
            found_netapi = true;
            break;
        }
        let next = ldr_entry.in_load_order_links.flink as u64;
        if next == first_entry {
            break;
        }
        ldr_entry = structures::LdrDataTableEntry::load(next, &emu.maps).unwrap();
    }
    assert!(
        found_netapi,
        "netapi32.dll should remain linked after core modules"
    );

    let sample_w = emu.maps.get_addr_name(ldr_entry.dll_base as u64);
    assert!(sample_w.is_some());
    let sample = sample_w.unwrap();
    assert_eq!(sample, "netapi32.pe");

    let ntdll_str_ptr = ldr_entry.base_dll_name.buffer as u64;
    assert!(ntdll_str_ptr > 0);
    let ntdll_str = emu.maps.read_wide_string(ntdll_str_ptr);
    assert_eq!(ntdll_str, "netapi32.dll");

    let ntdll_str_ptr = ldr_entry.full_dll_name.buffer as u64;
    assert!(ntdll_str_ptr > 0);
    let ntdll_str = emu.maps.read_wide_string(ntdll_str_ptr);
    assert_eq!(ntdll_str, "C:\\Windows\\System32\\netapi32.dll");

    // 64BITS //

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();
    emu.load_code(&sample!("exe64win_msgbox.bin")).unwrap();

    let peb = emu.maps.get_mem("peb");
    let peb_addr = peb.get_base();
    assert!(peb_addr > 0x1000);
    assert!(emu.maps.is_allocated(peb_addr));
    let teb = emu.maps.get_mem("teb");
    let teb_addr = teb.get_base();
    assert!(teb_addr > 0x1000);
    assert!(emu.maps.is_allocated(teb_addr));
    assert_eq!(teb.size(), structures::TEB64::map_size());
    assert!(
        emu.maps
            .write_byte(teb_addr + structures::TEB64::size() as u64 - 1, 0xa5)
    );
    assert_eq!(
        emu.maps
            .read_byte(teb_addr + structures::TEB64::size() as u64 - 1),
        Some(0xa5)
    );
    let ldr = emu.maps.get_mem("ldr");
    let ldr_addr = ldr.get_base();
    assert!(ldr_addr > 0x1000);
    assert!(emu.maps.is_allocated(ldr_addr));

    let peb_struct = structures::Peb64::load(peb_addr, &emu.maps).unwrap();
    let mut teb_struct = structures::TEB64::load(teb_addr, &emu.maps).unwrap();

    let main_base64 = emu.maps.get_mem("exe64win_msgbox.pe").get_base();
    assert_eq!(peb_struct.image_base_addr, main_base64);
    assert_eq!(peb_struct.ldr, ldr_addr);
    assert_eq!(peb_struct.being_debugged, 0);

    assert!(teb_struct.process_id > 0);
    assert!(teb_struct.thread_id > 0);

    assert_eq!(teb_struct.process_environment_block, peb_addr);
    assert_eq!(teb_struct.last_error_value, 0);
    teb_struct.process_id = 0x1122_3344_5566_7788;
    teb_struct.thread_id = 0x8877_6655_4433_2211;
    teb_struct.current_locale = 0x1234;
    teb_struct.fp_software_status_register = 0x5678;
    teb_struct.exception_code = 0xc001_cafe;
    teb_struct.activation_context_stack_pointer = 0x1234_5678_9abc_def0;
    teb_struct.user32_reserved[0] = 0x1111_1111;
    teb_struct.user32_reserved[25] = 0x2525_2525;
    teb_struct.user_reserved[0] = 0x3333_3333;
    teb_struct.user_reserved[4] = 0x4545_4545;
    teb_struct.wow32_reserved = 0x1122_3344_5566_7788;
    teb_struct
        .save(teb_addr, emu.maps.get_mem_mut("teb"))
        .unwrap();

    let teb_round_trip = structures::TEB64::load(teb_addr, &emu.maps).unwrap();
    assert_eq!(teb_round_trip.process_id, 0x1122_3344_5566_7788);
    assert_eq!(teb_round_trip.thread_id, 0x8877_6655_4433_2211);
    assert_eq!(teb_round_trip.current_locale, 0x1234);
    assert_eq!(teb_round_trip.fp_software_status_register, 0x5678);
    assert_eq!(teb_round_trip.exception_code, 0xc001_cafe);
    assert_eq!(
        teb_round_trip.activation_context_stack_pointer,
        0x1234_5678_9abc_def0
    );
    assert_eq!(teb_round_trip.user32_reserved[0], 0x1111_1111);
    assert_eq!(teb_round_trip.user32_reserved[25], 0x2525_2525);
    assert_eq!(teb_round_trip.user_reserved[0], 0x3333_3333);
    assert_eq!(teb_round_trip.user_reserved[4], 0x4545_4545);
    let teb_map_round_trip =
        structures::TEB64::load_map(teb_addr, emu.maps.get_mem("teb")).unwrap();
    assert_eq!(teb_map_round_trip.process_id, 0x1122_3344_5566_7788);
    assert_eq!(teb_map_round_trip.user_reserved[4], 0x4545_4545);
    assert_eq!(
        emu.maps
            .read_qword(teb_addr + structures::TEB64::WOW32_RESERVED_OFFSET),
        Some(0x1122_3344_5566_7788)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB64::CURRENT_LOCALE_OFFSET),
        Some(0x1234)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB64::FP_SOFTWARE_STATUS_REGISTER_OFFSET,),
        Some(0x5678)
    );
    assert_eq!(
        emu.maps
            .read_dword(teb_addr + structures::TEB64::EXCEPTION_CODE_OFFSET,),
        Some(0xc001_cafe)
    );
    assert_eq!(
        emu.maps
            .read_qword(teb_addr + structures::TEB64::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,),
        Some(0x1234_5678_9abc_def0)
    );
    //assert!(teb_struct.environment_pointer > 0);

    let ldr_struct = structures::PebLdrData64::load(ldr_addr, &emu.maps).unwrap();
    let entry_addr = ldr_struct.in_load_order_module_list.flink;
    assert!(entry_addr >= 0x1000);
    let mut ldr_entry = structures::LdrDataTableEntry64::load(entry_addr, &emu.maps).unwrap();

    //let ntdll_addr = emu.maps.get_mem("ntdll.pe").get_base();

    assert_eq!(
        ldr_entry.in_memory_order_links.flink,
        ldr_entry.in_load_order_links.flink + 0x10
    );
    assert_eq!(ldr_entry.in_initialization_order_links.flink, 0);
    assert_eq!(
        ldr_struct.in_initialization_order_module_list.flink,
        ldr_entry.in_load_order_links.flink
            + structures::LdrDataTableEntry64::IN_INITIALIZATION_ORDER_LINKS_OFFSET
    );

    assert_eq!(
        ldr_entry.in_memory_order_links.blink,
        ldr_entry.in_load_order_links.blink + 0x10
    );
    assert_eq!(ldr_entry.in_initialization_order_links.blink, 0);

    let sample_w = emu.maps.get_addr_name(ldr_entry.dll_base);
    assert!(sample_w.is_some());
    let sample = sample_w.unwrap();
    assert_eq!(sample, "exe64win_msgbox.pe");

    // follow to next flink (ntdll)
    ldr_entry =
        structures::LdrDataTableEntry64::load(ldr_entry.in_load_order_links.flink, &emu.maps)
            .unwrap();

    assert_eq!(
        ldr_entry.in_memory_order_links.flink,
        ldr_entry.in_load_order_links.flink + 0x10
    );
    assert_eq!(
        ldr_entry.in_initialization_order_links.flink,
        ldr_entry.in_memory_order_links.flink + 0x10
    );

    let module = emu.maps.read_wide_string(ldr_entry.base_dll_name.buffer);
    assert_eq!(module, "ntdll.dll");

    ldr_entry =
        structures::LdrDataTableEntry64::load(ldr_entry.in_load_order_links.flink, &emu.maps)
            .unwrap();
    assert_eq!(
        emu.maps.read_wide_string(ldr_entry.base_dll_name.buffer),
        "kernel32.dll"
    );

    ldr_entry =
        structures::LdrDataTableEntry64::load(ldr_entry.in_load_order_links.flink, &emu.maps)
            .unwrap();
    assert_eq!(
        emu.maps.read_wide_string(ldr_entry.base_dll_name.buffer),
        "kernelbase.dll"
    );

    assert_eq!(
        ldr_entry.in_memory_order_links.blink,
        ldr_entry.in_load_order_links.blink + 0x10
    );
    assert_eq!(
        ldr_entry.in_initialization_order_links.blink,
        ldr_entry.in_memory_order_links.blink + 0x10
    );

    let sample_w = emu.maps.get_addr_name(ldr_entry.dll_base);
    assert!(sample_w.is_some());
    let sample = sample_w.unwrap();
    assert_eq!(sample, "kernelbase.pe");

    let ntdll_str_ptr = ldr_entry.base_dll_name.buffer;
    assert!(ntdll_str_ptr > 0);
    let ntdll_str = emu.maps.read_wide_string(ntdll_str_ptr);
    assert_eq!(ntdll_str, "kernelbase.dll");

    let ntdll_str_ptr = ldr_entry.full_dll_name.buffer;
    assert!(ntdll_str_ptr > 0);
    let ntdll_str = emu.maps.read_wide_string(ntdll_str_ptr);
    assert_eq!(ntdll_str, "C:\\Windows\\System32\\kernelbase.dll");
}

fn check_structure<T: Structure>(emu: &mut Emu, source: u64, dest: u64) {
    let source_map = emu.maps.get_mem("source");
    let record = T::load(source, &emu.maps).unwrap();
    let expected = format!("{record:?}");
    let from_map = T::load_map(source, source_map).unwrap();
    assert_eq!(format!("{from_map:?}"), expected);
    assert_eq!(
        format!("{:?}", T::load_partial(source, &emu.maps)),
        expected
    );

    let last = source_map.get_bottom() - 1;
    assert!(T::load_map(last, source_map).is_err());
    assert!(T::load(last, &emu.maps).is_err());
    assert!(T::load(u64::MAX, &emu.maps).is_err());
    assert!(record.save(u64::MAX, &mut emu.maps).is_err());

    record.save(dest, &mut emu.maps).unwrap();
    assert_eq!(format!("{:?}", T::load(dest, &emu.maps).unwrap()), expected);
    let output = emu.maps.get_mem_mut("output");
    assert!(output.set_permission_range(dest, PAGE_SIZE, Permission::READ));
    assert!(record.save(dest, output).is_err());
    assert!(output.set_permission_range(dest, PAGE_SIZE, Permission::READ_WRITE));
    output.write_byte(dest, 0);
    record.save(dest, output).unwrap();
    assert_eq!(
        format!("{:?}", T::load_map(dest, output).unwrap()),
        expected
    );
}

#[test]
fn windows_structures_share_the_same_layout_across_memory_backends() {
    let mut emu = emu64();
    let source = 0x10000;
    let dest = source + 2 * PAGE_SIZE;
    emu.maps
        .create_map("source", source, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("output", dest, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    let pattern: Vec<_> = (0..PAGE_SIZE).map(|i| (i + 1) as u8).collect();
    assert!(emu.maps.write_bytes(source, &pattern));

    // The records also exercise both NT_TIBs, the x86 UNICODE_STRING and the scope table.
    check_structure::<structures::TEB>(&mut emu, source, dest);
    check_structure::<structures::TEB64>(&mut emu, source, dest);
    check_structure::<structures::Peb>(&mut emu, source, dest);
    check_structure::<structures::Peb64>(&mut emu, source, dest);
    check_structure::<structures::ListEntry>(&mut emu, source, dest);
    check_structure::<structures::ListEntry64>(&mut emu, source, dest);
    check_structure::<structures::PebLdrData>(&mut emu, source, dest);
    check_structure::<structures::PebLdrData64>(&mut emu, source, dest);
    check_structure::<structures::LdrDataTableEntry>(&mut emu, source, dest);
    check_structure::<structures::LdrDataTableEntry64>(&mut emu, source, dest);
    check_structure::<structures::RtlUserProcessParameters32>(&mut emu, source, dest);
    check_structure::<structures::RtlUserProcessParameters64>(&mut emu, source, dest);
    check_structure::<structures::UnicodeString64>(&mut emu, source, dest);
    check_structure::<structures::ExceptionPointers<u32>>(&mut emu, source, dest);
    check_structure::<structures::ExceptionPointers<u64>>(&mut emu, source, dest);
    check_structure::<structures::MemoryBasicInformation32>(&mut emu, source, dest);
    check_structure::<structures::MemoryBasicInformation64>(&mut emu, source, dest);
    check_structure::<structures::SystemTime>(&mut emu, source, dest);
    check_structure::<structures::SystemInfo<u32>>(&mut emu, source, dest);
    check_structure::<structures::SystemInfo<u64>>(&mut emu, source, dest);
    check_structure::<structures::Hostent<u32>>(&mut emu, source, dest);
    check_structure::<structures::Hostent<u64>>(&mut emu, source, dest);
    check_structure::<structures::FileStandardInformation>(&mut emu, source, dest);
    check_structure::<structures::VS_VERSIONINFO>(&mut emu, source, dest);
    check_structure::<structures::CpInfo>(&mut emu, source, dest);
    check_structure::<ImageExportDirectory>(&mut emu, source, dest);
    check_structure::<structures::CppEhRecord>(&mut emu, source, dest);
    check_structure::<structures::Eh3ExceptionRegistration>(&mut emu, source, dest);
}

#[test]
fn partial_reads_distinguish_zero_missing_and_later_fields() {
    let mut emu = emu64();
    let base = 0x10000;
    let map = emu
        .maps
        .create_map("teb", base, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    let stack = base + structures::TEB64::NT_TIB_STACK_BASE_OFFSET;
    let reserved = base + structures::TEB64::USER32_RESERVED_OFFSET;
    map.write_qword(base + structures::TEB64::NT_TIB_STACK_LIMIT_OFFSET, 42);
    map.write_dword(reserved + size_of::<u32>() as u64, 17);
    assert!(map.set_permission_range(stack, 1, Permission::WRITE));
    assert!(map.set_permission_range(reserved, 1, Permission::WRITE));

    let error = structures::TEB64::load_map(base, map).unwrap_err();
    assert!(error.message.contains("stack_base"));
    assert!(error.message.contains(&format!("{stack:#x}")));
    assert!(structures::TEB64::load(base, &emu.maps).is_err());
    let partial = format!("{:?}", structures::TEB64::load_partial(base, &emu.maps));
    assert!(partial.contains("exception_list: 0, stack_base: <unreadable>, stack_limit: 42"));
    assert!(partial.contains("user32_reserved: [<unreadable>, 17,"));
    let overflow = format!(
        "{:?}",
        structures::ListEntry::load_partial(u64::MAX, &emu.maps)
    );
    assert!(overflow.contains("flink: <unreadable>, blink: <unreadable>"));
}

#[test]
fn structure_access_can_cross_adjacent_maps_and_preserves_padding() {
    let mut emu = emu32();
    let base = 0x10000;
    let split = 2;
    emu.maps
        .create_map("start", base, split, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("end", base + split, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    let info = structures::CpInfo::new();
    let last = base + structures::CpInfo::size() as u64 - 1;
    assert!(emu.maps.write_byte(last, 0xcc));
    info.save(base, &mut emu.maps).unwrap();
    let loaded = structures::CpInfo::load(base, &emu.maps).unwrap();
    assert_eq!(loaded.max_char_size, info.max_char_size);
    assert_eq!(loaded.default_char, info.default_char);
    assert_eq!(emu.maps.read_byte(last), Some(0xcc));
    assert!(structures::CpInfo::load_map(base, emu.maps.get_mem("start")).is_err());
}

#[test]
fn list_save_checks_both_links_before_writing() {
    let mut emu = emu32();
    let base = 0x10000;
    let width = size_of::<u32>() as u64;
    let next = base + width;
    emu.maps
        .create_map("first", base, width, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("second", next, width, Permission::READ)
        .unwrap();
    let entry = structures::ListEntry {
        flink: 12,
        blink: 34,
    };
    let error = entry.save(base, &mut emu.maps).unwrap_err();
    assert!(error.message.contains("blink"));
    assert_eq!(emu.maps.read_dword(base), Some(0));
    assert_eq!(emu.maps.read_dword(next), Some(0));
}

#[test]
fn version_header_rejects_an_unwritable_value_before_writing_the_key() {
    let mut emu = emu32();
    let base = 0x10000;
    let version = structures::VS_VERSIONINFO::new();
    let size = structures::VS_VERSIONINFO::size() as u64;
    let split = offset_of!(structures::VS_VERSIONINFO, value) as u64;
    emu.maps
        .create_map("start", base, split, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("end", base + split, size - split, Permission::READ)
        .unwrap();
    assert!(version.save(base, &mut emu.maps).is_err());
    assert!(
        emu.maps
            .read_bytes(base, split as usize)
            .iter()
            .all(|byte| *byte == 0)
    );
}
