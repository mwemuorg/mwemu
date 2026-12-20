use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::files::drive_number_type;

pub(crate) fn query(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let drive = call.arg_i32(emu, 0)?;
    if extended {
        let _reserved = call.arg_u32(emu, 1)?;
    }
    let value = drive_number_type(drive);
    log_api!(emu, "drive={drive} type={value}");
    Ok(ApiExit::Return(value))
}
