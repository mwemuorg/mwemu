use itertools::iproduct;
use serde_json::{from_value, to_value};
use tempfile::tempdir;

use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{MemoryError, PAGE_SIZE, PageState};
use crate::serialization::Serialization;
use crate::tests::helpers::{
    self, call_winapi, call_winapi_export, prepare_winapi, roundtrip_snapshot,
};
use crate::winapi::catalog::Kernel32;
use crate::winapi::common::memory;
use crate::winapi::common::nt_api::NtApi;
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::*;
use crate::windows::structures::{MemoryBasicInformation32, MemoryBasicInformation64, Structure};
use crate::{emu32, emu64};

const BASE: u64 = 0x3000_0000;
const OUTPUT: u64 = BASE + 0x10000;

fn prepare(is64: bool) -> Emu {
    let mut emu = if is64 { emu64() } else { emu32() };
    emu.cfg.console_enabled = false;
    if is64 {
        emu.init_stack64();
    } else {
        emu.init_stack32();
    }
    emu.maps
        .create_map("output", OUTPUT, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu
}

#[test]
fn reserve_commit_decommit_release_preserves_identity_and_resets_bytes() {
    for is64 in [false, true] {
        let mut emu = prepare(is64);
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualAlloc,
                &[
                    BASE,
                    3 * PAGE_SIZE,
                    MEM_RESERVE as u64,
                    PAGE_READWRITE as u64
                ]
            ),
            BASE
        );
        assert!(!emu.maps.write_byte(BASE, 1));
        assert!(!emu.maps.query_memory(BASE).state.unwrap().committed);
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualAlloc,
                &[
                    BASE + PAGE_SIZE + 3,
                    2,
                    MEM_COMMIT as u64,
                    PAGE_READWRITE as u64
                ]
            ),
            BASE + PAGE_SIZE
        );
        assert_eq!(emu.maps.read_dword(BASE + PAGE_SIZE), Some(0));
        assert!(emu.maps.write_dword(BASE + PAGE_SIZE, 0x12345678));
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualAlloc,
                &[
                    BASE + PAGE_SIZE,
                    PAGE_SIZE,
                    MEM_COMMIT as u64,
                    PAGE_READONLY as u64
                ]
            ),
            BASE + PAGE_SIZE
        );
        assert_eq!(emu.maps.read_dword(BASE + PAGE_SIZE), Some(0x12345678));
        assert!(!emu.maps.write_byte(BASE + PAGE_SIZE, 1));
        assert_eq!(
            emu.maps.query_memory(BASE + PAGE_SIZE).allocation_base,
            BASE
        );
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualFree,
                &[BASE + PAGE_SIZE, PAGE_SIZE, MEM_DECOMMIT as u64]
            ),
            1
        );
        assert_eq!(emu.maps.read_byte(BASE + PAGE_SIZE), None);
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualAlloc,
                &[
                    BASE + PAGE_SIZE,
                    PAGE_SIZE,
                    MEM_COMMIT as u64,
                    PAGE_READWRITE as u64
                ]
            ),
            BASE + PAGE_SIZE
        );
        assert_eq!(emu.maps.read_dword(BASE + PAGE_SIZE), Some(0));
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualFree,
                &[BASE + PAGE_SIZE, 0, MEM_RELEASE as u64]
            ),
            0
        );
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualFree,
                &[BASE, PAGE_SIZE, MEM_RELEASE as u64]
            ),
            0
        );
        assert_eq!(
            call_winapi(
                &mut emu,
                Kernel32::VirtualFree,
                &[BASE, 0, MEM_RELEASE as u64]
            ),
            1
        );
        assert!(!emu.maps.is_mapped(BASE));
        assert!(emu.maps.query_memory(BASE).state.is_none());
    }
}

