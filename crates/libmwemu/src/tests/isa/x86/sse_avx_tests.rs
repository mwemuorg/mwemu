use crate::arch::OperatingSystem;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::{emu32, emu64};

const DATA: u64 = 0x3000_0000;
const VECTOR_SIZE: u64 = size_of::<u128>() as u64;

fn add_lanes(instruction: &[u8], left: [u32; 4], right: [u32; 4], expected: [u32; 4]) {
    const LOAD_LEFT: &[u8] = &[0xf3, 0x0f, 0x6f, 0x00]; // movdqu xmm0, [eax/rax]
    const LOAD_RIGHT: &[u8] = &[0xf3, 0x0f, 0x6f, 0x0b]; // movdqu xmm1, [ebx/rbx]
    let code = [LOAD_LEFT, LOAD_RIGHT, instruction].concat();
    let pack = |lanes: [u32; 4]| {
        lanes
            .into_iter()
            .rev()
            .fold(0u128, |bits, lane| (bits << u32::BITS) | lane as u128)
    };
    for mut emu in [emu32(), emu64()] {
        emu.set_os(OperatingSystem::Linux);
        emu.load_code_bytes(&code).unwrap();
        emu.maps
            .create_map("vectors", DATA, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let first = DATA + 1; // Both loads must accept unaligned addresses.
        let second = first + VECTOR_SIZE;
        assert!(emu.maps.write_bytes(first, &pack(left).to_le_bytes()));
        assert!(emu.maps.write_bytes(second, &pack(right).to_le_bytes()));
        emu.regs_mut().rax = first;
        emu.regs_mut().rbx = second;
        assert!(emu.step());
        assert_eq!(emu.regs().xmm0, pack(left));
        assert!(emu.step());
        assert_eq!(emu.regs().xmm1, pack(right));
        assert!(emu.step());
        assert_eq!(emu.regs().xmm0, pack(expected));
        assert_eq!(emu.regs().xmm1, pack(right));
    }
}

#[test]
fn movdqu_and_addps_preserve_lane_order() {
    const ADDPS: &[u8] = &[0x0f, 0x58, 0xc1]; // addps xmm0, xmm1
    add_lanes(
        ADDPS,
        [1.0, 2.0, 3.0, 4.0].map(f32::to_bits),
        [0.5; 4].map(f32::to_bits),
        [1.5, 2.5, 3.5, 4.5].map(f32::to_bits),
    );
}

#[test]
fn movdqu_and_paddd_wrap_only_the_overflowing_lane() {
    const PADDD: &[u8] = &[0x66, 0x0f, 0xfe, 0xc1]; // paddd xmm0, xmm1
    add_lanes(PADDD, [10, u32::MAX, 30, 40], [1, 2, 3, 4], [11, 1, 33, 44]);
}
