use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::memory::{pointer_size, read_guest_bytes};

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