#[test]
fn nt_allocate_rounds_pointer_outputs_and_cleans_x86_stack_on_error() {
    for (is64, valid) in iproduct!([false, true], [false, true]) {
        let mut emu = prepare(is64);
        emu.maps.write_qword(OUTPUT, 0xffff_ffff_0000_0000);
        emu.maps.write_qword(OUTPUT + 8, 0xffff_ffff_0000_0000);
        memory::write_pointer(&mut emu, OUTPUT, BASE + 0x123);
        memory::write_pointer(&mut emu, OUTPUT + 8, 0x1000);
        let result = call_winapi(
            &mut emu,
            NtApi::NtAllocateVirtualMemory.export(),
            &[
                u64::MAX,
                OUTPUT,
                0,
                OUTPUT + 8,
                if valid { 0x3000 } else { 0 },
                PAGE_READWRITE as u64,
            ],
        );
        assert_eq!(
            result,
            if valid {
                STATUS_SUCCESS
            } else {
                STATUS_INVALID_PARAMETER
            }
        );
        assert_eq!(
            memory::read_pointer(&emu, OUTPUT),
            Some(if valid { BASE } else { BASE + 0x123 })
        );
        assert_eq!(
            memory::read_pointer(&emu, OUTPUT + 8),
            Some(if valid { 2 * PAGE_SIZE } else { PAGE_SIZE })
        );
        if !is64 {
            assert_eq!(emu.maps.read_dword(OUTPUT + 4), Some(u32::MAX));
            assert_eq!(emu.maps.read_dword(OUTPUT + 12), Some(u32::MAX));
        }
    }
}

#[test]
fn query_reports_page_state_in_the_guest_layout() {
    for is64 in [false, true] {
        let mut emu = prepare(is64);
        emu.maps
            .reserve_private(
                BASE,
                3 * PAGE_SIZE,
                PAGE_READWRITE,
                Permission::READ_WRITE,
                false,
            )
            .unwrap();
        emu.maps
            .commit_memory(BASE + PAGE_SIZE, PAGE_SIZE, PAGE_READONLY, Permission::READ)
            .unwrap();
        let length = memory::query_size(&emu);
        for (offset, state, protection) in [
            (0, MEM_RESERVE, 0),
            (PAGE_SIZE, MEM_COMMIT, PAGE_READONLY),
            (2 * PAGE_SIZE, MEM_RESERVE, 0),
        ] {
            emu.maps.fill_range(OUTPUT, 0xcc, 64);
            assert_eq!(
                call_winapi(
                    &mut emu,
                    Kernel32::VirtualQuery,
                    &[BASE + offset + 7, OUTPUT, length]
                ),
                length
            );
            assert_eq!(memory::read_pointer(&emu, OUTPUT), Some(BASE + offset));
            assert_eq!(
                memory::read_pointer(&emu, OUTPUT + memory::pointer_size(&emu)),
                Some(BASE)
            );
            let (size_offset, state_offset) = if is64 { (24, 32) } else { (12, 16) };
            assert_eq!(
                memory::read_pointer(&emu, OUTPUT + size_offset),
                Some(PAGE_SIZE)
            );
            assert_eq!(emu.maps.read_dword(OUTPUT + state_offset), Some(state));
            assert_eq!(
                emu.maps.read_dword(OUTPUT + state_offset + 4),
                Some(protection)
            );
            assert_eq!(emu.maps.read_byte(OUTPUT + length), Some(0xcc));

            let (region_size, actual_state, protect, typ) = if is64 {
                let info = MemoryBasicInformation64::load(OUTPUT, &emu.maps).unwrap();
                assert_eq!(
                    (info.partition_id, info.reserved, info.reserved_tail),
                    (0, 0, 0)
                );
                (info.region_size, info.state, info.protect, info.typ)
            } else {
                let info = MemoryBasicInformation32::load(OUTPUT, &emu.maps).unwrap();
                (info.region_size as u64, info.state, info.protect, info.typ)
            };
            assert_eq!(
                (region_size, actual_state, protect, typ),
                (PAGE_SIZE, state, protection, MEM_PRIVATE)
            );
        }
    }
}

