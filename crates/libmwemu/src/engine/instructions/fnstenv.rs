use iced_x86::Instruction;

use crate::color;
use crate::emu::{Emu, decoded_instruction::DecodedInstruction};

const SHORT_ENV_SIZE: usize = 14;
const EXCEPTION_MASKS: u16 = (1 << 6) - 1;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let Some(addr) = emu.get_operand_value(ins, 0, false) else {
        return false;
    };
    // FNSTENV uses the 14/28-byte protected-mode format even in 64-bit mode.
    let short = ins.memory_size().size() == SHORT_ENV_SIZE;
    let mut bytes = emu.fpu().environment(short);
    if !emu.write_instruction_bytes(addr, &mut bytes) {
        return false;
    }
    let control = emu.fpu().get_ctrl();
    emu.fpu_mut().set_ctrl(control | EXCEPTION_MASKS);
    true
}
