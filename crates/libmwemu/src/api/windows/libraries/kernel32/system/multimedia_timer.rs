use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::helper::read_tick_count;
use crate::windows::constants::time::{TIMERR_NOCANDO, TIMERR_NOERROR};

const MIN_PERIOD_MS: u32 = 1;
const MAX_PERIOD_MS: u32 = 1_000_000;

pub(crate) fn timeGetTime(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let ticks = read_tick_count(emu) as u32;
    log_api!(emu, "milliseconds={ticks}");
    Ok(ApiExit::Return(u64::from(ticks)))
}

pub(crate) fn timeGetDevCaps(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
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
        TIMERR_NOERROR
    } else {
        TIMERR_NOCANDO
    };
    log_api!(
        emu,
        "capabilities_out={out:#x} size={length} status={status}"
    );
    Ok(ApiExit::Return(status))
}

pub(crate) fn change_period(emu: &mut Emu, call: WindowsAbi, begin: bool) -> ApiResult {
    let period = call.arg_u32(emu, 0)?;
    log_api!(emu, "period_ms={period}");
    if !(MIN_PERIOD_MS..=MAX_PERIOD_MS).contains(&period) {
        return Ok(ApiExit::Return(TIMERR_NOCANDO));
    }
    // Guest time already advances in milliseconds. Each request still needs its own release.
    let requests = &mut emu.user_timers.period_requests;
    if begin {
        let count = requests.entry(period).or_default();
        let Some(next) = count.checked_add(1) else {
            return Ok(ApiExit::Return(TIMERR_NOCANDO));
        };
        *count = next;
    } else if let Some(count) = requests.get_mut(&period) {
        if *count > 1 {
            *count -= 1;
        } else {
            requests.remove(&period);
        }
    } else {
        return Ok(ApiExit::Return(TIMERR_NOCANDO));
    }
    Ok(ApiExit::Return(TIMERR_NOERROR))
}

windows_exports! {
    Winmm, EXPORTS, {
        timeBeginPeriod => self::change_period(true),
        timeEndPeriod => self::change_period(false),
        timeGetDevCaps => self::timeGetDevCaps(),
        timeGetTime => self::timeGetTime(),
    }
}