#[test]
fn private_reservations_charge_only_backed_pages_and_still_exclude_other_mappings() {
    const SIZE: u64 = 32 << 30;
    let mut emu = prepare(true);
    let initial = emu.maps.backing_bytes_used();
    emu.maps
        .set_guest_memory_limit(Some(initial + PAGE_SIZE))
        .unwrap();
    let base = 1u64 << 36;
    let last = base + SIZE - PAGE_SIZE;
    emu.maps
        .reserve_private(base, SIZE, PAGE_READWRITE, Permission::READ_WRITE, false)
        .unwrap();
    assert_eq!(emu.maps.backing_bytes_used(), initial);
    assert_eq!(
        emu.maps.query_memory(last).state,
        Some(PageState::reserved())
    );
    assert!(!emu.maps.is_range_free(last, PAGE_SIZE));
    assert!(emu.maps.read_byte(last).is_none());
    assert!(
        emu.maps
            .create_map("overlap", last, PAGE_SIZE, Permission::READ_WRITE)
            .is_err()
    );
    emu.maps
        .commit_memory(last, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
        .unwrap();
    assert_eq!(emu.maps.backing_bytes_used(), initial + PAGE_SIZE);
    assert_eq!(emu.maps.read_byte(last), Some(0));
    assert!(emu.maps.write_byte(last, 42));
    assert!(
        emu.maps
            .commit_memory(base, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
            .is_err()
    );
    assert!(emu.maps.guest_memory_limit_exceeded().is_some());
    assert_eq!(emu.maps.read_byte(last), Some(42));
    emu.maps.release_memory(base).unwrap();
    assert!(emu.maps.is_range_free(base, SIZE));
    assert_eq!(emu.maps.backing_bytes_used(), initial);
}

#[test]
fn protection_rejects_reserved_pages_and_cross_allocation_ranges_atomically() {
    let mut emu = prepare(false);
    emu.maps
        .reserve_private(
            BASE,
            2 * PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
            false,
        )
        .unwrap();
    emu.maps
        .commit_memory(BASE, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .reserve_private(
            BASE + 2 * PAGE_SIZE,
            PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
            true,
        )
        .unwrap();
    assert_eq!(
        emu.maps
            .protect_memory(BASE, 2 * PAGE_SIZE, PAGE_READONLY, Permission::READ),
        Err(MemoryError::NotCommitted)
    );
    assert_eq!(
        emu.maps
            .protect_memory(BASE, 3 * PAGE_SIZE, PAGE_READONLY, Permission::READ),
        Err(MemoryError::Conflict)
    );
    assert!(emu.maps.write_byte(BASE, 1));
    assert!(emu.maps.write_byte(BASE + 2 * PAGE_SIZE, 1));
}

#[test]
fn map_overlap_and_oversized_requests_leave_existing_memory_intact() {
    let mut emu = prepare(false);
    emu.maps
        .create_map("existing", BASE, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    for (base, size) in [
        (BASE - PAGE_SIZE, 2 * PAGE_SIZE),
        (BASE - 1, 2),
        (BASE, PAGE_SIZE),
        (u64::MAX - 1, 4),
    ] {
        assert!(
            emu.maps
                .create_map("overlap", base, size, Permission::READ_WRITE)
                .is_err()
        );
    }
    assert!(emu.maps.alloc(emu.maps.max_alloc_size + 1).is_none());
    assert_eq!(emu.maps.get_mem("existing").size(), PAGE_SIZE as usize);
}

#[test]
fn native_snapshot_retains_reserved_pages_and_allocation_identity() {
    let mut emu = prepare(false);
    emu.maps
        .reserve_private(
            BASE,
            3 * PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
            false,
        )
        .unwrap();
    emu.maps
        .commit_memory(
            BASE + PAGE_SIZE,
            PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
        )
        .unwrap();
    emu.maps.write_dword(BASE + PAGE_SIZE, 0x12345678);
    let mut restored = roundtrip_snapshot(&emu);
    assert!(!restored.maps.query_memory(BASE).state.unwrap().committed);
    assert_eq!(
        restored.maps.query_memory(BASE + PAGE_SIZE).allocation_base,
        BASE
    );
    assert_eq!(restored.maps.read_dword(BASE + PAGE_SIZE), Some(0x12345678));
    assert!(restored.maps.release_memory(BASE).is_ok());
    assert!(!restored.maps.is_mapped(BASE + PAGE_SIZE));
}

#[test]
fn top_down_search_uses_complete_free_ranges() {
    let mut emu = prepare(false);
    emu.maps
        .create_map("last", BASE + 0x3000, 0x1000, Permission::READ_WRITE)
        .unwrap();
    assert_eq!(
        emu.maps
            .find_free_range_top_down(0x2000, 0x1000, BASE, BASE + 0x5000),
        Some(BASE + 0x1000)
    );
    assert_eq!(
        emu.maps
            .find_free_range_top_down(0x4000, 0x1000, BASE, BASE + 0x5000),
        None
    );
    let (high, _) = memory::allocate(
        &mut emu,
        0,
        0x2000,
        MEM_RESERVE | MEM_COMMIT | 0x100000,
        PAGE_READWRITE,
    )
    .unwrap();
    let (low, _) = memory::allocate(
        &mut emu,
        0,
        0x2000,
        MEM_RESERVE | MEM_COMMIT,
        PAGE_READWRITE,
    )
    .unwrap();
    assert!(high > low);
}

#[test]
fn minidump_restores_reservation_boundaries_and_page_state() {
    let mut emu = emu32();
    emu.maps
        .reserve_private(
            BASE,
            3 * PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
            false,
        )
        .unwrap();
    emu.maps
        .commit_memory(
            BASE + PAGE_SIZE,
            PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
        )
        .unwrap();
    emu.maps.write_dword(BASE + PAGE_SIZE, 0x12345678);
    let dir = tempdir().unwrap();
    let path = dir.path().join("state.mdmp");
    Serialization::dump_to_minidump(&emu, path.to_str().unwrap()).unwrap();
    let mut restored =
        Serialization::load_from_minidump(path.to_str().unwrap()).expect("restore test snapshot");

    assert_eq!(
        restored.maps.allocation_at(BASE).unwrap().size,
        3 * PAGE_SIZE
    );
    assert!(!restored.maps.query_memory(BASE).state.unwrap().committed);
    assert_eq!(
        restored.maps.query_memory(BASE + PAGE_SIZE).allocation_base,
        BASE
    );
    assert_eq!(restored.maps.read_dword(BASE + PAGE_SIZE), Some(0x12345678));
    assert_eq!(restored.maps.read_byte(BASE + 2 * PAGE_SIZE), None);
    restored
        .maps
        .commit_memory(
            BASE + 2 * PAGE_SIZE,
            PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
        )
        .unwrap();
    assert_eq!(restored.maps.read_byte(BASE + 2 * PAGE_SIZE), Some(0));
    restored.maps.release_memory(BASE).unwrap();
    assert!(!restored.maps.is_mapped(BASE + PAGE_SIZE));
}

#[test]
fn missing_allocation_page_state_remains_reserved() {
    let mut emu = prepare(false);
    emu.maps
        .reserve_private(
            BASE,
            PAGE_SIZE,
            PAGE_READWRITE,
            Permission::READ_WRITE,
            false,
        )
        .unwrap();
    let mut saved = to_value(emu.maps.allocation_at(BASE).unwrap()).unwrap();
    saved["states"].as_object_mut().unwrap().clear();
    emu.maps.register_allocation(from_value(saved).unwrap());

    assert_eq!(
        emu.maps.query_memory(BASE).state,
        Some(PageState::reserved())
    );
    assert_eq!(
        emu.maps
            .protect_memory(BASE, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE),
        Err(MemoryError::NotCommitted)
    );
    assert!(!emu.maps.write_byte(BASE, 1));
    assert_eq!(emu.maps.read_byte(BASE), None);

    emu.maps
        .commit_memory(BASE, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
        .unwrap();
    assert_eq!(emu.maps.read_byte(BASE), Some(0));
}

#[test]
fn virtual_alloc_32() {
    helpers::setup();
    let mut emu = emu32();

    let base = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0,
            PAGE_SIZE,
            (MEM_COMMIT | MEM_RESERVE) as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert!(base != 0, "VirtualAlloc 32-bit failed");

    // Verify memory and write
    emu.maps.write_dword(base, 0x11223344);
    let val = emu.maps.read_dword(base).unwrap();
    assert_eq!(val, 0x11223344);
}

#[test]
fn virtual_alloc() {
    helpers::setup();
    let mut emu = emu64();

    let base = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0,
            PAGE_SIZE,
            (MEM_COMMIT | MEM_RESERVE) as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert!(base != 0, "VirtualAlloc failed");

    // Verify memory access
    emu.maps.write_dword(base, 0xDEADBEEF);
    let val = emu.maps.read_dword(base).unwrap();
    assert_eq!(val, 0xDEADBEEF);
}

#[test]
fn nt_free_virtual_memory_64() {
    helpers::setup();
    let mut emu = emu64();

    let base = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0,
            PAGE_SIZE,
            (MEM_COMMIT | MEM_RESERVE) as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert_ne!(base, 0);
    assert!(emu.maps.is_mapped(base));

    let base_ptr = 0x200000u64;
    emu.maps
        .create_map("ntfree_io", base_ptr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_qword(base_ptr, base);
    emu.maps.write_qword(base_ptr + 8, 0);

    let status = helpers::call_winapi(
        &mut emu,
        NtApi::NtFreeVirtualMemory.export(),
        &[
            NT_CURRENT_PROCESS,
            base_ptr,
            base_ptr + 8,
            MEM_RELEASE as u64,
        ],
    );
    assert_eq!(
        status, STATUS_SUCCESS,
        "NtFreeVirtualMemory must return STATUS_SUCCESS"
    );
    assert!(!emu.maps.is_mapped(base));
}

#[test]
fn nt_free_virtual_memory() {
    helpers::setup();
    let mut emu = emu64();

    // First allocate some virtual memory
    let base = helpers::call_winapi(
        &mut emu,
        Kernel32::VirtualAlloc,
        &[
            0,
            PAGE_SIZE,
            (MEM_COMMIT | MEM_RESERVE) as u64,
            PAGE_EXECUTE_READWRITE as u64,
        ],
    );
    assert_ne!(base, 0);
    assert!(emu.maps.is_mapped(base));

    let base_ptr_addr = 0x100000u64;
    emu.maps
        .create_map("freevm", base_ptr_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_qword(base_ptr_addr, base);
    emu.maps.write_qword(base_ptr_addr + 8, 0);

    let status = helpers::call_winapi(
        &mut emu,
        NtApi::NtFreeVirtualMemory.export(),
        &[
            NT_CURRENT_PROCESS,
            base_ptr_addr,
            base_ptr_addr + 8,
            MEM_RELEASE as u64,
        ],
    );
    assert_eq!(
        status, STATUS_SUCCESS,
        "NtFreeVirtualMemory should return STATUS_SUCCESS"
    );
    assert!(!emu.maps.is_mapped(base));
}

#[test]
fn memory_calls_honor_process_handle_lifetime_and_granted_access() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let pid = call_winapi_export(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        let op = call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "OpenProcess",
            &[PROCESS_VM_OPERATION as u64, 0, pid],
        );
        let query = call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "OpenProcess",
            &[PROCESS_QUERY_INFORMATION as u64, 0, pid],
        );
        let flags = (MEM_RESERVE | MEM_COMMIT) as u64;
        assert_eq!(
            call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "VirtualAllocEx",
                &[query, 0, 4096, flags, PAGE_READWRITE as u64]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        let address = call_winapi_export(
            &mut emu,
            "kernelbase.dll",
            "VirtualAllocEx",
            &[op, 0, 4096, flags, PAGE_READWRITE as u64],
        );
        assert_ne!(address, 0);
        assert_ne!(
            call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "VirtualQueryEx",
                &[query, address, data, 128]
            ),
            0
        );
        assert_eq!(
            call_winapi_export(
                &mut emu,
                "ntdll.dll",
                "NtReadVirtualMemory",
                &[query, address, data, 4, 0]
            ),
            STATUS_ACCESS_DENIED
        );
        assert_eq!(
            call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "VirtualFreeEx",
                &[op, address, 0, MEM_RELEASE as u64]
            ),
            1
        );
        assert_eq!(
            call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[op]),
            1
        );
        assert_eq!(
            call_winapi_export(
                &mut emu,
                "kernelbase.dll",
                "VirtualAllocEx",
                &[op, 0, 4096, flags, PAGE_READWRITE as u64]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}
