use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::windows::Continuation;
use crate::emu::Emu;

pub(crate) fn RtlUnwind(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let target = call.arg_u32(emu, 0)?;
    let target_ip = call.arg_u32(emu, 1)?;
    let record = call.arg_u32(emu, 2)?;
    let value = call.arg_u32(emu, 3)?;
    log_api!(
        emu,
        "target_frame={target:#x} target_ip={target_ip:#x} exception_record={record:#x} return_value={value:#x}"
    );
    // Windows i386 resumes at the caller's return address, including when TargetIp is nonzero.
    Ok(ApiExit::resume(
        Some(value as u64),
        Continuation::Unwind { target, record },
    ))
}
