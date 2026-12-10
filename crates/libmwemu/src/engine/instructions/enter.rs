use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::logic::read_sized;
use iced_x86::{Code, Instruction, Register};

const NESTING_LEVEL_MASK: u8 = 0x1f;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));

    let frame_reg = match ins.code() {
        Code::Enterw_imm16_imm8 => Register::BP,
        Code::Enterd_imm16_imm8 => Register::EBP,
        Code::Enterq_imm16_imm8 => Register::RBP,
        _ => return false,
    };
    let slot = frame_reg.size() as u64;
    let bits = slot as u32 * u8::BITS;
    let level = ins.immediate8_2nd() & NESTING_LEVEL_MASK;
    let original_sp = emu.sp();
    let mut outer = emu.regs().rbp;
    if !emu.push_instruction(outer, bits) {
        return false;
    }
    let frame = emu.sp();
    if level != 0 {
        for _ in 1..level {
            outer = emu.stack_address(outer.wrapping_sub(slot));
            let Some(value) = read_sized(emu, outer, bits) else {
                emu.set_sp(original_sp);
                return false;
            };
            if !emu.push_instruction(value, bits) {
                emu.set_sp(original_sp);
                return false;
            }
        }
        if !emu.push_instruction(frame, bits) {
            emu.set_sp(original_sp);
            return false;
        }
    }
    emu.regs_mut().set_reg(frame_reg, frame);
    let sp = emu.stack_address(emu.sp().wrapping_sub(ins.immediate16() as u64));
    emu.set_sp(sp);
    true
}
