//! Operand selection and results shared by the x87 comparison instructions.

use std::cmp::Ordering;

use iced_x86::{Instruction, OpKind};

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::fpu::FPU_INVALID_OPERATION;

/// Compares ST(0) with the last operand, or with ST(1) when the form has none.
/// The inner `None` is the unordered result of a NaN.
fn relation(emu: &mut Emu, ins: &Instruction) -> Option<Option<Ordering>> {
    let other = match ins.op_count() {
        0 => emu.fpu_mut().get_st_f80_copy(1),
        count if ins.op_kind(count - 1) == OpKind::Register => {
            let index = emu.fpu().reg_to_id(ins.op_register(count - 1));
            emu.fpu_mut().get_st_f80_copy(index)
        }
        _ => emu.x87_memory_operand(ins)?,
    };
    Some(emu.fpu_mut().get_st_f80_copy(0).numeric_cmp(other))
}

fn finish(emu: &mut Emu, unordered: bool, signals: bool, pops: usize) -> bool {
    let fpu = emu.fpu_mut();
    if unordered && signals {
        fpu.status |= FPU_INVALID_OPERATION;
    }
    for _ in 0..pops {
        fpu.pop_f64();
    }
    emu.sync_fpu_ip();
    true
}

/// Reports the relation in C0, C2 and C3. `signals` selects the ordered forms,
/// which raise invalid operation for a NaN.
pub(super) fn status(emu: &mut Emu, ins: &Instruction, signals: bool, pops: usize) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let Some(relation) = relation(emu, ins) else {
        return false;
    };
    let fpu = emu.fpu_mut();
    fpu.set_status_c0(matches!(relation, None | Some(Ordering::Less)));
    fpu.set_status_c1(false);
    fpu.set_status_c2(relation.is_none());
    fpu.set_status_c3(matches!(relation, None | Some(Ordering::Equal)));
    finish(emu, relation.is_none(), signals, pops)
}

/// Reports the relation in CF, PF and ZF, as FCOMI and FUCOMI do.
pub(super) fn eflags(emu: &mut Emu, ins: &Instruction, signals: bool, pops: usize) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let Some(relation) = relation(emu, ins) else {
        return false;
    };
    let flags = emu.flags_mut();
    flags.f_cf = matches!(relation, None | Some(Ordering::Less));
    flags.f_pf = relation.is_none();
    flags.f_zf = matches!(relation, None | Some(Ordering::Equal));
    flags.f_of = false;
    flags.f_sf = false;
    flags.f_af = false;
    finish(emu, relation.is_none(), signals, pops)
}
