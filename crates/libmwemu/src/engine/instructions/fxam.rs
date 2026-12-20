use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));
    let empty = emu.fpu().st.get_depth() == 0;
    let fpu = emu.fpu_mut();
    let st0 = fpu.get_st_f80_copy(0);
    // C3, C2 and C0 encode the class. C1 holds the sign, even for an empty register.
    let (c3, c2, c0) = if empty {
        (true, false, true)
    } else if st0.get_exponent() != 0 && !st0.bit_integer() {
        (false, false, false)
    } else if st0.is_nan() {
        (false, false, true)
    } else if st0.is_infinite() {
        (false, true, true)
    } else if st0.is_zero() {
        (true, false, false)
    } else if st0.is_denormal() {
        (true, true, false)
    } else {
        (false, true, false)
    };
    fpu.set_status_c0(c0);
    fpu.set_status_c1(st0.get_sign());
    fpu.set_status_c2(c2);
    fpu.set_status_c3(c3);
    emu.sync_fpu_ip();
    true
}
