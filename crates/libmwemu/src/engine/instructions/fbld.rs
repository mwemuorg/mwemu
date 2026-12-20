use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::exception::types::ExceptionType;
use crate::fpu::f80::F80;

const PACKED_BCD_SIZE: usize = 10;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let address = try_operand!(emu.get_operand_value(ins, 0, false));
    let bytes = try_operand!(emu.read_instruction_bytes::<PACKED_BCD_SIZE>(
        address,
        PACKED_BCD_SIZE,
        ExceptionType::BadAddressDereferencing
    ));
    emu.fpu_mut().push_f80(F80::from_packed_decimal(&bytes));
    emu.sync_fpu_ip();
    true
}
