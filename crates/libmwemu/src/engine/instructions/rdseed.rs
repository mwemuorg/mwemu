use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

// Always report success to avoid guest entropy-retry loops.
// Uses the emulator RNG, reproducible through Emu::set_seed.
pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));

    let sz = emu.get_operand_sz(ins, 0);
    let rnd = emu.random_u64();
    let value = match sz {
        64 => rnd,
        32 => rnd & 0xffff_ffff,
        16 => rnd & 0xffff,
        _ => return false,
    };

    if !emu.set_operand_value(ins, 0, value) {
        return false;
    }

    let flags = emu.flags_mut();
    flags.f_cf = true;
    flags.f_of = false;
    flags.f_sf = false;
    flags.f_zf = false;
    flags.f_af = false;
    flags.f_pf = false;

    true
}
