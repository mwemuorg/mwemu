use crate::api::abi::windows::{WindowsAbi, WindowsAbi::WinInterrupt};
use crate::api::windows::common::ntdll;
use crate::api::windows::policy;
use crate::emu::Emu;
use crate::syscall::windows;
use crate::winapi::common::nt_api::NtApi;

pub fn gateway(emu: &mut Emu) {
    dispatch_service(emu, emu.regs().get_eax(), WinInterrupt);
}

pub(crate) fn dispatch_service(emu: &mut Emu, number: u64, call: WindowsAbi) {
    // The INT 0x80 compatibility path has no established parameter layout.
    let name = if call == WinInterrupt {
        None
    } else {
        emu.syscall_name_by_real.get(&number).cloned()
    }
    .unwrap_or_else(|| format!("syscall 0x{number:x}"));
    windows::dispatch(emu, "ntdll", number, &name, |emu| {
        if call != WinInterrupt
            && let Some(service) = NtApi::resolve(&name)
        {
            if service == NtApi::NtManageHotPatch {
                service.layout(call).invoke(emu, ntdll::manage_hot_patch);
                return;
            }
            if service.invoke(emu, call) {
                return;
            }
        }
        policy::unsupported_with_abi(emu, "ntdll", &name, emu.pc(), call);
    });
}
