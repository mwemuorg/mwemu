use crate::emu::Emu;
use yaxpeax_arm::armv8::a64::{Instruction, Opcode, Operand, SIMDSizeCode, SizeCode};

use super::super::helpers::{
    do_writeback, guard_mem, read_reg, resolve_mem_addr, write_fp, write_reg,
};

fn simd_bytes(size: SIMDSizeCode) -> usize {
    (elem_bits(size) / 8) as usize
}

pub fn transfer_structure(emu: &mut Emu, ins: &Instruction) -> bool {
    let (first, count, element, lanes, first_lane) = match ins.operands[0] {
        Operand::SIMDRegisterGroup(size, reg, element, count) => {
            let width = simd_bytes(element);
            (reg, count as usize, width, simd_bytes(size) / width, None)
        }
        Operand::SIMDRegisterGroupLane(reg, size, count, lane) => (
            reg,
            count as usize,
            simd_bytes(size),
            1,
            Some(lane as usize),
        ),
        _ => return false,
    };
    let (addr, writeback) = resolve_mem_addr(emu, &ins.operands[1]);
    let replicate = matches!(
        ins.opcode,
        Opcode::LD1R | Opcode::LD2R | Opcode::LD3R | Opcode::LD4R
    );
    let memory_lanes = if replicate { 1 } else { lanes };
    let length = count * memory_lanes * element;
    let store = matches!(
        ins.opcode,
        Opcode::ST1 | Opcode::ST2 | Opcode::ST3 | Opcode::ST4
    );
    let interleaved = !matches!(ins.opcode, Opcode::LD1 | Opcode::ST1);
    guard_mem(emu, addr, length as u32, store);
    let mut bytes = [0; 64];
    if !store {
        let Some(data) = emu.maps.try_read_bytes(addr, length) else {
            return false;
        };
        bytes[..length].copy_from_slice(&data);
    }
    for index in 0..count {
        let reg = (first as usize + index) % 32;
        let mut vector = if store || first_lane.is_some() {
            emu.regs_aarch64().v[reg].to_le_bytes()
        } else {
            [0; 16]
        };
        for lane in 0..lanes {
            let memory = if replicate {
                index
            } else if interleaved {
                lane * count + index
            } else {
                index * lanes + lane
            } * element;
            let offset = (first_lane.unwrap_or(0) + lane) * element;
            let memory = &mut bytes[memory..memory + element];
            let value = &mut vector[offset..offset + element];
            if store {
                memory.copy_from_slice(value);
            } else {
                value.copy_from_slice(memory);
            }
        }
        if !store {
            emu.regs_aarch64_mut().v[reg] = u128::from_le_bytes(vector);
        }
    }
    if store && !emu.maps.write_bytes(addr, &bytes[..length]) {
        return false;
    }
    do_writeback(emu, writeback);
    true
}

pub fn execute(emu: &mut Emu, ins: &Instruction) -> bool {
    match ins.opcode {
        Opcode::MOVI | Opcode::MVNI => vector_immediate(emu, ins),
        Opcode::FMOV => exec_fmov(emu, ins),
        Opcode::DUP => exec_dup(emu, ins),
        Opcode::UMOV => exec_umov(emu, ins),
        Opcode::INS => exec_ins(emu, ins),
        Opcode::NOT => exec_not(emu, ins),
        Opcode::ORR
        | Opcode::BIC
        | Opcode::AND
        | Opcode::EOR
        | Opcode::ORN
        | Opcode::BSL
        | Opcode::BIT
        | Opcode::BIF => vector_bitwise(emu, ins),
        Opcode::MUL
        | Opcode::ADD
        | Opcode::SUB
        | Opcode::SSHL
        | Opcode::USHL
        | Opcode::UMAX
        | Opcode::UMIN
        | Opcode::CMEQ
        | Opcode::CMLT
        | Opcode::CMLE
        | Opcode::CMGT
        | Opcode::CMGE
        | Opcode::CMHI
        | Opcode::CMHS => integer_lanes(emu, ins),
        Opcode::UMAXP | Opcode::UMINP | Opcode::ADDP => pairwise(emu, ins),
        Opcode::UADDL | Opcode::UADDL2 | Opcode::UADDW | Opcode::UADDW2 => {
            widening_arithmetic(emu, ins)
        }
        Opcode::ADDV | Opcode::UADDLV | Opcode::UMAXV | Opcode::UMINV => reduce_lanes(emu, ins),
        Opcode::CNT | Opcode::REV16 | Opcode::REV32 | Opcode::REV64 => unary_lanes(emu, ins),
        Opcode::TBL | Opcode::TBX => table_lookup(emu, ins),
        Opcode::EXT => extract_vector(emu, ins),
        Opcode::SRI | Opcode::SLI | Opcode::SHL | Opcode::USHR => shift_lanes(emu, ins),
        Opcode::UMULL | Opcode::UMULL2 | Opcode::UMLAL | Opcode::UMLAL2 => {
            widening_arithmetic(emu, ins)
        }
        Opcode::SHLL
        | Opcode::SHLL2
        | Opcode::USHLL
        | Opcode::USHLL2
        | Opcode::SSHLL
        | Opcode::SSHLL2 => widen_lanes(emu, ins),
        Opcode::ADDHN
        | Opcode::ADDHN2
        | Opcode::SHRN
        | Opcode::SHRN2
        | Opcode::SQXTUN
        | Opcode::SQXTUN2
        | Opcode::SQXTN
        | Opcode::SQXTN2
        | Opcode::UQXTN
        | Opcode::UQXTN2
        | Opcode::XTN
        | Opcode::XTN2 => narrow_lanes(emu, ins),
        Opcode::ZIP1 | Opcode::ZIP2 | Opcode::UZP1 | Opcode::UZP2 => permute_pairs(emu, ins),
        _ => {
            log::warn!("simd: unhandled opcode {:?}", ins.opcode);
            true
        }
    }
}

