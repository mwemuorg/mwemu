use super::finish;
use super::key_path;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::ApiResult;
use crate::emu;
use crate::windows::constants::errors::*;

pub(crate) fn flush_key(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let hkey = call.arg(emu, 0)?;
    let err = key_path(emu, hkey).err().unwrap_or(ERROR_SUCCESS);
    finish(emu, &format!("0x{:x}", hkey), err)
}
