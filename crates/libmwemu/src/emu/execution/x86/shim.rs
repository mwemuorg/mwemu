use super::Emu;
use crate::err::MwemuError;
use crate::winapi::catalog::{KernelBase, User32, WindowsApi};
use crate::winapi::winapi64::kernel32::resolve_api_name_in_module;
use crate::windows::constants::memory::LIBS64_MIN;

const SHIMS: [WindowsApi; 4] = [
    KernelBase::LoadLibraryA,
    KernelBase::GetProcAddress,
    KernelBase::GetProcAddressForCaller,
    User32::MessageBoxA,
];

impl Emu {
    #[inline]
    pub(super) fn try_api_shim(&mut self) -> Result<bool, MwemuError> {
        let pc = self.pc();
        if pc < LIBS64_MIN {
            return Ok(false);
        }
        let addresses = match self.export_indexes.shim_addresses {
            Some(addresses) => addresses,
            None => self.resolve_shims(),
        };
        let Some(index) = addresses.iter().position(|&addr| addr == pc) else {
            return Ok(false);
        };
        let api = SHIMS[index];
        api.invoke(self);
        self.check_api_stop()?;
        let ret = self.stack_pop64(false).ok_or_else(|| {
            MwemuError::new("cannot read the return address of a Windows API shim")
        })?;
        log::trace!(
            "{}!{} shim result={:#x} return={ret:#x}",
            api.library.name(),
            api.name,
            self.regs().rax
        );
        self.regs_mut().rip = ret;
        self.pos += 1;
        Ok(true)
    }

    fn resolve_shims(&mut self) -> [u64; SHIMS.len()] {
        let addresses =
            SHIMS.map(|api| resolve_api_name_in_module(self, api.library.name(), api.name));
        self.export_indexes.shim_addresses = Some(addresses);
        addresses
    }
}
