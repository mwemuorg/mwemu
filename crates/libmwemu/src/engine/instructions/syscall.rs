use iced_x86::Instruction;

use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::syscall::{linux, macos, windows};

pub fn execute(emu: &mut Emu, ins: &Instruction, instruction_sz: usize, _rep_step: bool) -> bool {
    emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));

    if emu.cfg.trace_calls && !emu.os.is_linux() {
        log::trace!(
            "{} 0x{:x} SYSCALL nr=0x{:x}",
            emu.pos,
            ins.ip(),
            emu.regs().rax
        );
    }

    if emu.os.is_linux() {
        linux::syscall64::gateway(emu);
    } else if emu.os.is_macos() {
        macos::syscall_x86_64::gateway(emu);
    } else {
        windows::syscall64::gateway(emu);
    }
    true
}
