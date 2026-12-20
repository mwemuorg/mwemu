use iced_x86::Instruction;

use super::x87_compare;
use crate::emu::Emu;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    x87_compare::status(emu, ins, false, 2)
}
