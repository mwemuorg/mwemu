use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    if !emu.x87_store_integer(ins, false) {
        return false;
    }
    emu.fpu_mut().pop_f64();
    emu.sync_fpu_ip();
    true
}
