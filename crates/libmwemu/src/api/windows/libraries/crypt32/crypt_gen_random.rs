use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::errors::{ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER};

pub(crate) fn CryptGenRandom(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let provider = call.arg(emu, 0)?;
    let len = call.arg_u32(emu, 1)?;
    let output = call.arg(emu, 2)?;
    let error = if emu.crypto.provider(provider).is_none() {
        Some(ERROR_INVALID_HANDLE)
    } else if !emu.fill_random(output, len.into()) {
        Some(ERROR_INVALID_PARAMETER)
    } else {
        None
    };
    log_api!(emu, "provider={provider:#x} len={len}");
    if let Some(error) = error {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(error.is_none().into()))
}
