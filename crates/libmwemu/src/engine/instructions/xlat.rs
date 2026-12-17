use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::engine::string::read_fault;
use iced_x86::{Instruction, Register};

pub fn execute(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Cyan"), &DecodedInstruction::X86(*ins));

    let base = ins.memory_base();
    let offset = emu.regs().get_reg(base).wrapping_add(emu.regs().get_al());
    let addr = match base {
        Register::BX => offset & u16::MAX as u64,
        Register::EBX => offset & u32::MAX as u64,
        _ => offset,
    };
    match emu.maps.read_byte(addr) {
        Some(v) => {
            emu.regs_mut().set_al(v as u64);
            true
        }
        None => {
            read_fault::<u8>(emu, addr);
            false
        }
    }
}
