use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let st0 = emu.fpu_mut().get_st_f80_copy(0);
    if st0.get_sign() && !st0.is_zero() && emu.cfg.verbose >= 1 {
        log::trace!("/!\\ sqrt of negative float");
    }
    emu.fpu_mut().fsqrt();
    emu.sync_fpu_ip();
    true
}
