//! Operand selection shared by FADD, FSUB, FMUL, FDIV and their reversed and popping forms.

use iced_x86::{Instruction, OpKind};

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::fpu::f80::F80;

/// Rounds `destination op source` into the destination with the control word.
pub(super) type Operation = fn(&mut F80, F80, u16);

/// The destination is the first register operand, or ST(0) for a memory source.
/// A reversed form computes `source op destination`.
pub(super) fn execute(
    emu: &mut Emu,
    ins: &Instruction,
    operation: Operation,
    reversed: bool,
    pop: bool,
) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let (destination, source) = if ins.op_count() == 2 {
        let destination = emu.fpu().reg_to_id(ins.op_register(0));
        let source = emu.fpu().reg_to_id(ins.op_register(1));
        (destination, emu.fpu_mut().get_st_f80_copy(source))
    } else if ins.op_count() == 1 && ins.op_kind(0) == OpKind::Memory {
        (0, try_operand!(emu.x87_memory_operand(ins)))
    } else {
        log::warn!("{:?}: unexpected operands", ins.mnemonic());
        return false;
    };
    let fpu = emu.fpu_mut();
    let target = fpu.get_st_f80_copy(destination);
    let (mut value, operand) = if reversed {
        (source, target)
    } else {
        (target, source)
    };
    operation(&mut value, operand, fpu.get_ctrl());
    fpu.set_st_u80(destination, value.get());
    if pop {
        fpu.pop_f64();
    }
    emu.sync_fpu_ip();
    true
}
