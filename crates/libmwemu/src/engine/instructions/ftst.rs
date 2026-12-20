use std::cmp::Ordering;

use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::fpu::f80::F80;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let fpu = emu.fpu_mut();
    let relation = fpu.get_st_f80_copy(0).numeric_cmp(F80::new());
    fpu.set_status_c0(matches!(relation, None | Some(Ordering::Less)));
    fpu.set_status_c1(false);
    fpu.set_status_c2(relation.is_none());
    fpu.set_status_c3(matches!(relation, None | Some(Ordering::Equal)));
    emu.sync_fpu_ip();
    true
}
