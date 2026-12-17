//! x86-family host-side calling-convention helpers.
//!
//! `call32`, Microsoft x64 `call64`, and System V `linux_call64` are the
//! three typed entry points used by the loader and the C/Python bindings.

use crate::api::abi::unix::{SYSTEM_V_REGISTER_ARGS, SYSTEM_V_STACK_ALIGNMENT};
use crate::api::abi::windows::{X64_REGISTER_ARGS, X64_STACK_ALIGNMENT};
use crate::emu::Emu;
use crate::err::MwemuError;

const X64_STACK_SLOT_SIZE: u64 = size_of::<u64>() as u64;

impl Emu {
    /// Align the stack before CALL, so the callee sees the return address below the arguments.
    fn align_system_v_stack<T>(&mut self, spilled: &[T]) -> Result<(), MwemuError> {
        let sp = self.sp();
        let args = sp
            .checked_sub(size_of_val(spilled) as u64)
            .ok_or_else(|| MwemuError::new("invalid System V stack"))?;
        self.set_sp(sp - args % SYSTEM_V_STACK_ALIGNMENT);
        Ok(())
    }

    /// Call a 32-bit function with stack arguments.
    pub fn call32(&mut self, addr: u64, args: &[u32]) -> Result<u32, MwemuError> {
        self.check_host_call()?;
        if addr == self.regs().get_eip() {
            if addr == 0 {
                return Err(MwemuError::new(
                    "return address reached after starting the call32, change eip.",
                ));
            } else {
                self.regs_mut().rip = 0;
            }
        }
        let orig_stack = self.regs().get_esp();
        if self.os.is_linux() {
            self.align_system_v_stack(args)?;
        }
        for &arg in args.iter().rev() {
            if !self.stack_push32(arg) {
                return Err(MwemuError::new("cannot push x86 argument"));
            }
        }
        let ret_addr = self.regs().get_eip();
        if !self.stack_push32(ret_addr as u32) {
            return Err(MwemuError::new("cannot push x86 return address"));
        }
        self.regs_mut().set_eip(addr);
        self.run_host_call(ret_addr)?;
        self.regs_mut().set_esp(orig_stack);
        Ok(self.regs().get_eax() as u32)
    }

    /// Call a function using the Microsoft x64 integer/pointer calling convention.
    /// Arguments use RCX, RDX, R8, R9, then stack slots above the shadow space.
    /// Restores RSP after a normal return; an execution error or early stop leaves
    /// the guest state at the failure point. Floating-point/aggregate arguments
    /// need a typed ABI adapter and are not marshalled by this interface.
    pub fn call64(&mut self, addr: u64, args: &[u64]) -> Result<u64, MwemuError> {
        self.check_host_call()?;
        let ret_addr = if addr == self.regs().rip {
            if addr == 0 {
                return Err(MwemuError::new(
                    "return address reached after starting the call64, change rip.",
                ));
            }
            0
        } else {
            self.regs().rip
        };

        let orig_stack = self.regs().rsp;
        self.prepare_call64(addr, args, ret_addr)?;
        self.run_host_call(ret_addr)?;
        self.regs_mut().rsp = orig_stack;
        Ok(self.regs().rax)
    }

    pub(crate) fn prepare_call64(
        &mut self,
        addr: u64,
        args: &[u64],
        ret_addr: u64,
    ) -> Result<(), MwemuError> {
        let orig_stack = self.regs().rsp;
        let payload_size = (args.len().max(X64_REGISTER_ARGS) as u64)
            .checked_mul(X64_STACK_SLOT_SIZE)
            .ok_or_else(|| MwemuError::new("call64 frame size overflow"))?;
        let unaligned_sp = orig_stack
            .checked_sub(payload_size)
            .ok_or_else(|| MwemuError::new("call64 stack underflow"))?;
        let padding = unaligned_sp % X64_STACK_ALIGNMENT;
        unaligned_sp
            .checked_sub(padding + X64_STACK_SLOT_SIZE)
            .ok_or_else(|| MwemuError::new("call64 stack underflow"))?;

        self.regs_mut().rsp = orig_stack - padding;
        // Push high addresses first: stack arguments, shadow slots, return address.
        let values = args
            .iter()
            .skip(X64_REGISTER_ARGS)
            .rev()
            .copied()
            .chain([0; X64_REGISTER_ARGS])
            .chain([ret_addr]);
        for value in values {
            if !self.stack_push64(value) {
                let address = self.regs().rsp;
                self.regs_mut().rsp = orig_stack;
                return Err(MwemuError::new(&format!(
                    "cannot write call64 frame at 0x{address:x}"
                )));
            }
        }

        let regs = self.regs_mut();
        for (register, &value) in [&mut regs.rcx, &mut regs.rdx, &mut regs.r8, &mut regs.r9]
            .into_iter()
            .zip(args)
        {
            *register = value;
        }

        self.regs_mut().rip = addr;
        Ok(())
    }

    /// Call a System V AMD64 function with integer or pointer arguments.
    pub fn linux_call64(&mut self, addr: u64, args: &[u64]) -> Result<u64, MwemuError> {
        self.check_host_call()?;
        if addr == self.regs().rip {
            if addr == 0 {
                return Err(MwemuError::new(
                    "return address reached after starting the call64, change rip.",
                ));
            } else {
                self.regs_mut().rip = 0;
            }
        }

        let regs = self.regs_mut();
        let registers = [
            &mut regs.rdi,
            &mut regs.rsi,
            &mut regs.rdx,
            &mut regs.rcx,
            &mut regs.r8,
            &mut regs.r9,
        ];
        for (reg, &value) in registers.into_iter().zip(args) {
            *reg = value;
        }

        let orig_stack = self.sp();
        let spilled = &args[args.len().min(SYSTEM_V_REGISTER_ARGS)..];
        let ret_addr = self.pc();
        self.align_system_v_stack(spilled)?;
        for &arg in spilled.iter().rev() {
            if !self.stack_push64(arg) {
                return Err(MwemuError::new("cannot push System V argument"));
            }
        }
        if !self.stack_push64(ret_addr) {
            return Err(MwemuError::new("cannot push System V return address"));
        }
        self.set_pc(addr);
        self.run_host_call(ret_addr)?;
        self.set_sp(orig_stack);
        Ok(self.regs().rax)
    }
}
