//! AArch64 AAPCS64 calling-convention helper.

use crate::api::abi::ARM64_REGISTER_ARGS;
use crate::emu::Emu;
use crate::err::MwemuError;

const STACK_ALIGNMENT: u64 = 16;
const LINK_REGISTER: usize = 30;

/// Call a 64-bit function using AArch64 AAPCS64 calling convention.
/// Args in x0-x7, return value in x0, LR = return address.
pub fn aarch64_call64(emu: &mut Emu, addr: u64, args: &[u64]) -> Result<u64, MwemuError> {
    emu.check_host_call()?;
    let current_pc = emu.pc();
    if addr == current_pc {
        if addr == 0 {
            return Err(MwemuError::new(
                "return address reached after starting aarch64_call64, change pc.",
            ));
        } else {
            emu.set_pc(0);
        }
    }

    if args.len() > ARM64_REGISTER_ARGS {
        log::warn!("aarch64_call64: more than {ARM64_REGISTER_ARGS} args not yet supported");
    }

    // A nested guest callback borrows the caller's stack and link register.
    let orig_sp = emu.sp();
    let orig_lr = emu.regs_aarch64().x[LINK_REGISTER];
    let ret_addr = emu.pc();
    emu.prepare_aarch64_call(addr, args, ret_addr);

    let result = emu.run_host_call(ret_addr);
    emu.regs_aarch64_mut().sp = orig_sp;
    emu.regs_aarch64_mut().x[LINK_REGISTER] = orig_lr;
    result?;
    Ok(emu.regs_aarch64().x[0])
}

impl Emu {
    pub(crate) fn prepare_aarch64_call(&mut self, entry: u64, args: &[u64], return_to: u64) {
        let regs = self.regs_aarch64_mut();
        let count = args.len().min(ARM64_REGISTER_ARGS);
        regs.x[..count].copy_from_slice(&args[..count]);
        regs.sp &= !(STACK_ALIGNMENT - 1);
        regs.x[LINK_REGISTER] = return_to;
        self.set_pc(entry);
    }

    /// AArch64 AAPCS64 host-side call helper.
    pub fn aarch64_call64(&mut self, addr: u64, args: &[u64]) -> Result<u64, MwemuError> {
        aarch64_call64(self, addr, args)
    }
}
