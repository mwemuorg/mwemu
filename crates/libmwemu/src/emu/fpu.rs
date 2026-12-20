use iced_x86::{Instruction, MemorySize, OpKind};

use crate::fpu::{FPU_INVALID_OPERATION, f80::F80};

// The rounding control field of a control word that chops.
const ROUND_TOWARD_ZERO: u16 = 3 << 10;
use crate::{emu::Emu, fpu::FPU, threading::context::ArchThreadState};

#[expect(
    clippy::unreachable,
    reason = "The x86 state accessors require an x86 thread"
)]
impl Emu {
    pub fn sync_fpu_ip(&mut self) {
        let rip = self.regs().rip;
        if let ArchThreadState::X86 { fpu, .. } = &mut self.threads[self.current_thread_id].arch {
            fpu.set_ip(rip);
        }
    }

    /// Reads the memory operand of an x87 arithmetic instruction. Every source
    /// format converts to the extended format exactly.
    pub(crate) fn x87_memory_operand(&mut self, ins: &Instruction) -> Option<F80> {
        let bits = self.get_operand_value(ins, 0, true)?;
        let value = match ins.memory_size() {
            MemorySize::Float32 => f64::from(f32::from_bits(bits as u32)),
            MemorySize::Float64 => f64::from_bits(bits),
            MemorySize::Int16 => f64::from(bits as u16 as i16),
            MemorySize::Int32 => f64::from(bits as u32 as i32),
            _ => return None,
        };
        let mut operand = F80::new();
        operand.set_f64(value);
        Some(operand)
    }

    /// Stores ST(0) in the destination of FST or FSTP. A narrower memory format
    /// is rounded once, with the control word's rounding mode.
    pub(crate) fn x87_store_st0(&mut self, ins: &Instruction) -> bool {
        let value = self.fpu_mut().get_st_f80_copy(0);
        let control = self.fpu().get_ctrl();
        if ins.op_kind(0) == OpKind::Register {
            let index = self.fpu().reg_to_id(ins.op_register(0));
            self.fpu_mut().set_st_u80(index, value.get());
            return true;
        }
        match ins.memory_size() {
            MemorySize::Float32 => {
                self.set_operand_value(ins, 0, value.to_f32_bits(control).into())
            }
            MemorySize::Float64 => self.set_operand_value(ins, 0, value.to_f64_bits(control)),
            MemorySize::Float80 => {
                let Some(address) = self.get_operand_value(ins, 0, false) else {
                    return false;
                };
                self.write_instruction_bytes(address, &mut value.get_bytes())
            }
            _ => false,
        }
    }

    /// Stores ST(0) in the integer destination of FIST, FISTP or FISTTP, which
    /// truncates whatever the rounding mode. A value that does not fit stores
    /// the integer indefinite and raises invalid operation.
    pub(crate) fn x87_store_integer(&mut self, ins: &Instruction, truncate: bool) -> bool {
        let width = self.get_operand_sz(ins, 0);
        if !matches!(width, 16 | 32 | 64) {
            return false;
        }
        let value = self.fpu_mut().get_st_f80_copy(0);
        let control = if truncate {
            ROUND_TOWARD_ZERO
        } else {
            self.fpu().get_ctrl()
        };
        let integer = value.signed_integer(width, control);
        let bits = integer.map_or(1u64 << (width - 1), |n| n as u64);
        if !self.set_operand_value(ins, 0, bits) {
            return false;
        }
        if integer.is_none() {
            self.fpu_mut().status |= FPU_INVALID_OPERATION;
        }
        true
    }

    pub fn fpu(&self) -> &FPU {
        match &self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { fpu, .. } => fpu,
            _ => unreachable!("fpu() called on aarch64 emu"),
        }
    }

    pub fn fpu_mut(&mut self) -> &mut FPU {
        match &mut self.threads[self.current_thread_id].arch {
            ArchThreadState::X86 { fpu, .. } => fpu,
            _ => unreachable!("fpu_mut() called on aarch64 emu"),
        }
    }
}
