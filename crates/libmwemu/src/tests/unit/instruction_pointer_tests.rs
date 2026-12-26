use std::cell::RefCell;
use std::rc::Rc;

use rs_header::pe::export_index::{ExportIndexData, ExportTarget, NamedExport};
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;

use crate::api::windows::policy::{ApiDisposition, ApiMode, ApiRoute, ApiStopReason};
use crate::arch::OperatingSystem;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::tests::helpers::{self, LOADER32, LOADER64, prepare_winapi};
use crate::{emu_aarch64, emu32, emu64};

const MODULE_BASE: u64 = 0x7FF0_0000_0000;
const NATIVE_MAP_BASE: u64 = MODULE_BASE + 0x1_000;
const STACK_TOP: u64 = 0x8000_0000_0800;
const CALLER_IP: u64 = 0x0001_0000;
const CALLER_NEXT: u64 = CALLER_IP + 2;

#[test]
fn linux_rejects_an_unmapped_instruction_pointer() {
    const UNMAPPED: u64 = 0xdead_beef;
    let mut x86 = emu32();
    let mut x64 = emu64();
    for emu in [&mut x86, &mut x64] {
        assert!(emu.os.is_windows());
        emu.set_os(OperatingSystem::Linux);
    }
    assert!(!x86.set_eip(UNMAPPED, false));
    assert!(!x64.set_rip_with_check(UNMAPPED, false));
}

#[test]
fn arm64_imports_return_via_lr_and_preserve_the_strict_stop() {
    const METRICS: u64 = 0x2100;
    const UNKNOWN: u64 = 0x2120;
    const ORDINAL: u64 = (1 << 63) | 17;
    let mut emu = emu_aarch64();
    emu.set_os(OperatingSystem::Windows);
    emu.set_api_mode(ApiMode::Strict);
    let mut pe = PE64::parse("test.exe", LOADER64).expect("valid PE fixture");
    pe.iat_names
        .insert(METRICS, "USER32.dll!GetSystemMetrics".into());
    pe.iat_names.insert(ORDINAL, "COMCTL32.dll!#17".into());
    pe.iat_names.insert(UNKNOWN, "missing.dll!Probe".into());
    emu.pe64 = Some(pe);
    emu.set_sp(STACK_TOP);
    emu.regs_aarch64_mut().x[30] = CALLER_IP;
    emu.regs_aarch64_mut().x[0] = 0;
    assert!(emu.set_pc_aarch64(METRICS));
    assert_eq!(emu.pc(), CALLER_IP);
    assert_eq!(emu.sp(), STACK_TOP);
    assert_eq!(emu.regs_aarch64().x[0], 1920);
    assert!(emu.set_pc_aarch64(ORDINAL));
    assert_eq!(emu.pc(), CALLER_IP);
    assert!(!emu.api_policy.stopped());
    assert_eq!(emu.sp(), STACK_TOP);
    assert!(emu.set_pc_aarch64(UNKNOWN));
    let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
    assert_eq!(outcome.call.route, ApiRoute::Import);
    assert_eq!(outcome.call.name, "Probe");
    assert_eq!(
        outcome.disposition,
        ApiDisposition::Stopped(ApiStopReason::StrictPolicy)
    );
}

#[test]
fn unmapped_imports_retain_their_name_in_strict_mode() {
    const THUNK: u32 = 0x2100;
    const IMPORT: &str = "missing.dll!Probe";
    for is64 in [false, true] {
        for emulate_winapi in [false, true] {
            let (mut emu, _) = prepare_winapi(is64);
            emu.cfg.emulate_winapi = emulate_winapi;
            emu.set_api_mode(ApiMode::Strict);
            if is64 {
                let mut pe = PE64::parse("test.exe", LOADER64).expect("valid PE fixture");
                pe.iat_names.insert(THUNK as u64, IMPORT.into());
                emu.pe64 = Some(pe);
                assert!(emu.stack_push64(CALLER_NEXT));
                assert!(emu.set_rip_with_check(THUNK as u64, false));
            } else {
                let mut pe = PE32::parse("test.exe", LOADER32).expect("valid PE fixture");
                pe.iat_names.insert(THUNK, IMPORT.into());
                emu.pe32 = Some(pe);
                assert!(emu.stack_push32(CALLER_NEXT as u32));
                assert!(emu.set_eip(THUNK as u64, false));
            }
            let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
            assert_eq!(outcome.call.library, "missing.dll");
            assert_eq!(outcome.call.name, "Probe");
            assert_eq!(outcome.call.route, ApiRoute::Import);
            assert_eq!(
                outcome.disposition,
                ApiDisposition::Stopped(ApiStopReason::StrictPolicy)
            );
        }
    }
}

