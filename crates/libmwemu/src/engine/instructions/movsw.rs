use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::{StringRegisters, advance_index};
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.rep.unwrap_or(0) == 0 || emu.cfg.verbose >= 3 {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
    }
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_word(source) else {
        log::trace!("movsw: cannot read {source:#x}");
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let value = emu.call_memory_write_hook(destination, u16::BITS, source_value.into()) as u16;
    if !emu.maps.write_word(destination, value) {
        log::trace!("movsw: cannot write {destination:#x}");
        return false;
    }
    advance_index(emu, regs.source, size_of::<u16>() as u64);
    advance_index(emu, regs.destination, size_of::<u16>() as u64);
    true
}
