use std::array;

use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::exception::types::ExceptionType;

const REGISTER_BYTES: usize = 10;
const REGISTERS_SIZE: usize = 8 * REGISTER_BYTES;
const LONG_STATE_SIZE: usize = 28 + REGISTERS_SIZE;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let address = try_operand!(emu.get_operand_value(ins, 0, false));
    let size = ins.memory_size().size();
    let Some(environment_size) = size.checked_sub(REGISTERS_SIZE) else {
        return false;
    };
    let bytes = try_operand!(emu.read_instruction_bytes::<LONG_STATE_SIZE>(
        address,
        size,
        ExceptionType::BadAddressDereferencing
    ));
    let (environment, registers) = bytes[..size].split_at(environment_size);
    let registers = array::from_fn(|i| {
        let mut bits = [0; size_of::<u128>()];
        bits[..REGISTER_BYTES].copy_from_slice(&registers[i * REGISTER_BYTES..][..REGISTER_BYTES]);
        u128::from_le_bytes(bits)
    });
    emu.fpu_mut().load_environment(environment, Some(registers));
    true
}
