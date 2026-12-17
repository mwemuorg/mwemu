//! Unix function-hook conventions; syscall entry is a separate adapter.

use serde::{Deserialize, Serialize};

use crate::api::abi::{
    self, ARM64_REGISTER_ARGS, ArgumentFault, BYTE_BYTES, CallFrame, DWORD_BYTES, QWORD_BYTES,
    WORD_BYTES, set_integer_return, set_u64_return,
};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::threading::context::ThreadContext;

pub(crate) const SYSTEM_V_REGISTER_ARGS: usize = 6;
pub(crate) const SYSTEM_V_STACK_ALIGNMENT: u64 = 16;

/// i386 cdecl, System V AMD64 and the supported AAPCS64 register arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnixApi;

/// Integer variadic arguments; floating-point and aggregate classification
/// still require a signature-aware adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariadicConvention {
    SystemV,
    Darwin,
}

pub type ArgumentError = abi::ArgumentError<UnixApi>;

impl UnixApi {
    /// Forward main's return value as the first argument of the exit hook.
    pub fn enter_exit(self, emu: &mut Emu, status: u64) {
        if emu.cfg.arch.is_aarch64() {
            emu.regs_aarch64_mut().x[0] = status;
        } else {
            emu.regs_mut().rdi = status;
        }
    }

    pub(crate) fn word_size(self, emu: &Emu) -> usize {
        if emu.cfg.arch.is_64bits() {
            QWORD_BYTES
        } else {
            DWORD_BYTES
        }
    }

    pub(crate) fn word_bits(self, emu: &Emu) -> u32 {
        if emu.cfg.arch.is_64bits() {
            u64::BITS
        } else {
            u32::BITS
        }
    }

    pub(crate) fn size_max(self, emu: &Emu) -> u64 {
        if emu.cfg.arch.is_64bits() {
            u64::MAX
        } else {
            u32::MAX as u64
        }
    }

    pub(crate) fn long_max(self, emu: &Emu) -> u64 {
        self.size_max(emu) >> 1
    }

    /// A pointer or size_t occupies one guest word. On i386 indices count stack words.
    pub fn arg(self, emu: &Emu, index: usize) -> Result<u64, ArgumentError> {
        self.integer_arg(emu, index, self.word_size(emu))
    }

    /// Convert a guest size_t only when a host slice length is needed.
    pub(crate) fn arg_size(self, emu: &Emu, index: usize) -> Result<usize, ArgumentError> {
        usize::try_from(self.arg(emu, index)?).map_err(|_| {
            CallFrame::new(emu, self).error(
                index,
                self.word_size(emu),
                None,
                ArgumentFault::AddressOverflow,
            )
        })
    }

    pub fn arg_long(self, emu: &Emu, index: usize) -> Result<i64, ArgumentError> {
        if emu.cfg.arch.is_64bits() {
            self.arg_i64(emu, index)
        } else {
            self.arg_i32(emu, index).map(i64::from)
        }
    }

    pub fn arg_u8(self, emu: &Emu, index: usize) -> Result<u8, ArgumentError> {
        self.integer_arg(emu, index, BYTE_BYTES)
            .map(|value| value as u8)
    }

    pub fn arg_i8(self, emu: &Emu, index: usize) -> Result<i8, ArgumentError> {
        self.integer_arg(emu, index, BYTE_BYTES)
            .map(|value| value as i8)
    }

    pub fn arg_u16(self, emu: &Emu, index: usize) -> Result<u16, ArgumentError> {
        self.integer_arg(emu, index, WORD_BYTES)
            .map(|value| value as u16)
    }

    pub fn arg_i16(self, emu: &Emu, index: usize) -> Result<i16, ArgumentError> {
        self.integer_arg(emu, index, WORD_BYTES)
            .map(|value| value as i16)
    }

    pub fn arg_u32(self, emu: &Emu, index: usize) -> Result<u32, ArgumentError> {
        self.integer_arg(emu, index, DWORD_BYTES)
            .map(|value| value as u32)
    }

    pub fn arg_i32(self, emu: &Emu, index: usize) -> Result<i32, ArgumentError> {
        self.integer_arg(emu, index, DWORD_BYTES)
            .map(|value| value as i32)
    }

    pub fn arg_u64(self, emu: &Emu, index: usize) -> Result<u64, ArgumentError> {
        self.integer_arg(emu, index, QWORD_BYTES)
    }

    pub fn arg_i64(self, emu: &Emu, index: usize) -> Result<i64, ArgumentError> {
        self.integer_arg(emu, index, QWORD_BYTES)
            .map(|value| value as i64)
    }

