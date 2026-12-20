//! Guest code for the x87 integer arithmetic, comparison, store and state instructions.

use crate::emu::Emu;
use crate::fpu::f80::F80;
use crate::maps::mem64::Permission;
use crate::{emu32, emu64};

const CODE: u64 = 0x400000;
const DATA: u64 = 0x500000;
const PI: u128 = 0x4000_c90f_daa2_2168_c235;
const ONE: u128 = 0x3fff_8000_0000_0000_0000;

/// Maps the code and a data page addressed by ECX, then runs `steps` instructions.
fn run(mut emu: Emu, code: &[u8], data: &[u8], steps: usize) -> Emu {
    emu.maps
        .create_map("x87_code", CODE, 0x1000, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    emu.maps
        .create_map("x87_data", DATA, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_bytes(CODE, code);
    emu.maps.write_bytes(DATA, data);
    emu.regs_mut().rcx = DATA;
    emu.set_pc(CODE);
    for step in 0..steps {
        assert!(emu.step(), "instruction {step}");
    }
    emu
}

fn extended(value: f64) -> F80 {
    let mut result = F80::new();
    result.set_f64(value);
    result
}

#[test]
fn integer_operands_combine_with_st0() {
    let code = [
        0xdb, 0x01, // fild dword [ecx]
        0xda, 0x01, // fiadd dword [ecx]
        0xde, 0x49, 4, // fimul word [ecx+4]
        0xda, 0x21, // fisub dword [ecx]
        0xda, 0x29, // fisubr dword [ecx]
        0xde, 0x71, 4, // fidiv word [ecx+4]
        0xda, 0x39, // fidivr dword [ecx]
    ];
    let data = [7, 0, 0, 0, 4, 0];
    for emu in [emu32(), emu64()] {
        let mut emu = run(emu, &code, &data, 5);
        assert_eq!(emu.fpu_mut().get_st_u80(0), extended(-42.0).get());
        assert!(emu.step());
        assert_eq!(emu.fpu_mut().get_st_u80(0), extended(-10.5).get());
        assert!(emu.step());
        let mut quotient = extended(7.0);
        quotient.divide(extended(-10.5), emu.fpu().get_ctrl());
        assert_eq!(emu.fpu_mut().get_st_u80(0), quotient.get());
        assert_eq!(emu.fpu().st.get_depth(), 1);
    }
}

#[test]
fn comparisons_set_flags_and_pop() {
    let code = [
        0xd9, 0xe8, // fld1
        0xd9, 0xee, // fldz
        0xdb, 0xf1, // fcomi st,st(1)
        0xdf, 0xe9, // fucomip st,st(1)
        0xd9, 0xe8, // fld1
        0xda, 0xe9, // fucompp
        0xdb, 0x01, // fild dword [ecx]
        0xda, 0x19, // ficomp dword [ecx]
        0xd9, 0xee, // fldz
        0xd9, 0xe8, // fld1
        0xde, 0xd9, // fcompp
        0xd9, 0xe8, // fld1
        0xda, 0x11, // ficom dword [ecx]
        0xd9, 0xe8, // fld1
        0xdd, 0xe9, // fucomp st(1)
    ];
    for emu in [emu32(), emu64()] {
        let mut emu = run(emu, &code, &[7, 0, 0, 0], 3);
        // Zero is below one.
        assert!(emu.flags().f_cf && !emu.flags().f_zf && !emu.flags().f_pf);
        emu.flags_mut().f_cf = false;
        assert!(emu.step());
        assert!(emu.flags().f_cf && !emu.flags().f_zf);
        assert_eq!(emu.fpu().st.get_depth(), 1);
        assert!(emu.step() && emu.step());
        assert!(emu.fpu().get_status_c3() && !emu.fpu().get_status_c0());
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert!(emu.step() && emu.step());
        assert!(emu.fpu().get_status_c3());
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert!(emu.step() && emu.step() && emu.step());
        // One is above zero: every condition bit is clear.
        assert!(!emu.fpu().get_status_c3() && !emu.fpu().get_status_c0());
        assert!(!emu.fpu().get_status_c2());
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert!(emu.step() && emu.step());
        assert!(emu.fpu().get_status_c0() && !emu.fpu().get_status_c3());
        assert_eq!(emu.fpu().st.get_depth(), 1);
        assert!(emu.step() && emu.step());
        assert!(emu.fpu().get_status_c3());
        assert_eq!(emu.fpu().st.get_depth(), 1);
    }
}

#[test]
fn truncating_and_decimal_stores() {
    let code = [
        0xd9, 0x01, // fld dword [ecx]
        0xdb, 0x49, 8, // fisttp dword [ecx+8]
        0xdf, 0x61, 16, // fbld tbyte [ecx+16]
        0xd9, 0xc0, // fld st(0)
        0xdf, 0x71, 32, // fbstp tbyte [ecx+32]
        0xd8, 0xc8, // fmul st,st(0)
        0xdf, 0x71, 48, // fbstp tbyte [ecx+48]
    ];
    let packed = [0x78, 0x56, 0x34, 0x12, 0x90, 0x78, 0x56, 0x34, 0x12, 0x80];
    let mut data = [0; 26];
    data[..4].copy_from_slice(&(-2.75f32).to_le_bytes());
    data[16..].copy_from_slice(&packed);
    for emu in [emu32(), emu64()] {
        let mut emu = run(emu, &code, &data, 2);
        // The default rounding to nearest would store -3.
        assert_eq!(emu.maps.read_dword(DATA + 8), Some((-2i32).cast_unsigned()));
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert!(emu.step() && emu.step() && emu.step());
        assert_eq!(emu.maps.read_bytes(DATA + 32, 10)[..], packed);
        assert!(emu.step() && emu.step());
        // The square has more than eighteen digits.
        assert_eq!(
            emu.maps.read_bytes(DATA + 48, 10)[..],
            [0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0xff]
        );
        assert_eq!(emu.fpu().st.get_depth(), 0);
    }
}

#[test]
fn state_and_environment_round_trip() {
    const STATE: u64 = DATA + 0x40;
    const ENVIRONMENT: u64 = DATA + 0x100;
    let code = [
        0xd9, 0xe8, // fld1
        0xd9, 0xeb, // fldpi
        0xdd, 0x71, 0x40, // fnsave [ecx+0x40]
        0xdd, 0x61, 0x40, // frstor [ecx+0x40]
        0xd9, 0xb1, 0, 1, 0, 0, // fnstenv [ecx+0x100]
        0xdd, 0xd8, // fstp st(0)
        0xdd, 0xd8, // fstp st(0)
        0xd9, 0xa1, 0, 1, 0, 0, // fldenv [ecx+0x100]
    ];
    for emu in [emu32(), emu64()] {
        let mut emu = run(emu, &code, &[], 3);
        // FNSAVE initializes the unit after storing 28 environment bytes and the registers.
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert_eq!(emu.fpu().get_ctrl(), 0x037f);
        assert_eq!(emu.maps.read_word(STATE + 4), Some(6 << 11));
        assert_eq!(emu.maps.read_word(STATE + 8), Some(0x0fff));
        assert_eq!(emu.maps.read_qword(STATE + 28), Some(PI as u64));
        assert_eq!(emu.maps.read_word(STATE + 36), Some((PI >> 64) as u16));
        assert_eq!(emu.maps.read_qword(STATE + 38), Some(ONE as u64));
        assert!(emu.step());
        assert_eq!(emu.fpu_mut().get_top(), 6);
        assert_eq!(emu.fpu().st.get_depth(), 2);
        assert_eq!(emu.fpu_mut().get_st_u80(0), PI);
        assert_eq!(emu.fpu_mut().get_st_u80(1), ONE);
        assert!(emu.step() && emu.step() && emu.step());
        assert_eq!(emu.fpu().st.get_depth(), 0);
        assert_eq!(emu.maps.read_word(ENVIRONMENT + 8), Some(0x0fff));
        assert!(emu.step());
        // FLDENV restores the stack top and tags. The registers kept their contents.
        assert_eq!(emu.fpu_mut().get_top(), 6);
        assert_eq!(emu.fpu().st.get_depth(), 2);
        assert_eq!(emu.fpu_mut().get_st_u80(0), PI);
        assert_eq!(emu.fpu_mut().get_st_u80(1), ONE);
    }
}
