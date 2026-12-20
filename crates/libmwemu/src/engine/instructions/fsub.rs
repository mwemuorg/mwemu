use iced_x86::Instruction;

use super::x87_arithmetic;
use crate::emu::Emu;
use crate::fpu::f80::F80;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    x87_arithmetic::execute(emu, ins, F80::difference, false, false)
}
