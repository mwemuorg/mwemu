use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::{StringRegisters, advance_index, read_fault};
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Cyan"), &DecodedInstruction::X86(*ins));
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_qword(source) else {
        read_fault::<u64>(emu, source);
        return false;
    };
    emu.regs_mut().rax = source_value;
    advance_index(emu, regs.source, size_of::<u64>() as u64);
    true
}
