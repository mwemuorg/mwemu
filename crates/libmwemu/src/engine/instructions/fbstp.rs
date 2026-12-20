use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::fpu::FPU_INVALID_OPERATION;

// The packed decimal indefinite, stored for a value without eighteen-digit form.
const INDEFINITE: [u8; 10] = [0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0xff];

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let address = try_operand!(emu.get_operand_value(ins, 0, false));
    let control = emu.fpu().get_ctrl();
    let decimal = emu.fpu_mut().get_st_f80_copy(0).to_packed_decimal(control);
    if !emu.write_instruction_bytes(address, &mut decimal.unwrap_or(INDEFINITE)) {
        return false;
    }
    let fpu = emu.fpu_mut();
    if decimal.is_none() {
        fpu.status |= FPU_INVALID_OPERATION;
    }
    fpu.pop_f64();
    emu.sync_fpu_ip();
    true
}
