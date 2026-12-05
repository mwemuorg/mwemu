use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu;
use crate::winapi::helper::read_tick_count;

pub fn GetTickCount64(emu: &mut emu::Emu) {
    let call = WinApi(Stdcall);
    log_red!(emu, "kernel32!GetTickCount64");
    // ULONGLONG comes back in edx:eax
    let tick = read_tick_count(emu);
    call.set_return(emu, tick & 0xffff_ffff);
    emu.regs_mut().rdx = tick >> 32;
    call.cleanup_args(emu, 0);
}
