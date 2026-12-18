use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Yellow"), &DecodedInstruction::X86(*ins));

    if ins.op_count() != 1 {
        log::warn!("jmp: unsupported variant with {} operands", ins.op_count());
        return false;
    }

    let addr = match emu.get_jump_value(ins, 0) {
        Some(a) => a,
        None => return false,
    };

    if emu.cfg.is_x64() {
        emu.set_rip_with_check(addr, false)
    } else {
        emu.set_eip(addr, false)
    }
}
