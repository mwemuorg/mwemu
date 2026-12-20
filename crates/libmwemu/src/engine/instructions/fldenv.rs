use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::exception::types::ExceptionType;

const LONG_ENV_SIZE: usize = 28;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let address = try_operand!(emu.get_operand_value(ins, 0, false));
    let size = ins.memory_size().size();
    let bytes = try_operand!(emu.read_instruction_bytes::<LONG_ENV_SIZE>(
        address,
        size,
        ExceptionType::BadAddressDereferencing
    ));
    emu.fpu_mut().load_environment(&bytes[..size], None);
    true
}