fn build_native_emu(module: &str, map_name: &str, export_name: &str) -> Emu {
    let mut emu = emu64();
    emu.os = OperatingSystem::Windows;
    emu.cfg.verbose = 0;
    emu.cfg.nocolors = true;

    emu.maps
        .create_map(
            "native_caller",
            CALLER_IP,
            0x400,
            Permission::READ_WRITE_EXECUTE,
        )
        .expect("create caller map");
    emu.maps.write_bytes(CALLER_IP, &[0xFF, 0xD0, 0x90, 0x90]);

    emu.maps
        .create_map(map_name, NATIVE_MAP_BASE, 0x1_000, Permission::READ_EXECUTE)
        .expect("create native map");
    emu.maps.write_byte(NATIVE_MAP_BASE, 0xC3);

    emu.maps
        .create_map(
            "native_stack",
            0x8000_0000_0000u64,
            0x1_000,
            Permission::READ_WRITE,
        )
        .expect("create stack map");
    emu.regs_mut().rsp = STACK_TOP;

    let parsed = ExportIndexData {
        export_base: 1,
        number_of_functions: 1,
        ordinal_targets: vec![Some(ExportTarget::Direct { rva: 0x1_000 })],
        named_exports: vec![NamedExport {
            name: export_name.to_string(),
            ordinal_index: 0,
        }],
    };
    helpers::register_export_module(&mut emu, module, MODULE_BASE, parsed);
    emu
}

#[test]
fn ssdt_leaves_utf_size_queries_to_the_mapped_ntdll() {
    for export in ["RtlUnicodeToUTF8N", "RtlUTF8ToUnicodeN"] {
        let mut emu = build_native_emu("ntdll.dll", "ntdll.text", export);
        emu.cfg.emulate_winapi = true;
        let count = STACK_TOP + 0x70;
        let input = STACK_TOP + 0x80;
        emu.maps.write_dword(count, u32::MAX);
        emu.maps.write_bytes(input, b"A\0B\0");
        // The SSDT PE-to-DLL call adds home space below this stack pointer.
        emu.maps.write_dword(STACK_TOP, 4);
        let regs = emu.regs_mut();
        regs.rax = NATIVE_MAP_BASE;
        regs.rip = CALLER_IP;
        regs.rcx = 0;
        regs.rdx = 0;
        regs.r8 = count;
        regs.r9 = input;

        assert!(emu.step());
        assert_eq!(emu.pc(), NATIVE_MAP_BASE, "{export}");
        assert_eq!(emu.maps.read_qword(emu.sp()), Some(CALLER_NEXT));
        assert_eq!(emu.maps.read_dword(count), Some(u32::MAX));
    }
}

#[test]
fn ssdt_uses_the_guest_heap_for_allocated_unicode_strings() {
    let mut emu = build_native_emu("ntdll.dll", "ntdll.text", "RtlAnsiStringToUnicodeString");
    emu.cfg.emulate_winapi = true;
    let input = STACK_TOP + 0x80;
    let output = STACK_TOP + 0xa0;
    let text = STACK_TOP + 0xc0;
    emu.maps.write_bytes(text, b"gdi32");
    emu.maps.write_word(input, 5);
    emu.maps.write_word(input + 2, 5);
    emu.maps.write_qword(input + 8, text);
    let regs = emu.regs_mut();
    regs.rax = NATIVE_MAP_BASE;
    regs.rip = CALLER_IP;
    regs.rcx = output;
    regs.rdx = input;
    regs.r8 = 1;
    assert!(emu.step());
    assert_eq!(emu.pc(), NATIVE_MAP_BASE);
    assert_eq!(emu.maps.read_qword(output + 8), Some(0));
}

