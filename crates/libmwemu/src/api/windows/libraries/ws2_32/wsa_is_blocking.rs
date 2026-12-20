use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::winapi::helper;

pub fn WSAIsBlocking(emu: &mut emu::Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    helper::advance_tick(emu, 1);
    emu.set_last_error(0);
    Ok(ApiExit::Return(0))
}
