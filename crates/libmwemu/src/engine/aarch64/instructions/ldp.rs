use crate::emu::Emu;
use yaxpeax_arm::armv8::a64::{Instruction, Operand, SIMDSizeCode};

use super::super::helpers::*;

pub fn execute(emu: &mut Emu, ins: &Instruction) -> bool {
    // SIMD LDP: ldp q0, q1, [addr]
    if let Operand::SIMDRegister(sz, r1) = ins.operands[0]
        && let Operand::SIMDRegister(_, r2) = ins.operands[1]
    {
        let (addr, wb) = resolve_mem_addr(emu, &ins.operands[2]);
        let reg_bytes: u64 = match sz {
            SIMDSizeCode::Q => 16,
            SIMDSizeCode::D => 8,
            SIMDSizeCode::S => 4,
            _ => return false,
        };
        guard_mem(emu, addr, (reg_bytes * 2) as u32, false);
        let Some((v1, v2)) = read_pair(emu, addr, reg_bytes) else {
            return false;
        };
        emu.regs_aarch64_mut().v[r1 as usize] = v1;
        emu.regs_aarch64_mut().v[r2 as usize] = v2;
        do_writeback(emu, wb);
        return true;
    }

    // GPR LDP
    let is64 = operand_is_64(&ins.operands[0]);
    let sz: u64 = if is64 { 8 } else { 4 };
    let (addr, wb) = resolve_mem_addr(emu, &ins.operands[2]);
    guard_mem(emu, addr, (sz * 2) as u32, false);

    let Some((v1, v2)) = read_pair(emu, addr, sz) else {
        return false;
    };
    write_reg(emu, &ins.operands[0], v1 as u64);
    write_reg(emu, &ins.operands[1], v2 as u64);
    do_writeback(emu, wb);
    true
}

fn read_pair(emu: &Emu, addr: u64, bytes: u64) -> Option<(u128, u128)> {
    let first = read_lane(emu, addr, bytes)?;
    let second = read_lane(emu, addr.checked_add(bytes)?, bytes)?;
    Some((first, second))
}
