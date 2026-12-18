use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::instructions::{aes, avx};

pub fn execute(emu: &mut Emu, ins: &Instruction, _s: usize, _r: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    avx::binop(emu, ins, |a, b| {
        avx::lanes(a, b, 8, |x, y| aes::gmul(x as u8, y as u8) as u128)
    })
}
