use crate::emu::Emu;
use yaxpeax_arm::armv8::a64::Instruction;

use super::super::helpers::*;

pub fn execute(emu: &mut Emu, ins: &Instruction) -> bool {
    let is64 = operand_is_64(&ins.operands[0]);
    let src = read_operand_value(emu, &ins.operands[1]);
    let immr = read_operand_value(emu, &ins.operands[2]) as u32;
    let imms = read_operand_value(emu, &ins.operands[3]) as u32;
    let bits = if is64 { 64u32 } else { 32 };

    let (field, width) = if imms >= immr {
        (src >> immr, imms - immr + 1)
    } else {
        let shift = bits - immr;
        (src << shift, shift + imms + 1)
    };
    let shift = u64::BITS - width;
    let result = ((field << shift) as i64 >> shift) as u64;
    write_reg(emu, &ins.operands[0], result);
    true
}
