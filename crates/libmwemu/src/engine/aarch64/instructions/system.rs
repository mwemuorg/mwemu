use super::super::helpers::{read_operand_value, write_reg};
use crate::emu::Emu;
use crate::windows::constants::memory::BLOCK_LEN;
use yaxpeax_arm::armv8::a64::{Instruction, Operand, SysOps};

const CTR_EL0: u16 = 0x5801;
const DCZID_EL0: u16 = 0x5807;
const NZCV: u16 = 0x5a10;
const TPIDR_EL0: u16 = 0x5e82;
const CNTFRQ_EL0: u16 = 0x5f00;
const CNTPCT_EL0: u16 = 0x5f01;
const CNTVCT_EL0: u16 = 0x5f02;

// CTR_EL0 encodes log2(words per line) in DminLine and IminLine.
const LOG2_CACHE_LINE_WORDS: u32 = 4;
const CACHE_LINE_BYTES: u64 = 4 << LOG2_CACHE_LINE_WORDS;
const CACHE_TYPE: u64 = (LOG2_CACHE_LINE_WORDS as u64) << 16 | LOG2_CACHE_LINE_WORDS as u64;

pub fn read(emu: &mut Emu, ins: &Instruction) -> bool {
    let value = match ins.operands[1] {
        Operand::SystemReg(NZCV) => emu.regs_aarch64().nzcv.as_u64(),
        Operand::SystemReg(TPIDR_EL0) => emu.regs_aarch64().tpidr_el0,
        Operand::SystemReg(CTR_EL0) => CACHE_TYPE,
        Operand::SystemReg(DCZID_EL0) => LOG2_CACHE_LINE_WORDS as u64,
        Operand::SystemReg(CNTFRQ_EL0) => Emu::GUEST_COUNTER_HZ,
        Operand::SystemReg(CNTPCT_EL0 | CNTVCT_EL0) => emu.guest_counter(),
        _ => 0,
    };
    write_reg(emu, &ins.operands[0], value);
    true
}

pub fn write(emu: &mut Emu, ins: &Instruction) -> bool {
    let value = read_operand_value(emu, &ins.operands[1]);
    match ins.operands[0] {
        Operand::SystemReg(NZCV) => emu.regs_aarch64_mut().nzcv.from_u64(value),
        Operand::SystemReg(TPIDR_EL0) => emu.regs_aarch64_mut().tpidr_el0 = value,
        _ => {}
    }
    true
}

pub fn cache_maintenance(emu: &mut Emu, ins: &Instruction, ops: SysOps) -> bool {
    let [reg, Operand::ControlReg(7), Operand::ControlReg(cache), _] = ins.operands else {
        return false;
    };
    if (ops.op1(), ops.op2()) != (3, 1) {
        return false;
    }
    let addr = read_operand_value(emu, &reg);
    if !emu.maps.is_mapped(addr) {
        return false;
    }
    match cache {
        4 => {
            // DC ZVA clears the entire aligned block containing the supplied address.
            let line = addr & !(CACHE_LINE_BYTES - 1);
            emu.maps.validate_write_range(line, CACHE_LINE_BYTES)
                && emu.maps.write_bytes(line, &[0; CACHE_LINE_BYTES as usize])
        }
        11 => true, // DC CVAU: guest memory is already coherent.
        5 => {
            // IC IVAU
            let line = addr & !(CACHE_LINE_BYTES - 1);
            emu.aarch64_instruction_cache().invalidate_range(
                line,
                CACHE_LINE_BYTES,
                BLOCK_LEN as u64,
            );
            true
        }
        _ => false,
    }
}
