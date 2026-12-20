use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn GetActiveProcessorGroupCount(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "processor group count: 1");
    Ok(ApiExit::Return(1))
}
pub(crate) use GetActiveProcessorGroupCount as GetMaximumProcessorGroupCount;
