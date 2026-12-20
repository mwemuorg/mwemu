use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::{buffers, memory};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

// Capacity includes the UTF-16 terminator.
const APP_ID_CAPACITY: usize = 128;

pub fn SetCurrentProcessExplicitAppUserModelID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let source = call.arg(emu, 0)?;
    log_api!(emu, "source={source:#x}");
    let result = match Encoding::Wide.read(emu, source) {
        Ok(units) if units.len() < APP_ID_CAPACITY => {
            emu.app_user_model_id = units;
            S_OK
        }
        _ => HRESULT_E_INVALID_ARG,
    };
    Ok(ApiExit::Return(result))
}

pub fn GetCurrentProcessExplicitAppUserModelID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    log_api!(emu, "output={output:#x}");
    let result = if output == 0 || !memory::write_pointer(emu, output, 0) {
        E_POINTER
    } else if emu.app_user_model_id.is_empty() {
        E_FAIL
    } else {
        let encoded = Encoding::Wide.terminated(&emu.app_user_model_id);
        buffers::return_task_string(emu, output, &encoded)
    };
    Ok(ApiExit::Return(result))
}
