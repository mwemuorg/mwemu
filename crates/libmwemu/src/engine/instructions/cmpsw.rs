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
        log::trace!("cmpsw: cannot read {source:#x}");
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let Some(destination_value) = emu.maps.read_word(destination) else {
        log::trace!("cmpsw: cannot read {destination:#x}");
        return false;
    };
    let left = source_value as u64;
    emu.flags_overwrite_mut()
        .sub16(left, destination_value as u64);
    if emu.cfg.verbose >= 2 {
        log::trace!(
            "    cmp: {source_value:#x} {:?} {destination_value:#x}",
            source_value.cmp(&destination_value)
        );
    }
    advance_index(emu, regs.source, size_of::<u16>() as u64);
    advance_index(emu, regs.destination, size_of::<u16>() as u64);
    true
}
