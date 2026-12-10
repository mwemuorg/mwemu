use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::{StringRegisters, advance_index};
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    let sz0 = emu.get_operand_sz(ins, 0);
    let sz1 = emu.get_operand_sz(ins, 1);

    // Iced shares this mnemonic between scalar-double and string forms.
    // Scalar memory accesses use 64 bits; memory loads also clear the upper half.
    if ins.op_count() == 2 && (sz0 == 128 || sz1 == 128) {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));

        return if sz0 == 128 && sz1 == 128 {
            let src = match emu.get_operand_xmm_value_128(ins, 1, true) {
                Some(v) => v,
                None => return false,
            };
            let dst = match emu.get_operand_xmm_value_128(ins, 0, true) {
                Some(v) => v,
                None => return false,
            };
            let res = (dst & 0xffffffff_ffffffff_00000000_00000000) | (src & 0xffffffff_ffffffff);
            emu.set_operand_xmm_value_128(ins, 0, res)
        } else if sz0 == 128 {
            let src = match emu.get_operand_value(ins, 1, true) {
                Some(v) => v as u128,
                None => return false,
            };
            emu.set_operand_xmm_value_128(ins, 0, src & 0xffffffff_ffffffff)
        } else {
            let src = match emu.get_operand_xmm_value_128(ins, 1, true) {
                Some(v) => v,
                None => return false,
            };
            emu.set_operand_value(ins, 0, src as u64)
        };
    }

    if emu.rep.unwrap_or(0) == 0 || emu.cfg.verbose >= 3 {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
    }
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_dword(source) else {
        log::trace!("movsd: cannot read {source:#x}");
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let value = emu.call_memory_write_hook(destination, u32::BITS, source_value.into()) as u32;
    if !emu.maps.write_dword(destination, value) {
        log::trace!("movsd: cannot write {destination:#x}");
        return false;
    }
    advance_index(emu, regs.source, size_of::<u32>() as u64);
    advance_index(emu, regs.destination, size_of::<u32>() as u64);
    true
}
