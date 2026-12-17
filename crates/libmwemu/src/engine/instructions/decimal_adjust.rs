use iced_x86::{Instruction, Mnemonic};

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;

const DIGIT_MASK: u8 = 0x0f;
const ADJUSTED_AX_MASK: u16 = 0xff00 | DIGIT_MASK as u16;
const MAX_DIGIT: u8 = 9;
const MAX_PACKED_DECIMAL: u8 = 0x99;
const LOW_CORRECTION: u8 = 6;
const HIGH_CORRECTION: u8 = LOW_CORRECTION << 4;
const ASCII_CORRECTION: u16 = 0x100 + LOW_CORRECTION as u16;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    let color = match ins.mnemonic() {
        Mnemonic::Aaa | Mnemonic::Aas => color!("LightCyan"),
        Mnemonic::Daa => color!("Green"),
        Mnemonic::Das => color!("Cyan"),
        _ => return false,
    };
    emu.show_instruction(color, &DecodedInstruction::X86(*ins));

    let al = emu.regs().get_al() as u8;
    let adjust = al & DIGIT_MASK > MAX_DIGIT || emu.flag_af();
    match ins.mnemonic() {
        Mnemonic::Aaa | Mnemonic::Aas => adjust_ascii(emu, adjust, ins.mnemonic() == Mnemonic::Aas),
        _ => adjust_packed(emu, al, adjust, ins.mnemonic() == Mnemonic::Das),
    }
    true
}

fn adjust_ascii(emu: &mut Emu, adjust: bool, subtract: bool) {
    // Adjust AX as a whole so carry or borrow from AL also changes AH.
    let ax = emu.regs().get_ax() as u16;
    let result = if !adjust {
        ax
    } else if subtract {
        ax.wrapping_sub(ASCII_CORRECTION)
    } else {
        ax.wrapping_add(ASCII_CORRECTION)
    };
    emu.regs_mut().set_ax((result & ADJUSTED_AX_MASK) as u64);
    let flags = emu.flags_mut();
    flags.f_af = adjust;
    flags.f_cf = adjust;
}

fn adjust_packed(emu: &mut Emu, al: u8, adjust: bool, subtract: bool) {
    let high = al > MAX_PACKED_DECIMAL || emu.flag_cf();
    let low_correction = if adjust { LOW_CORRECTION } else { 0 };
    let high_correction = if high { HIGH_CORRECTION } else { 0 };
    let correction = low_correction + high_correction;
    let result = if subtract {
        al.wrapping_sub(correction)
    } else {
        al.wrapping_add(correction)
    };
    emu.regs_mut().set_al(result as u64);
    let flags = emu.flags_mut();
    flags.f_af = adjust;
    // DAS retains a low-digit borrow even when no high correction was needed.
    flags.f_cf = high || (subtract && al < low_correction);
    flags.calc_flags(result as u64, u8::BITS);
}