#[test]
fn msvcrt_synthetic_exports_dispatch_instead_of_executing_the_ret_slot() {
    const RETURN_PC: u64 = 0x10000;
    let (mut emu, data) = prepare_winapi(true);
    let base = emu.create_stub_pe64("msvcrt.dll", &["strlen"]);
    let target = emu.api_name_to_addr("strlen");
    assert!(base != 0 && target > base);
    emu.maps.write_bytes(data, b"string\0");
    emu.regs_mut().rcx = data;
    emu.regs_mut().rax = u64::MAX;
    let before = emu.regs().rsp;
    assert!(emu.stack_push64(RETURN_PC));
    emu.handle_winapi(target);
    assert_eq!(emu.regs().rax, 6);
    assert_eq!(emu.regs().rsp, before);
    assert_eq!(emu.pc(), RETURN_PC);
}

#[test]
fn msvcrt_mapped_exports_use_the_same_model_as_synthetic_imports() {
    for section in ["msvcrt.text", "msvcrtfothk"] {
        for via_import in [false, true] {
            let mut emu = build_native_emu("msvcrt.dll", section, "strlen");
            let input = CALLER_IP + 0x100;
            emu.maps.write_bytes(input, b"example\0");
            emu.regs_mut().rcx = input;
            emu.regs_mut().rip = CALLER_IP;
            let target = if via_import {
                let thunk = 0xdead_beef;
                let mut pe = PE64::parse("synthetic.dll", LOADER64).expect("valid PE fixture");
                pe.iat_names.insert(thunk, "msvcrt.dll!strlen".to_string());
                emu.pe64 = Some(pe);
                thunk
            } else {
                NATIVE_MAP_BASE
            };
            emu.regs_mut().rax = target;
            assert!(emu.step());
            assert_eq!(emu.regs().rax, 7);
            assert_eq!(emu.regs().rsp, STACK_TOP);
            assert_eq!(emu.regs().rip, CALLER_IP + 2);
        }
    }
}

#[test]
fn msvcrt_native_executes_text_section_bytes() {
    let mut emu = build_native_emu("msvcrt.dll", "msvcrt.text", "__future_init");

    let calls: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
    let calls_for_hook = Rc::clone(&calls);
    emu.hooks.on_winapi_call(move |_emu, _rip, called_addr| {
        calls_for_hook.borrow_mut().push(called_addr);
        true
    });

    emu.regs_mut().rax = NATIVE_MAP_BASE;
    emu.regs_mut().rip = CALLER_IP;
    emu.regs_mut().rsp = STACK_TOP;

    assert!(emu.step());
    assert_eq!(emu.regs().rip, NATIVE_MAP_BASE);
    assert_eq!(emu.regs().rsp, STACK_TOP - 8);
    assert_eq!(emu.maps.get_addr_name(NATIVE_MAP_BASE), Some("msvcrt.text"),);
    assert_eq!(emu.api_addr_to_name(NATIVE_MAP_BASE), "__future_init");
    assert_eq!(
        calls.borrow().as_slice(),
        &[NATIVE_MAP_BASE],
        "on_winapi_call must observe the msvcrt text entry exactly once",
    );
    assert!(
        emu.call_stack().last().is_some(),
        "native gadget must inherit the call-stack frame",
    );
}

#[test]
fn mapped_crt_private_branches_keep_the_original_return_address() {
    let mut emu = build_native_emu("msvcrt.dll", "msvcrt.text", "future_export");
    // A private branch must not consume the return address pushed by the original call.
    emu.regs_mut().rax = NATIVE_MAP_BASE;
    emu.regs_mut().rip = CALLER_IP;
    emu.regs_mut().rsp = STACK_TOP;
    assert!(emu.step());
    assert!(emu.set_rip_with_check(NATIVE_MAP_BASE + 0x1c, true));
    assert_eq!(emu.pc(), NATIVE_MAP_BASE + 0x1c);
    assert_eq!(emu.sp(), STACK_TOP - 8);
    assert_eq!(emu.maps.read_qword(emu.sp()), Some(CALLER_NEXT));
    assert!(!emu.api_policy.stopped());
}

