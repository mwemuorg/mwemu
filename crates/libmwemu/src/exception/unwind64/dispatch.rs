use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::context::context64::Context64;
use crate::emu::Emu;
use crate::exception::{handlers, types::ExceptionRecord};
use crate::maps::mem64::Permission;
use crate::winapi::log_api;
use crate::winapi::policy::{ApiStopReason, invalid_unwind};

fn read_exception_record(emu: &Emu, record_addr: u64) -> Option<ExceptionRecord> {
    if record_addr == 0
        || !emu.maps.can_access_range(
            record_addr,
            ExceptionRecord::SIZE64 as usize,
            Permission::READ_WRITE,
        )
    {
        return None;
    }
    ExceptionRecord::load(&emu.maps, record_addr, true)
}

pub(crate) fn dispatch_exception_api(emu: &mut Emu, call: WindowsAbi, library: &str) -> ApiResult {
    const API: &str = "RtlDispatchException";
    let [record_addr, context] = call.args(emu)?;
    log_api!(
        emu,
        "exception_record={record_addr:#x} context={context:#x}"
    );
    let Some(record) = read_exception_record(emu, record_addr) else {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
        return Ok(ApiExit::Stopped);
    };
    if context == 0
        || !emu.maps.can_access_range(
            context,
            Context64::GUEST_SIZE as usize,
            Permission::READ_WRITE,
        )
    {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
        return Ok(ApiExit::Stopped);
    }

    if !handlers::dispatch_x64_api(emu, &record, record_addr, Some(context)) {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
    }
    Ok(ApiExit::after_exception(emu))
}

pub(crate) fn raise_exception_api(emu: &mut Emu, call: WindowsAbi, library: &str) -> ApiResult {
    const API: &str = "RtlRaiseException";
    let record_addr = call.arg(emu, 0)?;
    log_api!(emu, "exception_record={record_addr:#x}");
    let Some(mut record) = read_exception_record(emu, record_addr) else {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
        return Ok(ApiExit::Stopped);
    };
    record.address = emu.pc();
    if !emu.maps.write_qword(
        record_addr + ExceptionRecord::ADDRESS64_OFFSET,
        record.address,
    ) {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
        return Ok(ApiExit::Stopped);
    }

    if !handlers::dispatch_x64_api(emu, &record, record_addr, None) {
        invalid_unwind(emu, library, API, ApiStopReason::InvalidMemory);
    }
    Ok(ApiExit::after_exception(emu))
}
