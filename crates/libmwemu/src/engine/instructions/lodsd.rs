use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::{StringRegisters, advance_index};
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Cyan"), &DecodedInstruction::X86(*ins));
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_dword(source) else {
        log::trace!("lodsd: cannot read {source:#x}");
        return false;
    };
    emu.regs_mut().set_eax(source_value as u64);
    advance_index(emu, regs.source, size_of::<u32>() as u64);
    true
}
