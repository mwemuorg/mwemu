use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::pointer_size;
use crate::windows::constants::errors::*;
use crate::windows::structures::processor_topology;

pub(crate) fn GetActiveProcessorGroupCount(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "group_count=1");
    Ok(ApiExit::Return(1))
}
pub(crate) use GetActiveProcessorGroupCount as GetMaximumProcessorGroupCount;

pub(crate) fn GetNumaHighestNodeNumber(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    log_api!(emu, "highest_node_number={output:#x}");
    if output == 0 || !emu.maps.write_dword(output, 0) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn logical_processors(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let (filter, buffer, length) = if extended {
        let [kind, buffer, length] = call.args(emu)?;
        (Some(kind as u32), buffer, length)
    } else {
        let [buffer, length] = call.args(emu)?;
        (None, buffer, length)
    };
    let bytes = processor_topology(pointer_size(emu) as usize, filter);
    if bytes.is_empty() {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if length == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let capacity = emu.maps.read_dword(length).ok_or(ERROR_NOACCESS)? as usize;
        if !emu.maps.write_dword(length, bytes.len() as u32) {
            return Err(ERROR_NOACCESS);
        }
        if capacity < bytes.len() {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if buffer == 0 || !emu.maps.write_bytes(buffer, &bytes) {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(
        emu,
        "relationship={filter:?} buffer={buffer:#x} length={length:#x} result={result:?}"
    );
    if let Err(code) = result {
        emu.set_last_error(code);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}