    fn integer_arg(self, emu: &Emu, index: usize, size: usize) -> Result<u64, ArgumentError> {
        let frame = CallFrame::new(emu, self);
        if emu.cfg.arch == Arch::X86 {
            return frame.stack_arg(index, index.checked_mul(DWORD_BYTES), size.max(DWORD_BYTES));
        }
        if emu.cfg.arch.is_aarch64() && index < ARM64_REGISTER_ARGS {
            return Ok(emu.regs_aarch64().x[index]);
        }
        if !emu.cfg.arch.is_x64() {
            // Unix ARM64 stack packing/varargs need a signature-aware adapter.
            // Preserve the former register-only boundary rather than assume x64 slots.
            return Err(frame.error(index, size, None, ArgumentFault::UnsupportedConvention));
        }
        let regs = emu.regs();
        let value = match index {
            0 => Some(regs.rdi),
            1 => Some(regs.rsi),
            2 => Some(regs.rdx),
            3 => Some(regs.rcx),
            4 => Some(regs.r8),
            5 => Some(regs.r9),
            _ => None,
        };
        if let Some(value) = value {
            return Ok(value);
        }
        let offset = (index - SYSTEM_V_REGISTER_ARGS).checked_mul(QWORD_BYTES);
        frame.stack_arg(index, offset, size)
    }

    pub fn integer_vararg(
        self,
        emu: &Emu,
        first: usize,
        number: usize,
        convention: VariadicConvention,
    ) -> Result<u64, ArgumentError> {
        let frame = CallFrame::new(emu, self);
        let index = first.checked_add(number).ok_or_else(|| {
            frame.error(
                usize::MAX,
                QWORD_BYTES,
                None,
                ArgumentFault::AddressOverflow,
            )
        })?;
        if emu.cfg.arch.is_aarch64() {
            let slot = match convention {
                VariadicConvention::Darwin => Some(number),
                VariadicConvention::SystemV => index.checked_sub(ARM64_REGISTER_ARGS),
            };
            if let Some(slot) = slot {
                return frame.stack_arg(index, slot.checked_mul(QWORD_BYTES), QWORD_BYTES);
            }
        }
        self.arg(emu, index)
    }

    /// i386 passes a variadic long long in two consecutive stack slots.
    pub(crate) fn next_vararg(
        self,
        emu: &Emu,
        first: usize,
        slot: &mut usize,
        convention: VariadicConvention,
        wide: bool,
    ) -> Result<u64, ArgumentError> {
        if wide && emu.cfg.arch == Arch::X86 {
            let index = first.checked_add(*slot).ok_or_else(|| {
                CallFrame::new(emu, self).error(
                    usize::MAX,
                    QWORD_BYTES,
                    None,
                    ArgumentFault::AddressOverflow,
                )
            })?;
            let value = self.arg_u64(emu, index)?;
            *slot += 2;
            Ok(value)
        } else {
            let value = self.integer_vararg(emu, first, *slot, convention)?;
            *slot += 1;
            Ok(value)
        }
    }

    /// The i386 syscall ABI borrows four callee-saved cdecl registers.
    pub(crate) fn invoke_syscall(
        self,
        emu: &mut Emu,
        number: u64,
        args: [u64; 6],
        dispatch: fn(&mut Emu, LinuxSyscall),
    ) -> Option<u64> {
        let syscall = LinuxSyscall::new(emu.cfg.arch);
        let context = (emu.processes.pid, emu.current_thread().id, emu.pc());
        let saved = (syscall.arch == Arch::X86).then(|| {
            let regs = emu.regs();
            [regs.rbx, regs.rsi, regs.rdi, regs.rbp]
        });
        syscall.enter(emu, number, args);
        dispatch(emu, syscall);
        if context != (emu.processes.pid, emu.current_thread().id, emu.pc()) {
            return None;
        }
        if let Some(registers) = saved {
            let regs = emu.regs_mut();
            [regs.rbx, regs.rsi, regs.rdi, regs.rbp] = registers;
        }
        Some(syscall.result(emu))
    }

    pub fn set_return(self, emu: &mut Emu, value: u64) {
        if emu.cfg.arch == Arch::X86 {
            emu.regs_mut().set_eax(value);
        } else {
            set_integer_return(emu, value);
        }
    }

    pub fn set_u64_return(self, emu: &mut Emu, value: u64) {
        set_u64_return(emu, value);
    }
}

/// The trap selects the syscall ABI. In particular, int 0x80 still uses
/// the i386 number and arguments in an x86-64 process.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinuxSyscall {
    pub arch: Arch,
}

impl LinuxSyscall {
    pub const fn new(arch: Arch) -> Self {
        Self { arch }
    }

