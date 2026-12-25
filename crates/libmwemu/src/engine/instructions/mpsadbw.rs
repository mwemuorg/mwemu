use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));

    let dest = try_operand!(emu.get_operand_xmm_value_128(ins, 0, true));
    let src = try_operand!(emu.get_operand_xmm_value_128(ins, 1, true));
    let imm = try_operand!(emu.get_operand_value(ins, 2, true)) as u8;
    emu.set_operand_xmm_value_128(ins, 0, sums(dest, src, imm))
}

pub(super) fn sums(left: u128, right: u128, control: u8) -> u128 {
    let sliding = left.to_le_bytes();
    let fixed = right.to_le_bytes();
    let start = usize::from((control >> 2) & 1) * 4;
    let block = usize::from(control & 3) * 4;
    let mut result = 0;
    for i in 0..8 {
        let mut sum = 0u16;
        for j in 0..4 {
            sum += sliding[start + i + j].abs_diff(fixed[block + j]) as u16;
        }
        result |= (sum as u128) << (16 * i);
    }
    result
}
