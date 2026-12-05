use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use iced_x86::Instruction;

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));

    let cycles = emu.guest_counter();
    emu.regs_mut().rax = u64::from(cycles as u32);
    emu.regs_mut().rdx = cycles >> 32;

    if emu.cfg.verbose >= 1 {
        log::trace!(
            "\t{}:0x{:x} rdtsc value: {} {}",
            emu.pos,
            emu.regs().rip,
            emu.regs().rax,
            emu.regs().rdx
        );
    }

    true
}
