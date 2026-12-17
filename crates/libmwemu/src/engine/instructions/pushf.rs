use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::exception::types;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Blue"), &DecodedInstruction::X86(*ins));

    let val: u16 = (emu.flags().dump() & 0xffff) as u16;

    if !emu.push_instruction(val as u64, u16::BITS) {
        log::trace!("/!\\ exception writing word at rsp 0x{:x}", emu.regs().rsp);
        emu.exception(types::ExceptionType::WritingWord);
        return false;
    }
    true
}
