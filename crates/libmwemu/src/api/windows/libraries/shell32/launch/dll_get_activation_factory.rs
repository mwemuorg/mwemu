use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::write_pointer;
use crate::windows::constants::errors::{HRESULT_E_INVALID_ARG, REGDB_E_CLASSNOTREG};

pub fn DllGetActivationFactory(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [class_id, output] = call.args(emu)?;
    let result = if output == 0 || !write_pointer(emu, output, 0) || class_id == 0 {
        HRESULT_E_INVALID_ARG
    } else {
        REGDB_E_CLASSNOTREG
    };
    log_api!(
        emu,
        "class_id={class_id:#x} factory_output={output:#x} status={result:#x}"
    );
    Ok(ApiExit::Return(result))
}
