use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use iced_x86::{Code, Instruction, Register};

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));

    let original_sp = emu.sp();
    emu.set_sp(emu.stack_address(emu.regs().rbp));
    let (frame_reg, value) = match ins.code() {
        Code::Leavew => (Register::BP, emu.stack_pop16(true).map(u64::from)),
        Code::Leaved => (Register::EBP, emu.stack_pop32(true).map(u64::from)),
        Code::Leaveq => (Register::RBP, emu.stack_pop64(true)),
        _ => {
            emu.set_sp(original_sp);
            return false;
        }
    };
    let Some(value) = value else {
        emu.set_sp(original_sp);
        return false;
    };
    emu.regs_mut().set_reg(frame_reg, value);
    true
}
