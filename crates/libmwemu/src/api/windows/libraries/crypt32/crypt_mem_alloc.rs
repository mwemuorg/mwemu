use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::heap::{heap_allocate, heap_free, heap_reallocate};

pub fn CryptMemAlloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg_u32(emu, 0)?;
    let memory = heap_allocate(emu, 0, size.into()).unwrap_or(0);
    log_api!(emu, "size={size} result={memory:#x}");
    Ok(ApiExit::Return(memory))
}

pub fn CryptMemRealloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let memory = call.arg(emu, 0)?;
    let size = call.arg_u32(emu, 1)?;
    let resized = if memory == 0 {
        heap_allocate(emu, 0, size.into())
    } else {
        heap_reallocate(emu, 0, memory, size.into())
    };
    log_api!(emu, "memory={memory:#x} size={size}");
    Ok(ApiExit::Return(resized.unwrap_or(0)))
}

pub fn CryptMemFree(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let memory = call.arg(emu, 0)?;
    log_api!(emu, "memory={memory:#x}");
    if memory != 0 {
        heap_free(emu, 0, memory);
    }
    Ok(ApiExit::Void)
}
