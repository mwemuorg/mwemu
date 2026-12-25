use crate::emu32;
use crate::tests::helpers;
use crate::winapi::catalog::Kernel32;
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::NT_CURRENT_PROCESS;

#[test]
pub fn allocator32_test() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.maps.clear();
    emu.init_win32(false, false).unwrap();

    // "peb" is always created by init_peb — no DLL download needed.
    assert!(emu.maps.exists_mapname("peb"));
    assert!(emu.maps.get_map_by_name("peb").is_some());
    assert!(!emu.maps.exists_mapname("notexist"));
    assert!(emu.maps.get_map_by_name("notexist").is_none());

    for _ in 0..700 {
        assert!(emu.maps.alloc(1024).is_some());
        assert!(emu.maps.lib32_alloc(1024).is_some());
    }

    assert!(emu.maps.mem_test());

    // VirtualAlloc(addr, sz, flAllocationType, flProtect)
    let p = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[0, 1024, MEM_RESERVE as u64, PAGE_EXECUTE_READWRITE as u64],
    );
    assert_ne!(p, 0);
    assert!(!emu.maps.query_memory(p).state.unwrap().committed);
    assert!(!emu.maps.is_mapped(p));

    helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0x30000000,
            1024,
            (MEM_RESERVE | MEM_COMMIT) as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );

    let committed = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0x30000000,
            1024,
            MEM_COMMIT as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert_eq!(committed, 0x30000000);

    assert!(emu.maps.is_allocated(0x30000000));
    assert!(emu.maps.mem_test());
}

#[test]
fn virtual_alloc_zero_size_32() {
    helpers::setup();
    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.maps.clear();
    emu.init_win32(false, false).unwrap();

    let r = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[0, 0, MEM_COMMIT as u64, PAGE_EXECUTE_READWRITE as u64],
    );
    assert_eq!(r, 0);
    assert_eq!(
        helpers::call_winapi(&mut emu, Kernel32::GetLastError, &[]),
        ERROR_INVALID_PARAMETER
    );

    let r = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAllocEx,
        &[
            NT_CURRENT_PROCESS,
            0,
            0,
            MEM_COMMIT as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert_eq!(r, 0);
    assert_eq!(
        helpers::call_winapi(&mut emu, Kernel32::GetLastError, &[]),
        ERROR_INVALID_PARAMETER
    );

    let r = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAllocExNuma,
        &[
            NT_CURRENT_PROCESS,
            0,
            0,
            MEM_COMMIT as u64,
            PAGE_EXECUTE_READWRITE as u64,
            0,
        ],
    );
    assert_eq!(r, 0);
    assert_eq!(
        helpers::call_winapi(&mut emu, Kernel32::GetLastError, &[]),
        ERROR_INVALID_PARAMETER
    );
}

#[test]
fn virtual_alloc_commit_unmapped_32() {
    helpers::setup();
    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.maps.clear();
    emu.init_win32(false, false).unwrap();

    // MEM_COMMIT at a fresh, never-mapped fixed address must fail.
    let r = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0x40000000,
            0x1000,
            MEM_COMMIT as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert_eq!(r, 0);
    assert_eq!(
        helpers::call_winapi(&mut emu, Kernel32::GetLastError, &[]),
        ERROR_INVALID_PARAMETER
    );
}
