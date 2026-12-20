use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crt::{Runtime, record_errno};
use crate::winapi::common::files;
use crate::windows::constants::{crt::*, errors::*};

pub(super) fn putch(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let character = call.arg_u8(emu, 0)?;
    log_api!(emu, "character={character:#x}");
    Ok(ApiExit::Return(character as u64))
}

pub(crate) fn rename(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let [from, to] = call.args(emu)?;
    let result = if from == 0 || to == 0 {
        Err(EINVAL)
    } else {
        files::rename(emu, from, to).map_err(|error| match error {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => ENOENT,
            ERROR_INVALID_PARAMETER => EINVAL,
            _ => EACCES,
        })
    };
    log_api!(emu, "from={from:#x} to={to:#x} => {result:?}");
    Ok(match result {
        Ok(()) => ApiExit::Return(0),
        Err(error) if record_errno(emu, runtime, error) => ApiExit::Return(EOF),
        Err(_) => ApiExit::after_exception(emu),
    })
}
