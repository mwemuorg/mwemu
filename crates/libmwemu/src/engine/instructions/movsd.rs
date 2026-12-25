use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::instructions::simd;
use crate::engine::string::{StringRegisters, advance_index, read_fault, write_fault};
use iced_x86::{Code, Instruction};

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if matches!(ins.code(), Code::Movsd_xmm_xmmm64 | Code::Movsd_xmmm64_xmm) {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
        return simd::move_scalar_float(emu, ins, u64::BITS);
    }

    if emu.rep.unwrap_or(0) == 0 || emu.cfg.verbose >= 3 {
        emu.show_instruction(color!("LightCyan"), &DecodedInstruction::X86(*ins));
    }
    let Some(regs) = StringRegisters::decode(ins) else {
        return false;
    };
    let source = emu.regs().get_reg(regs.source);
    let Some(source_value) = emu.maps.read_dword(source) else {
        read_fault::<u32>(emu, source);
        return false;
    };
    let destination = emu.regs().get_reg(regs.destination);
    let value = emu.call_memory_write_hook(destination, u32::BITS, source_value.into()) as u32;
    if !emu.maps.write_dword(destination, value) {
        write_fault::<u32>(emu, destination);
        return false;
    }
    advance_index(emu, regs.source, size_of::<u32>() as u64);
    advance_index(emu, regs.destination, size_of::<u32>() as u64);
    true
}