struct Vector {
    reg: usize,
    bits: u32,
    lane: u32,
}

impl Vector {
    fn broadcast(&self, value: u128) -> u128 {
        let lane = value & lane_mask(self.lane);
        let mut result = 0;
        for i in 0..self.bits / self.lane {
            result |= lane << (i * self.lane);
        }
        result
    }

    fn decode(op: Operand) -> Option<Self> {
        let (size, reg, lane) = match op {
            Operand::SIMDRegisterElements(size, reg, lane) => (size, reg, lane),
            Operand::SIMDRegister(size, reg) => (size, reg, size),
            _ => return None,
        };
        Some(Self {
            reg: reg as usize,
            bits: elem_bits(size),
            lane: elem_bits(lane),
        })
    }
}

fn vector_bitwise(emu: &mut Emu, ins: &Instruction) -> bool {
    if matches!(ins.operands[2], Operand::Nothing) {
        return vector_immediate(emu, ins);
    }
    let [Some(dst), Some(left), Some(right)] =
        [ins.operands[0], ins.operands[1], ins.operands[2]].map(Vector::decode)
    else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let lhs = regs.v[left.reg];
    let rhs = regs.v[right.reg];
    let value = match ins.opcode {
        Opcode::ORR => lhs | rhs,
        Opcode::BIC => lhs & !rhs,
        Opcode::AND => lhs & rhs,
        Opcode::EOR => lhs ^ rhs,
        Opcode::ORN => lhs | !rhs,
        Opcode::BSL => (lhs & regs.v[dst.reg]) | (rhs & !regs.v[dst.reg]),
        Opcode::BIT => (lhs & rhs) | (regs.v[dst.reg] & !rhs),
        Opcode::BIF => (lhs & !rhs) | (regs.v[dst.reg] & rhs),
        _ => return false,
    } & lane_mask(dst.bits);
    emu.regs_aarch64_mut().v[dst.reg] = value;
    true
}

