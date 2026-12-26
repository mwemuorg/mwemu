use crate::arch::OperatingSystem;
use crate::emu64;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::tests::helpers;
use crate::windows::constants::memory::{DEFAULT_STACK_RESERVE, PAGE_GUARD};
use crate::windows::structures::TEB64;

#[cfg(feature = "asset-tests")]
#[test]
// stack64 tests
pub fn stack64_test() {
    helpers::setup();

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();
    emu.init_win32(false, false).unwrap();

    let stack_check = emu.maps.get_map_by_name("stack");
    assert!(stack_check.is_some());
    let stack = stack_check.unwrap();
    let base = stack.get_base();

    assert!(emu.regs().rsp < emu.regs().rbp);
    assert!(emu.regs().rsp > stack.get_base());
    assert!(emu.regs().rsp < stack.get_bottom());
    assert!(emu.regs().rbp > stack.get_base());
    assert!(emu.regs().rbp < stack.get_bottom());
    assert!(stack.inside(emu.regs().rsp));
    assert!(stack.inside(emu.regs().rbp));

    for i in 0..5000 {
        emu.stack_push64(i as u64);
    }
    emu.stack_pop64(false);

    assert!(emu.regs().rsp > base);
}

#[test]
fn initial_test_stack_alignment_bare_metal() {
    let mut emu = emu64();
    emu.init_cpu();
    assert_eq!(
        emu.regs().rsp % 16,
        0,
        "64bits stack has to be aligned to 16"
    );
}

#[test]
fn pe_stack64_avoids_a_relocated_image_in_the_default_stack_range() {
    const IMAGE_BASE: u64 = 0x30_0000;
    const TEB: u64 = 0x1_0000;
    let mut emu = emu64();
    emu.os = OperatingSystem::Windows;
    emu.maps
        .create_map("teb", TEB, TEB64::map_size() as u64, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("image", IMAGE_BASE, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    let signature = u16::from_le_bytes(*b"MZ");
    assert!(emu.maps.write_word(IMAGE_BASE, signature));

    emu.init_pe_stack64(DEFAULT_STACK_RESERVE, PAGE_SIZE)
        .unwrap();

    let top = emu.cfg.stack_addr + DEFAULT_STACK_RESERVE;
    assert!(top <= IMAGE_BASE || emu.cfg.stack_addr >= IMAGE_BASE + PAGE_SIZE);
    assert!((top - PAGE_SIZE..top).contains(&emu.sp()));
    assert_eq!(
        emu.maps.read_qword(TEB + TEB64::NT_TIB_STACK_BASE_OFFSET),
        Some(top)
    );
    assert_eq!(emu.maps.read_word(IMAGE_BASE), Some(signature));
}

#[test]
fn pe_stack64_accepts_sequential_probes_beyond_the_default_stack() {
    const RESERVE: u64 = 16 * DEFAULT_STACK_RESERVE;
    let mut emu = emu64();
    emu.os = OperatingSystem::Windows;
    let teb = 0x10000;
    emu.maps
        .create_map("teb", teb, TEB64::map_size() as u64, Permission::READ_WRITE)
        .unwrap();
    emu.init_pe_stack64(RESERVE, PAGE_SIZE).unwrap();
    let base = emu.cfg.stack_addr;
    let top = base + RESERVE;
    let mut limit = top - PAGE_SIZE;
    assert_eq!(
        emu.maps.read_qword(teb + TEB64::NT_TIB_STACK_BASE_OFFSET),
        Some(top)
    );
    assert_eq!(
        emu.maps.read_qword(teb + TEB64::NT_TIB_STACK_LIMIT_OFFSET),
        Some(limit)
    );
    // A loader entry point is recorded for the main thread as well as worker threads.
    emu.current_thread_mut().windows_start_address = Some(0x401000);
    let guarantee = top - 128;
    assert!(emu.maps.write_dword(guarantee, (5 * PAGE_SIZE) as u32));
    assert_eq!(
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "SetThreadStackGuarantee",
            &[guarantee]
        ),
        1
    );
    assert_eq!(emu.maps.read_dword(guarantee), Some(0));
    assert!(!emu.try_grow_stack(limit - 2 * PAGE_SIZE));
    for _ in 0..=DEFAULT_STACK_RESERVE / PAGE_SIZE {
        assert!(emu.try_grow_stack(limit - 1));
        limit -= PAGE_SIZE;
        assert_eq!(
            emu.maps.read_qword(teb + TEB64::NT_TIB_STACK_LIMIT_OFFSET),
            Some(limit)
        );
        assert_eq!(emu.maps.read_qword(limit), Some(0));
    }
    let guard = emu.maps.query_memory(limit - PAGE_SIZE).state.unwrap();
    assert_ne!(guard.protection & PAGE_GUARD, 0);
    assert!(!emu.try_grow_stack(base - 1));
}