    pub fn trap_size(self) -> u64 {
        match self.arch {
            Arch::X86 | Arch::X86_64 => 2, // int 0x80 or syscall without prefixes
            Arch::Aarch64 => 4,            // svc
        }
    }

    pub fn word_size(self) -> usize {
        if self.arch == Arch::X86 {
            DWORD_BYTES
        } else {
            QWORD_BYTES
        }
    }

    pub fn accessible(self, emu: &Emu, addr: u64, size: usize, permission: Permission) -> bool {
        size == 0
            || (addr != 0
                && addr
                    .checked_add(size as u64 - 1)
                    .is_some_and(|last| self.arch.is_64bits() || last <= u32::MAX as u64)
                && emu.maps.can_access_range(addr, size, permission))
    }

    pub fn read_word(self, emu: &Emu, address: u64) -> Option<u64> {
        if self.arch == Arch::X86 {
            emu.maps.read_dword(address).map(u64::from)
        } else {
            emu.maps.read_qword(address)
        }
    }

    pub fn write_word(self, emu: &mut Emu, address: u64, value: u64) -> bool {
        if self.arch == Arch::X86 {
            emu.maps.write_dword(address, value as u32)
        } else {
            emu.maps.write_qword(address, value)
        }
    }

    pub fn resume_child(self, thread: &mut ThreadContext, pc: u64, stack: u64) {
        match self.arch {
            Arch::Aarch64 => {
                let regs = thread.regs_aarch64_mut();
                regs.pc = pc;
                regs.x[0] = 0;
                if stack != 0 {
                    regs.sp = stack;
                }
            }
            Arch::X86 | Arch::X86_64 => {
                let regs = thread.regs_x86_mut();
                regs.rip = pc;
                regs.rax = 0;
                if stack != 0 {
                    regs.rsp = stack;
                }
            }
        }
    }

    pub fn number(self, emu: &Emu) -> u64 {
        match self.arch {
            Arch::X86 | Arch::X86_64 => emu.regs().get_eax(),
            Arch::Aarch64 => emu.regs_aarch64().x[8] as u32 as u64,
        }
    }

    pub fn args(self, emu: &Emu) -> [u64; 6] {
        match self.arch {
            Arch::X86 => {
                let regs = emu.regs();
                [
                    regs.get_ebx(),
                    regs.get_ecx(),
                    regs.get_edx(),
                    regs.get_esi(),
                    regs.get_edi(),
                    regs.get_ebp(),
                ]
            }
            Arch::X86_64 => {
                let regs = emu.regs();
                [regs.rdi, regs.rsi, regs.rdx, regs.r10, regs.r8, regs.r9]
            }
            Arch::Aarch64 => {
                let regs = emu.regs_aarch64();
                [
                    regs.x[0], regs.x[1], regs.x[2], regs.x[3], regs.x[4], regs.x[5],
                ]
            }
        }
    }

    /// Publish the libc syscall frame before the observer runs.
    pub fn enter(self, emu: &mut Emu, number: u64, args: [u64; 6]) {
        match self.arch {
            Arch::X86 => {
                let r = emu.regs_mut();
                r.set_eax(number);
                let [a, b, c, d, e, f] = args;
                r.set_ebx(a);
                r.set_ecx(b);
                r.set_edx(c);
                r.set_esi(d);
                r.set_edi(e);
                r.set_ebp(f);
            }
            Arch::X86_64 => {
                let r = emu.regs_mut();
                r.rax = number;
                [r.rdi, r.rsi, r.rdx, r.r10, r.r8, r.r9] = args;
            }
            Arch::Aarch64 => {
                let r = emu.regs_aarch64_mut();
                r.x[8] = number;
                r.x[..args.len()].copy_from_slice(&args);
            }
        }
    }

    pub fn result(self, emu: &Emu) -> u64 {
        match self.arch {
            Arch::X86 if !emu.cfg.arch.is_64bits() => emu.regs().get_eax() as i32 as i64 as u64,
            Arch::X86 | Arch::X86_64 => emu.regs().rax,
            Arch::Aarch64 => emu.regs_aarch64().x[0],
        }
    }

    pub fn set_result(self, emu: &mut Emu, result: Result<u64, u64>) {
        self.set_return(emu, result.unwrap_or_else(|errno| errno));
    }

    pub fn set_status(self, emu: &mut Emu, status: Result<(), u64>) {
        self.set_return(emu, status.err().unwrap_or(0));
    }

    pub fn set_return(self, emu: &mut Emu, value: u64) {
        // A 64-bit caller of int 0x80 sees the signed error in the whole register.
        if self.arch == Arch::X86 && !emu.cfg.arch.is_64bits() {
            emu.regs_mut().set_eax(value);
        } else {
            set_integer_return(emu, value);
        }
    }
}
