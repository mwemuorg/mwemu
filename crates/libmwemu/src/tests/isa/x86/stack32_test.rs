use iced_x86::{Decoder, DecoderOptions};

use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
#[cfg(feature = "asset-tests")]
use crate::tests::helpers;
use crate::windows::constants::memory::PAGE_GUARD;
use crate::windows::structures::TEB;
use crate::{emu32, emu64};

#[cfg(feature = "asset-tests")]
#[test]
// stack32 tests
pub fn stack32_test() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.init_win32(false, false).unwrap();

    let stack_check = emu.maps.get_map_by_name("stack");
    assert!(stack_check.is_some());
    let stack = stack_check.unwrap();
    let base = stack.get_base();

    assert!(emu.regs().get_esp() < emu.regs().get_ebp());
    assert!(emu.regs().get_esp() > stack.get_base());
    assert!(emu.regs().get_esp() < stack.get_bottom());
    assert!(emu.regs().get_ebp() > stack.get_base());
    assert!(emu.regs().get_ebp() < stack.get_bottom());
    assert!(stack.inside(emu.regs().get_esp()));
    assert!(stack.inside(emu.regs().get_ebp()));

    for i in 0..5000 {
        emu.stack_push32(i as u32);
    }
    emu.stack_pop32(false);

    assert!(emu.regs().get_esp() > base);
}

#[test]
fn initial_test_stack_alignment_32bit_bare_metal() {
    let mut emu = emu32();
    emu.init_cpu();

    assert_eq!(
        emu.regs().get_esp() % 4,
        0,
        "in 32bits stack has to be aligned to 4 bytes"
    );
}

#[test]
fn pe_stack32_moves_the_guard_within_the_image_reserve() {
    let mut emu = emu32();
    let teb = 0x10000;
    emu.maps
        .create_map("teb", teb, TEB::map_size() as u64, Permission::READ_WRITE)
        .unwrap();
    let reserve = 2 * 0x10000;
    let commit = 2 * PAGE_SIZE;
    emu.maps.max_alloc_size = commit;
    emu.init_pe_stack32(reserve, commit).unwrap();
    let bottom = emu.cfg.stack_addr;
    let top = bottom + reserve;
    let limit = top - commit;
    assert_eq!(
        emu.maps.read_dword(teb + TEB::NT_TIB_STACK_BASE_OFFSET),
        Some(top as u32)
    );
    assert_eq!(
        emu.maps.read_dword(teb + TEB::DEALLOCATION_STACK_OFFSET),
        Some(bottom as u32)
    );
    assert_eq!(
        emu.maps.read_dword(teb + TEB::NT_TIB_STACK_LIMIT_OFFSET),
        Some(limit as u32)
    );
    assert!(emu.maps.read_byte(limit - 1).is_none());
    assert!(!emu.maps.is_mapped(bottom));
    assert!(!emu.maps.is_range_free(bottom, PAGE_SIZE));
    assert!(!emu.try_grow_stack(limit - 2 * PAGE_SIZE));
    emu.regs_mut().set_esp(limit);
    assert!(emu.stack_push32(0x1234));
    assert_eq!(emu.maps.read_dword(limit - 4), Some(0x1234));
    let new_limit = limit - PAGE_SIZE;
    assert_eq!(
        emu.maps.read_dword(teb + TEB::NT_TIB_STACK_LIMIT_OFFSET),
        Some(new_limit as u32)
    );
    assert_eq!(
        emu.maps
            .allocation_at(bottom)
            .unwrap()
            .state(new_limit - 1)
            .protection
            & PAGE_GUARD,
        PAGE_GUARD
    );
    // The second guard belongs to a separate backing map.
    emu.regs_mut().set_esp(new_limit);
    assert!(emu.stack_push16(0xabcd));
    assert_eq!(emu.maps.read_word(new_limit - 2), Some(0xabcd));
    let new_limit = new_limit - PAGE_SIZE;
    assert_eq!(
        emu.maps.read_dword(teb + TEB::NT_TIB_STACK_LIMIT_OFFSET),
        Some(new_limit as u32)
    );
    for index in (1..(new_limit - bottom) / PAGE_SIZE).rev() {
        assert!(emu.try_grow_stack(bottom + index * PAGE_SIZE));
    }
    emu.regs_mut().set_esp(bottom + PAGE_SIZE);
    assert!(!emu.stack_push32(123));
    assert_eq!(emu.regs().get_esp(), bottom + PAGE_SIZE);
    assert!(!emu.try_grow_stack(bottom - 1));
}

#[test]
fn failed_push_preserves_sp_and_read_only_memory() {
    for bits in [16, 32, 64] {
        let mut emu = if bits == 64 { emu64() } else { emu32() };
        let base = 0x10000;
        let sp = base + PAGE_SIZE;
        emu.maps
            .create_map("read_only", base, PAGE_SIZE, Permission::READ)
            .unwrap();
        emu.set_sp(sp);
        let pushed = match bits {
            16 => emu.stack_push16(1),
            32 => emu.stack_push32(1),
            _ => emu.stack_push64(1),
        };
        assert!(!pushed);
        assert_eq!(emu.sp(), sp);
        assert_eq!(emu.maps.read_qword(sp - 8), Some(0));
    }
}

#[test]
fn scalar_store_retries_the_guard_and_traces_the_previous_value_once() {
    let mut emu = emu32();
    let teb = 0x10000;
    let reserve = 0x10000;
    emu.maps
        .create_map("teb", teb, TEB::map_size() as u64, Permission::READ_WRITE)
        .unwrap();
    emu.init_pe_stack32(reserve, PAGE_SIZE).unwrap();
    let limit = emu.cfg.stack_addr + reserve - PAGE_SIZE;
    let target = limit - size_of::<u32>() as u64;
    emu.regs_mut().set_esp(limit);
    emu.cfg.trace_mem = true;
    // mov [esp-4], eax
    let store = Decoder::new(32, &[0x89, 0x44, 0x24, 0xfc], DecoderOptions::NONE).decode();
    for (old, new) in [(0, 17), (17, 91)] {
        assert!(emu.set_operand_value(&store, 0, new));
        assert_eq!(emu.maps.read_dword(target), Some(new as u32));
        assert_eq!(emu.memory_operations.len(), 1);
        let event = emu.memory_operations.pop().unwrap();
        assert_eq!(event.address, target);
        assert_eq!((event.old_value, event.new_value), (old, new));
        assert_eq!(
            emu.maps.read_dword(teb + TEB::NT_TIB_STACK_LIMIT_OFFSET),
            Some((limit - PAGE_SIZE) as u32)
        );
    }
}
