use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::helper::read_tick_count;
use crate::windows::constants::time::TIMERR_NOCANDO;

pub(crate) fn timeGetTime(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let ticks = read_tick_count(emu) as u32;
    log_api!(emu, "milliseconds={ticks}");
    Ok(ApiExit::Return(u64::from(ticks)))
}

pub(crate) fn timeGetDevCaps(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const MIN_PERIOD_MS: u32 = 1;
    const MAX_PERIOD_MS: u32 = 1_000_000;

    let out = call.arg(emu, 0)?;
    let length = call.arg_u32(emu, 1)?;
    let caps = [MIN_PERIOD_MS.to_le_bytes(), MAX_PERIOD_MS.to_le_bytes()];
    let status = if out != 0
        && length as usize >= size_of_val(&caps)
        && emu
            .maps
            .validate_write_range(out, size_of_val(&caps) as u64)
        && emu.maps.write_bytes(out, caps.as_flattened())
    {
        0
    } else {
        TIMERR_NOCANDO
    };
    log_api!(
        emu,
        "capabilities_out={out:#x} size={length} status={status}"
    );
    Ok(ApiExit::Return(status))
}

windows_exports! {
    Winmm, EXPORTS, {
        timeGetDevCaps => self::timeGetDevCaps(),
        timeGetTime => self::timeGetTime(),
    }
}
