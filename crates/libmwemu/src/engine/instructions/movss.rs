use iced_x86::Instruction;

use crate::color;
use crate::emu::{Emu, decoded_instruction::DecodedInstruction};
use crate::engine::instructions::simd;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
    simd::move_scalar_float(emu, ins, u32::BITS)
}
