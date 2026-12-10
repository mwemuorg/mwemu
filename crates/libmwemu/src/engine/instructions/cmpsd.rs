use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::{StringRegisters, advance_index};
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    // SSE2 CMPSD (scalar-double compare) shares this mnemonic with the string
    // CMPSD; the SSE form is the one with three operands (xmm, xmm/m64, imm8).
    if ins.op_count() == 3 {
        emu.show_instruction(color!("Cyan"), &DecodedInstruction::X86(*ins));
        let dest = try_operand!(emu.get_operand_xmm_value_128(ins, 0, true));
        let src = try_operand!(emu.get_operand_xmm_value_128(ins, 1, true));
        let pred = try_operand!(emu.get_operand_value(ins, 2, true)) as u8 & 7;
        let a = f64::from_bits((dest & 0xffff_ffff_ffff_ffff) as u64);
        let b = f64::from_bits((src & 0xffff_ffff_ffff_ffff) as u64);
        let t = match pred {
            0 => a == b,
            1 => a < b,
            2 => a <= b,
            3 => a.is_nan() || b.is_nan(),
            4 => !(a == b),
            5 => !(a < b),
            6 => !(a <= b),
            _ => !a.is_nan() && !b.is_nan(),
        };
        let low: u128 = if t { 0xffff_ffff_ffff_ffff } else { 0 };
        let result = (dest & !(0xffff_ffff_ffff_ffffu128)) | low;
        return emu.set_operand_xmm_value_128(ins, 0, result);
    }

    if emu.rep.unwrap_or(0) == 0 || emu.cfg.verbose >= 3 {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
    }
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_dword(source) else {
        log::trace!("cmpsd: cannot read {source:#x}");
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let Some(destination_value) = emu.maps.read_dword(destination) else {
        log::trace!("cmpsd: cannot read {destination:#x}");
        return false;
    };
    let left = source_value as u64;
    emu.flags_overwrite_mut()
        .sub32(left, destination_value as u64);
    if emu.cfg.verbose >= 2 {
        log::trace!(
            "    cmp: {source_value:#x} {:?} {destination_value:#x}",
            source_value.cmp(&destination_value)
        );
    }
    advance_index(emu, regs.source, size_of::<u32>() as u64);
    advance_index(emu, regs.destination, size_of::<u32>() as u64);
    true
}
