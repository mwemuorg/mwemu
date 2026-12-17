use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use byteorder::{LE, ReadBytesExt};
use iced_x86::{Code, Instruction, Mnemonic};

pub fn swapgs(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let gs = emu.regs().gs;
    let kernel_gs = emu.regs().kernel_gs_base;
    emu.regs_mut().gs = kernel_gs;
    emu.regs_mut().kernel_gs_base = gs;
    log::trace!("swapgs: gs=0x{:x} <-> kernel_gs_base=0x{:x}", kernel_gs, gs);
    true
}

const LIMIT_SIZE: usize = size_of::<u16>();
const TABLE_SIZE_32: usize = LIMIT_SIZE + size_of::<u32>();
const TABLE_SIZE_64: usize = LIMIT_SIZE + size_of::<u64>();
const TABLE_BASE_24: u64 = 0x00ff_ffff;

pub fn descriptor_table(
    emu: &mut Emu,
    ins: &Instruction,
    _instruction_sz: usize,
    _rep_step: bool,
) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let Some(address) = emu.get_operand_value(ins, 0, false) else {
        return false;
    };
    let width = ins.memory_size().size();
    if !matches!(width, TABLE_SIZE_32 | TABLE_SIZE_64) {
        return false;
    }
    let mut buffer = [0; TABLE_SIZE_64];
    match ins.mnemonic() {
        Mnemonic::Sgdt | Mnemonic::Sidt => {
            let regs = emu.regs();
            let (limit, base) = if ins.mnemonic() == Mnemonic::Sgdt {
                (regs.gdt_limit, regs.gdt_base)
            } else {
                (regs.idt_limit, regs.idt_base)
            };
            buffer[..LIMIT_SIZE].copy_from_slice(&limit.to_le_bytes());
            buffer[LIMIT_SIZE..].copy_from_slice(&base.to_le_bytes());
            log::trace!(
                "{:?} address={address:#x} base={base:#x} limit={limit:#x}",
                ins.mnemonic()
            );
            emu.maps.write_bytes(address, &buffer[..width])
        }
        Mnemonic::Lgdt | Mnemonic::Lidt => {
            let Some(data) = emu.maps.try_read_bytes(address, width) else {
                return false;
            };
            buffer[..width].copy_from_slice(&data);
            let mut input = buffer.as_slice();
            let (Ok(limit), Ok(mut base)) = (input.read_u16::<LE>(), input.read_u64::<LE>()) else {
                return false;
            };
            if matches!(ins.code(), Code::Lgdt_m1632_16 | Code::Lidt_m1632_16) {
                base &= TABLE_BASE_24;
            }
            log::trace!(
                "{:?} address={address:#x} base={base:#x} limit={limit:#x}",
                ins.mnemonic()
            );
            let regs = emu.regs_mut();
            if ins.mnemonic() == Mnemonic::Lgdt {
                regs.gdt_limit = limit;
                regs.gdt_base = base;
            } else {
                regs.idt_limit = limit;
                regs.idt_base = base;
            }
            true
        }
        _ => false,
    }
}

pub fn sldt(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let val = emu.regs().ldt_selector as u64;
    emu.set_operand_value(ins, 0, val)
}

pub fn ltr(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let val = match emu.get_operand_value(ins, 0, true) {
        Some(v) => v,
        None => return false,
    };
    emu.regs_mut().tr_selector = val as u16;
    log::info!("ltr: selector=0x{:x}", val);
    true
}

pub fn str_inst(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let val = emu.regs().tr_selector as u64;
    emu.set_operand_value(ins, 0, val)
}

pub fn invlpg(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("LightGray"), &DecodedInstruction::X86(*ins));
    }
    true
}

pub fn wbinvd(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("LightGray"), &DecodedInstruction::X86(*ins));
    }
    true
}

pub fn invd(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("LightGray"), &DecodedInstruction::X86(*ins));
    }
    true
}

pub fn clts(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("LightGray"), &DecodedInstruction::X86(*ins));
    }
    emu.regs_mut().cr0 &= !0x8;
    true
}

pub fn xsetbv(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    let _ecx = emu.regs().rcx as u32;
    let _val = (emu.regs().rdx << 32) | (emu.regs().rax & 0xffffffff);
    log::trace!("xsetbv: xcr{} = 0x{:x}", _ecx, _val);
    true
}

pub fn rdpid(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("Red"), &DecodedInstruction::X86(*ins));
    }
    emu.set_operand_value(ins, 0, 0)
}

pub fn monitor(emu: &mut Emu, ins: &Instruction, _instruction_sz: usize, _rep_step: bool) -> bool {
    if emu.cfg.verbose >= 2 {
        emu.show_instruction(color!("LightGray"), &DecodedInstruction::X86(*ins));
    }
    true
}