fn integer_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let lhs = regs.v[src.reg];
    let rhs = match Vector::decode(ins.operands[2]) {
        Some(reg) => regs.v[reg.reg],
        None if matches!(
            ins.operands[2],
            Operand::Imm64(0) | Operand::Immediate(0) | Operand::Imm16(0)
        ) && matches!(
            ins.opcode,
            Opcode::CMEQ | Opcode::CMLT | Opcode::CMLE | Opcode::CMGT | Opcode::CMGE
        ) =>
        {
            0
        }
        None => return false,
    };
    let mask = lane_mask(dst.lane);
    let mut result = 0;
    for i in 0..dst.bits / dst.lane {
        let shift = i * dst.lane;
        let a = (lhs >> shift) & mask;
        let b = (rhs >> shift) & mask;
        // Flipping the sign bit orders two's-complement lanes as unsigned values.
        let sign = 1u128 << (dst.lane - 1);
        let value = match ins.opcode {
            Opcode::ADD => a.wrapping_add(b) & mask,
            Opcode::SUB => a.wrapping_sub(b) & mask,
            Opcode::MUL => a.wrapping_mul(b) & mask,
            Opcode::SSHL | Opcode::USHL => {
                let count = b as i8;
                let distance = u32::from(count.unsigned_abs()).min(dst.lane);
                if count >= 0 {
                    (a << distance) & mask
                } else if ins.opcode == Opcode::SSHL && a & sign != 0 {
                    (((a | !mask) as i128 >> distance) as u128) & mask
                } else {
                    a >> distance
                }
            }
            Opcode::UMAX => a.max(b),
            Opcode::UMIN => a.min(b),
            Opcode::CMEQ if a == b => mask,
            Opcode::CMHI if a > b => mask,
            Opcode::CMHS if a >= b => mask,
            Opcode::CMLT if (a ^ sign) < (b ^ sign) => mask,
            Opcode::CMLE if (a ^ sign) <= (b ^ sign) => mask,
            Opcode::CMGT if (a ^ sign) > (b ^ sign) => mask,
            Opcode::CMGE if (a ^ sign) >= (b ^ sign) => mask,
            Opcode::CMEQ
            | Opcode::CMHI
            | Opcode::CMHS
            | Opcode::CMLT
            | Opcode::CMLE
            | Opcode::CMGT
            | Opcode::CMGE => 0,
            _ => return false,
        };
        result |= value << shift;
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn unary_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let block = match ins.opcode {
        Opcode::CNT => 8,
        Opcode::REV16 => 16,
        Opcode::REV32 => 32,
        Opcode::REV64 => 64,
        _ => return false,
    };
    let value = emu.regs_aarch64().v[src.reg];
    let mut result = 0;
    for i in 0..src.bits / src.lane {
        let lane = (value >> (i * src.lane)) & lane_mask(src.lane);
        if ins.opcode == Opcode::CNT {
            result |= (lane.count_ones() as u128) << (i * src.lane);
        } else {
            // Reflect the lane index within each 16-, 32- or 64-bit block.
            let index = i ^ (block / src.lane - 1);
            result |= lane << (index * src.lane);
        }
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn table_lookup(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Operand::SIMDRegisterGroup(_, first, _, count), Some(indices)) = (
        Vector::decode(ins.operands[0]),
        ins.operands[1],
        Vector::decode(ins.operands[2]),
    ) else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let mut bytes = if ins.opcode == Opcode::TBX {
        (regs.v[dst.reg] & lane_mask(dst.bits)).to_le_bytes()
    } else {
        [0; size_of::<u128>()]
    };
    for (out, index) in bytes[..(dst.bits / 8) as usize]
        .iter_mut()
        .zip(regs.v[indices.reg].to_le_bytes())
    {
        let reg = index as usize / size_of::<u128>();
        if reg < count as usize {
            let table = regs.v[(first as usize + reg) % regs.v.len()];
            *out = table.to_le_bytes()[index as usize % size_of::<u128>()];
        }
    }
    emu.regs_aarch64_mut().v[dst.reg] = u128::from_le_bytes(bytes);
    true
}

fn reduce_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let value = emu.regs_aarch64().v[src.reg];
    let mask = lane_mask(src.lane);
    let mut result = value & mask;
    for i in 1..src.bits / src.lane {
        let lane = (value >> (i * src.lane)) & mask;
        result = match ins.opcode {
            Opcode::UMINV => result.min(lane),
            Opcode::UMAXV => result.max(lane),
            Opcode::ADDV | Opcode::UADDLV => (result + lane) & lane_mask(dst.lane),
            _ => return false,
        };
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn pairwise(emu: &mut Emu, ins: &Instruction) -> bool {
    if ins.opcode == Opcode::ADDP
        && let [
            Operand::SIMDRegister(SIMDSizeCode::D, dst),
            Operand::SIMDRegisterElements(_, src, SIMDSizeCode::D),
            Operand::Nothing,
            _,
        ] = ins.operands
    {
        let pair = emu.regs_aarch64().v[src as usize];
        let sum = (pair as u64).wrapping_add((pair >> u64::BITS) as u64);
        emu.regs_aarch64_mut().v[dst as usize] = sum as u128;
        return true;
    }
    let [Some(dst), Some(left), Some(right)] =
        [ins.operands[0], ins.operands[1], ins.operands[2]].map(Vector::decode)
    else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let pairs = dst.bits / (2 * dst.lane);
    let mask = lane_mask(dst.lane);
    let mut result = 0;
    for (half, reg) in [left.reg, right.reg].into_iter().enumerate() {
        let source = regs.v[reg];
        for i in 0..pairs {
            let pair = source >> (2 * i * dst.lane);
            let a = pair & mask;
            let b = (pair >> dst.lane) & mask;
            let value = match ins.opcode {
                Opcode::UMINP => a.min(b),
                Opcode::UMAXP => a.max(b),
                Opcode::ADDP => (a + b) & mask,
                _ => return false,
            };
            result |= value << ((half as u32 * pairs + i) * dst.lane);
        }
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn shift_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let shift = match ins.operands[2] {
        Operand::Imm16(n) => n as u32,
        Operand::Immediate(n) => n,
        _ => return false,
    };
    let value = emu.regs_aarch64().v[src.reg];
    let mask = lane_mask(dst.lane);
    let mut result = 0;
    for i in 0..dst.bits / dst.lane {
        let pos = i * dst.lane;
        let lane = (value >> pos) & mask;
        let old = (emu.regs_aarch64().v[dst.reg] >> pos) & mask;
        let shifted = match ins.opcode {
            Opcode::USHR => lane >> shift,
            Opcode::SHL => (lane << shift) & mask,
            Opcode::SRI => (old & !(mask >> shift)) | (lane >> shift),
            Opcode::SLI => (old & lane_mask(shift)) | ((lane << shift) & mask),
            _ => return false,
        };
        result |= shifted << pos;
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn narrow_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let lhs = regs.v[src.reg];
    let (rhs, shift) = match ins.operands[2] {
        Operand::Nothing => (0, 0),      // XTN
        Operand::Immediate(n) => (0, n), // SHRN
        Operand::Imm16(n) => (0, n as u32),
        operand => {
            let Some(other) = Vector::decode(operand) else {
                return false;
            };
            (regs.v[other.reg], dst.lane) // ADDHN takes the high half of each sum.
        }
    };
    const FPSR_QC: u64 = 1 << 27;
    let mask = lane_mask(dst.lane);
    let signed_max = (mask >> 1) as i128;
    let saturation = match ins.opcode {
        Opcode::SQXTN | Opcode::SQXTN2 => Some((true, -signed_max - 1, signed_max)),
        Opcode::SQXTUN | Opcode::SQXTUN2 => Some((true, 0, mask as i128)),
        Opcode::UQXTN | Opcode::UQXTN2 => Some((false, 0, mask as i128)),
        _ => None,
    };
    let mut result = 0;
    let mut clipped = false;
    for i in 0..dst.bits.min(64) / dst.lane {
        let pos = i * src.lane;
        let a = (lhs >> pos) & lane_mask(src.lane);
        let value = if let Some((signed, min, max)) = saturation {
            let extension = u128::BITS - src.lane;
            let number = if signed {
                ((a << extension) as i128) >> extension
            } else {
                a as i128
            };
            let limited = number.clamp(min, max);
            clipped |= limited != number;
            limited as u128
        } else {
            let b = (rhs >> pos) & lane_mask(src.lane);
            (a + b) >> shift
        };
        result |= (value & mask) << (i * dst.lane);
    }
    if dst.bits == 128 {
        result = (result << 64) | (regs.v[dst.reg] & lane_mask(64));
    }
    let regs = emu.regs_aarch64_mut();
    regs.v[dst.reg] = result;
    if clipped {
        regs.fpsr |= FPSR_QC;
    }
    true
}

fn widening_arithmetic(emu: &mut Emu, ins: &Instruction) -> bool {
    let [Some(dst), Some(left), Some(right)] =
        [ins.operands[0], ins.operands[1], ins.operands[2]].map(Vector::decode)
    else {
        return false;
    };
    let high = matches!(
        ins.opcode,
        Opcode::UADDL2 | Opcode::UADDW2 | Opcode::UMLAL2 | Opcode::UMULL2
    );
    let regs = emu.regs_aarch64();
    let source = |src: &Vector| {
        let value = regs.v[src.reg];
        if high && src.lane < dst.lane {
            value >> 64
        } else {
            value
        }
    };
    let a = source(&left);
    let b = source(&right);
    let mut result = 0;
    for i in 0..dst.bits / dst.lane {
        let x = (a >> (i * left.lane)) & lane_mask(left.lane);
        let y = (b >> (i * right.lane)) & lane_mask(right.lane);
        let shift = i * dst.lane;
        let mask = lane_mask(dst.lane);
        let value = match ins.opcode {
            Opcode::UMULL | Opcode::UMULL2 => x * y,
            Opcode::UMLAL | Opcode::UMLAL2 => x * y + ((regs.v[dst.reg] >> shift) & mask),
            _ => x + y,
        };
        result |= (value & mask) << shift;
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn widen_lanes(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Some(dst), Some(src)) = (
        Vector::decode(ins.operands[0]),
        Vector::decode(ins.operands[1]),
    ) else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let source = if matches!(ins.opcode, Opcode::SHLL2 | Opcode::SSHLL2 | Opcode::USHLL2) {
        regs.v[src.reg] >> 64
    } else {
        regs.v[src.reg]
    };
    let shift = match ins.opcode {
        Opcode::SHLL | Opcode::SHLL2 => src.lane,
        _ => match ins.operands[2] {
            Operand::Immediate(n) => n,
            Operand::Imm16(n) => n as u32,
            _ => return false,
        },
    };
    let mut result = 0;
    for i in 0..128 / dst.lane {
        let lane = (source >> (i * src.lane)) & lane_mask(src.lane);
        let signed = matches!(ins.opcode, Opcode::SSHLL | Opcode::SSHLL2);
        let lane = if signed && lane & (1 << (src.lane - 1)) != 0 {
            lane | !lane_mask(src.lane)
        } else {
            lane
        };
        let lane = (lane << shift) & lane_mask(dst.lane);
        result |= lane << (i * dst.lane);
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn extract_vector(emu: &mut Emu, ins: &Instruction) -> bool {
    let [Some(dst), Some(left), Some(right)] =
        [ins.operands[0], ins.operands[1], ins.operands[2]].map(Vector::decode)
    else {
        return false;
    };
    let Operand::Imm16(index) = ins.operands[3] else {
        return false;
    };
    let width = (dst.bits / 8) as usize;
    let index = index as usize;
    if index >= width {
        return false;
    }
    let regs = emu.regs_aarch64();
    let first = regs.v[left.reg].to_le_bytes();
    let second = regs.v[right.reg].to_le_bytes();
    let mut result = [0; 16];
    let split = width - index;
    result[..split].copy_from_slice(&first[index..width]);
    result[split..width].copy_from_slice(&second[..index]);
    emu.regs_aarch64_mut().v[dst.reg] = u128::from_le_bytes(result);
    true
}

fn permute_pairs(emu: &mut Emu, ins: &Instruction) -> bool {
    let [Some(dst), Some(left), Some(right)] =
        [ins.operands[0], ins.operands[1], ins.operands[2]].map(Vector::decode)
    else {
        return false;
    };
    let regs = emu.regs_aarch64();
    let pairs = dst.bits / dst.lane / 2;
    let mask = lane_mask(dst.lane);
    let mut result = 0;
    for i in 0..pairs {
        let (source, low, high) = match ins.opcode {
            Opcode::ZIP1 => (i, 2 * i, 2 * i + 1),
            Opcode::ZIP2 => (i + pairs, 2 * i, 2 * i + 1),
            Opcode::UZP1 => (2 * i, i, i + pairs),
            Opcode::UZP2 => (2 * i + 1, i, i + pairs),
            _ => return false,
        };
        let pos = source * dst.lane;
        result |= ((regs.v[left.reg] >> pos) & mask) << (low * dst.lane);
        result |= ((regs.v[right.reg] >> pos) & mask) << (high * dst.lane);
    }
    emu.regs_aarch64_mut().v[dst.reg] = result;
    true
}

fn vector_immediate(emu: &mut Emu, ins: &Instruction) -> bool {
    let Some(dst) = Vector::decode(ins.operands[0]) else {
        return false;
    };
    let lane = match ins.operands[1] {
        Operand::Immediate(value) => value as u128,
        Operand::Imm64(value) => value as u128,
        Operand::ImmShift(value, shift) => (value as u128) << shift,
        Operand::ImmShiftMSL(value, shift) => (value as u128) << shift | lane_mask(shift as u32),
        _ => return false,
    };
    let immediate = dst.broadcast(lane);
    let old = emu.regs_aarch64().v[dst.reg];
    let value = match ins.opcode {
        Opcode::MOVI => immediate,
        Opcode::MVNI => !immediate,
        Opcode::ORR => old | immediate,
        Opcode::BIC => old & !immediate,
        _ => return false,
    };
    emu.regs_aarch64_mut().v[dst.reg] = value & lane_mask(dst.bits);
    true
}

fn exec_dup(emu: &mut Emu, ins: &Instruction) -> bool {
    let Some(dst) = Vector::decode(ins.operands[0]) else {
        return false;
    };
    let source = match ins.operands[1] {
        Operand::Register(..) => read_reg(emu, &ins.operands[1]) as u128,
        Operand::SIMDRegisterElementsLane(_, reg, size, index) => {
            let shift = index as u32 * dst.lane;
            if elem_bits(size) != dst.lane || shift >= u128::BITS {
                return false;
            }
            emu.regs_aarch64().v[reg as usize] >> shift
        }
        _ => return false,
    };
    emu.regs_aarch64_mut().v[dst.reg] = dst.broadcast(source);
    true
}

fn exec_fmov(emu: &mut Emu, ins: &Instruction) -> bool {
    match (&ins.operands[0], &ins.operands[1]) {
        (Operand::SIMDRegister(_, rd), Operand::SIMDRegister(_, rn)) => {
            emu.regs_aarch64_mut().v[*rd as usize] = emu.regs_aarch64().v[*rn as usize];
        }
        (Operand::SIMDRegister(sz, rd), Operand::Register(_, rn)) => {
            let val = emu.regs_aarch64().get_x(*rn as usize);
            let v = if matches!(sz, SIMDSizeCode::D) {
                val as u128
            } else {
                (val & 0xffffffff) as u128
            };
            emu.regs_aarch64_mut().v[*rd as usize] = v;
        }
        (Operand::SIMDRegister(..), Operand::ImmediateDouble(v)) => {
            return write_fp(emu, &ins.operands[0], *v);
        }
        (Operand::Register(_, rd), Operand::SIMDRegister(sz, rn)) => {
            let v = emu.regs_aarch64().v[*rn as usize];
            let val = if matches!(sz, SIMDSizeCode::D) {
                v as u64
            } else {
                (v & 0xffffffff) as u64
            };
            emu.regs_aarch64_mut().set_x(*rd as usize, val);
        }
        _ => {}
    }
    true
}

fn elem_bits(sz: SIMDSizeCode) -> u32 {
    match sz {
        SIMDSizeCode::B => 8,
        SIMDSizeCode::H => 16,
        SIMDSizeCode::S => 32,
        SIMDSizeCode::D => 64,
        SIMDSizeCode::Q => 128,
    }
}

fn lane_mask(bits: u32) -> u128 {
    if bits >= 128 {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    }
}

/// UMOV Rd, Vn.T[i]: zero-extend one vector element into a GPR.
fn exec_umov(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Operand::Register(_, rd), Operand::SIMDRegisterElementsLane(_, rn, sz, lane)) =
        (ins.operands[0], ins.operands[1])
    else {
        return false;
    };
    let bits = elem_bits(sz);
    let v = (emu.regs_aarch64().v[rn as usize] >> (bits * lane as u32)) & lane_mask(bits);
    let size = if bits == 64 { SizeCode::X } else { SizeCode::W };
    write_reg(emu, &Operand::Register(size, rd), v as u64);
    true
}

/// INS Vd.T[i], Rn | Vn.T[j]: replace one vector element.
fn exec_ins(emu: &mut Emu, ins: &Instruction) -> bool {
    let Operand::SIMDRegisterElementsLane(_, rd, sz, lane) = ins.operands[0] else {
        return false;
    };
    let bits = elem_bits(sz);
    let val = match ins.operands[1] {
        Operand::Register(_, rn) => emu.regs_aarch64().get_x(rn as usize) as u128,
        Operand::SIMDRegisterElementsLane(_, rn, _, src_lane) => {
            emu.regs_aarch64().v[rn as usize] >> (bits * src_lane as u32)
        }
        _ => return false,
    };
    let shift = bits * lane as u32;
    let mask = lane_mask(bits) << shift;
    let old = emu.regs_aarch64().v[rd as usize];
    emu.regs_aarch64_mut().v[rd as usize] = (old & !mask) | ((val << shift) & mask);
    true
}

/// NOT/MVN Vd.T, Vn.T: bitwise invert (64-bit forms clear the upper half).
fn exec_not(emu: &mut Emu, ins: &Instruction) -> bool {
    let (Operand::SIMDRegisterElements(q, rd, _), Operand::SIMDRegisterElements(_, rn, _)) =
        (ins.operands[0], ins.operands[1])
    else {
        return false;
    };
    let width = if matches!(q, SIMDSizeCode::Q) {
        128
    } else {
        64
    };
    emu.regs_aarch64_mut().v[rd as usize] = !emu.regs_aarch64().v[rn as usize] & lane_mask(width);
    true
}
