use iced_x86::{Instruction, Register};

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    debug_assert_eq!(ins.op_count(), 2);
    debug_assert_eq!(ins.op_register(0), Register::ST0);
    match ins.op_register(1) {
        Register::ST0 => emu.fpu_mut().xchg_st(0),
        Register::ST1 => emu.fpu_mut().xchg_st(1),
        Register::ST2 => emu.fpu_mut().xchg_st(2),
        Register::ST3 => emu.fpu_mut().xchg_st(3),
        Register::ST4 => emu.fpu_mut().xchg_st(4),
        Register::ST5 => emu.fpu_mut().xchg_st(5),
        Register::ST6 => emu.fpu_mut().xchg_st(6),
        Register::ST7 => emu.fpu_mut().xchg_st(7),
        _ => {
            log::warn!("fxch: unexpected register {:?}", ins.op_register(1));
            return false;
        }
    }

    emu.sync_fpu_ip();
    true
}