#[test]
fn msvcrt_native_executes_fothk_section_bytes() {
    let mut emu = build_native_emu("msvcrt.dll", "msvcrtfothk", "__future_init");

    emu.regs_mut().rax = NATIVE_MAP_BASE;
    emu.regs_mut().rip = CALLER_IP;
    emu.regs_mut().rsp = STACK_TOP;

    assert!(emu.step());
    assert_eq!(emu.regs().rip, NATIVE_MAP_BASE);
    assert_eq!(emu.maps.get_addr_name(NATIVE_MAP_BASE), Some("msvcrtfothk"),);
    assert_eq!(emu.regs().rsp, STACK_TOP - 8);
}

#[test]
fn msvcrt_native_unlisted_export_executes_without_fallback_stub() {
    let mut emu = build_native_emu("msvcrt.dll", "msvcrt.text", "future_export");

    emu.regs_mut().rax = NATIVE_MAP_BASE;
    emu.regs_mut().rip = CALLER_IP;
    emu.regs_mut().rsp = STACK_TOP;

    assert_eq!(emu.api_addr_to_name(NATIVE_MAP_BASE), "future_export");

    assert!(emu.step());
    assert_eq!(emu.regs().rip, NATIVE_MAP_BASE);
    assert!(!emu.call_stack().is_empty());
}

#[test]
fn msvcrt_native_resolved_iat_thunk_executes_natively() {
    let mut emu = build_native_emu("msvcrt.dll", "msvcrt.text", "__future_init");

    let mut pe = PE64::parse("synthetic.dll", LOADER64).expect("valid PE fixture");
    let thunk: u64 = 0x0000_DEAD_BEEF;
    pe.iat_names
        .insert(thunk, "msvcrt.dll!__future_init".to_string());
    emu.pe64 = Some(pe);

    emu.regs_mut().rax = thunk;
    emu.regs_mut().rip = CALLER_IP;
    emu.regs_mut().rsp = STACK_TOP;

    assert!(emu.step());
    assert_eq!(emu.regs().rip, NATIVE_MAP_BASE);
    assert_eq!(emu.regs().rsp, STACK_TOP - 8);
    assert!(emu.call_stack().last().is_some());
}

#[test]
fn msvcrt_native_unresolved_msvcrt_dll_thunk_warns_and_skips() {
    let mut emu = emu64();
    emu.os = OperatingSystem::Windows;
    emu.cfg.verbose = 0;
    emu.cfg.nocolors = true;

    // Caller + stack so the dispatcher can pop a return address cleanly.
    emu.maps
        .create_map(
            "msvcrt_native_caller",
            CALLER_IP,
            0x400,
            Permission::READ_WRITE_EXECUTE,
        )
        .expect("create caller map");
    emu.maps.write_bytes(CALLER_IP, &[0xFF, 0xD0, 0x90, 0x90]);
    emu.maps
        .create_map(
            "msvcrt_native_stack",
            0x8000_0000_0000u64,
            0x1_000,
            Permission::READ_WRITE,
        )
        .expect("create stack map");
    emu.regs_mut().rsp = STACK_TOP;
    emu.regs_mut().rip = CALLER_IP;

    // Synthetic PE64 tagged as msvcrt.dll!_initterm but with no
    // matching export index — the dispatcher must warn and resume at
    // the caller without leaking the RA or call-stack frame.
    let mut pe = PE64::parse("synthetic.dll", LOADER64).expect("valid PE fixture");
    let thunk: u64 = 0x0000_DEAD_C0DE;
    pe.iat_names
        .insert(thunk, "msvcrt.dll!_initterm".to_string());
    // PEB/TEB/LDR maps must exist so the resolver's PEB fallback walker
    // can return cleanly when the synthetic msvcrt.dll image is absent.
    emu.maps
        .create_map("peb", 0x7ff7_0000_0000u64, 0x1000, Permission::READ_WRITE)
        .expect("create peb map");
    emu.maps
        .create_map("teb", 0x7ff7_0000_1000u64, 0x1000, Permission::READ_WRITE)
        .expect("create teb map");
    emu.maps
        .create_map("ldr", 0x7ff7_0000_2000u64, 0x1000, Permission::READ_WRITE)
        .expect("create ldr map");
    emu.pe64 = Some(pe);
    emu.regs_mut().rax = thunk;
    assert!(emu.step());
    assert!(emu.call_stack().is_empty());
}
