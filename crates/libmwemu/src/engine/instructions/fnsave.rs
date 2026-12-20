use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

const REGISTER_BYTES: usize = 10;
const REGISTERS_SIZE: usize = 8 * REGISTER_BYTES;
const SHORT_STATE_SIZE: usize = 14 + REGISTERS_SIZE;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let address = try_operand!(emu.get_operand_value(ins, 0, false));
    // The state is the environment followed by the registers in stack order.
    let short = ins.memory_size().size() == SHORT_STATE_SIZE;
    let fpu = emu.fpu();
    let mut state = fpu.environment(short);
    for register in fpu.registers() {
        state.extend_from_slice(&register.to_le_bytes()[..REGISTER_BYTES]);
    }
    if !emu.write_instruction_bytes(address, &mut state) {
        return false;
    }
    // FNSAVE leaves the unit initialized, as FNINIT does.
    emu.fpu_mut().clear();
    true
}
