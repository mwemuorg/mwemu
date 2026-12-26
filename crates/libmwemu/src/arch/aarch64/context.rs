//! Windows ARM64_NT_CONTEXT layout for suspended guest execution.

use super::regs::RegsAarch64;
use crate::maps::Maps;
use crate::windows::constants::exceptions::*;

pub(crate) struct ContextArm64;

impl ContextArm64 {
    pub(crate) const SIZE: u64 = 0x390;
    const CPSR: u64 = 0x04;
    pub(crate) const X: u64 = 0x08;
    pub(crate) const SP: u64 = 0x100;
    pub(crate) const PC: u64 = 0x108;
    pub(crate) const V: u64 = 0x110;
    const FPCR: u64 = 0x310;
    const FPSR: u64 = 0x314;
    const TEB: usize = 18;
    pub(crate) const FP: usize = 29;
    pub(crate) const LR: usize = 30;

    pub(crate) fn capture(maps: &mut Maps, base: u64, regs: &RegsAarch64) -> bool {
        if !maps.validate_write_range(base, Self::SIZE) {
            return false;
        }
        let integer = regs.x.iter().enumerate().all(|(index, &value)| {
            maps.write_qword(
                base + Self::X + index as u64 * size_of::<u64>() as u64,
                value,
            )
        });
        let vector = regs.v.iter().enumerate().all(|(index, &value)| {
            maps.write_128bits_le(
                base + Self::V + index as u64 * size_of::<u128>() as u64,
                value,
            )
        });
        integer
            && vector
            && maps.write_dword(base, CONTEXT_ARM64_FULL)
            && maps.write_dword(base + Self::CPSR, regs.nzcv.as_u64() as u32)
            && maps.write_qword(base + Self::SP, regs.sp)
            && maps.write_qword(base + Self::PC, regs.pc)
            && maps.write_dword(base + Self::FPCR, regs.fpcr as u32)
            && maps.write_dword(base + Self::FPSR, regs.fpsr as u32)
    }

    pub(crate) fn restore(maps: &Maps, base: u64, mut regs: RegsAarch64) -> Option<RegsAarch64> {
        base.checked_add(Self::SIZE)?;
        let flags = maps.read_dword(base)?;
        if flags & CONTEXT_ARM64_CONTROL == CONTEXT_ARM64_CONTROL {
            regs.nzcv
                .from_u64(maps.read_dword(base + Self::CPSR)? as u64);
            for index in [Self::FP, Self::LR] {
                regs.x[index] =
                    maps.read_qword(base + Self::X + index as u64 * size_of::<u64>() as u64)?;
            }
            regs.sp = maps.read_qword(base + Self::SP)?;
            regs.pc = maps.read_qword(base + Self::PC)?;
        }
        if flags & CONTEXT_ARM64_INTEGER == CONTEXT_ARM64_INTEGER {
            for (index, value) in regs.x[..Self::FP].iter_mut().enumerate() {
                // Windows reserves X18 for the thread environment block.
                if index != Self::TEB {
                    *value =
                        maps.read_qword(base + Self::X + index as u64 * size_of::<u64>() as u64)?;
                }
            }
        }
        if flags & CONTEXT_ARM64_FLOATING_POINT == CONTEXT_ARM64_FLOATING_POINT {
            regs.fpcr = maps.read_dword(base + Self::FPCR)? as u64;
            regs.fpsr = maps.read_dword(base + Self::FPSR)? as u64;
            for (index, value) in regs.v.iter_mut().enumerate() {
                *value =
                    maps.read_128bits_le(base + Self::V + index as u64 * size_of::<u128>() as u64)?;
            }
        }
        Some(regs)
    }
}
