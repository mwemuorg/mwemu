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
    let Some(source_value) = emu.maps.read_byte(source) else {
        log::trace!("movsb: cannot read {source:#x}");
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let value = emu.call_memory_write_hook(destination, u8::BITS, source_value.into()) as u8;
    if !emu.maps.write_byte(destination, value) {
        log::trace!("movsb: cannot write {destination:#x}");
        return false;
    }
    advance_index(emu, regs.source, size_of::<u8>() as u64);
    advance_index(emu, regs.destination, size_of::<u8>() as u64);
    true
}
