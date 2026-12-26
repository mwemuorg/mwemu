use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::memory::{pointer_size, read_guest_bytes};
use crate::winapi::continuation::Continuation;

mod strftime;
pub(crate) use strftime::strftime;

mod system;
pub(crate) use system::system;

mod _amsg_exit;
pub(crate) use _amsg_exit::_amsg_exit;

mod clock;
pub(crate) use clock::{clock, seconds};

pub fn __0exception__QAE_ABV0__Z(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let other = call.arg(emu, 1)?;
    log_api!(emu, "this={this:#x} other={other:#x}");
    // Copy the vtable and message pointers together, including overlapping objects.
    let length = (2 * pointer_size(emu)) as usize;
    let Some(fields) = read_guest_bytes(emu, other, length) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if !emu.maps.write_bytes(this, &fields) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(this))
}

pub(crate) fn __1type_info__UAE_XZ(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    log_api!(emu, "this={this:#x}");
    Ok(ApiExit::Void)
}

pub(crate) fn abort(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    emu.stop();
    Ok(ApiExit::Stopped)
}

pub(super) fn time_for_crt(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let narrow = matches!(runtime, Runtime::Msvcrt) && !emu.cfg.arch.is_64bits();
    seconds(emu, call, narrow)
}

pub(crate) fn eh_prolog(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The dispatcher consumed the return address. MSVC reuses its slot for saved EBP.
    const SLOT: u64 = size_of::<u32>() as u64;
    let handler = emu.regs().get_eax() as u32;
    let frame = [
        emu.seh() as u32,
        handler,
        u32::MAX,
        emu.regs().get_ebp() as u32,
    ];
    let size = frame.len() as u64 * SLOT;
    let Some(head) = emu.sp().checked_sub(size) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if !emu.maps.validate_write_range(head, size) {
        return Ok(ApiExit::bad_address(emu));
    }
    for (index, word) in frame.into_iter().enumerate() {
        if !emu.maps.write_dword(head + index as u64 * SLOT, word) {
            return Ok(ApiExit::bad_address(emu));
        }
    }
    let base = emu.sp() - SLOT;
    log_api!(emu, "handler={handler:#x} frame={head:#x}");
    Ok(ApiExit::resume(
        Some(emu.gateway_return),
        Continuation::InstallExceptionFrame32 { head, base },
    ))
}
