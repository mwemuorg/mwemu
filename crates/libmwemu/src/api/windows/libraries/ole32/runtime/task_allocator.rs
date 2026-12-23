//! Shell and COM expose the same process-wide task allocator.

use super::interface::{IID_IUNKNOWN, Interface, Method};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::winapi::common::{buffers, memory};
use crate::windows::constants::errors::*;

pub(crate) const HOOK_MAP: &str = "ole32.IMalloc";
const MEMCTX_TASK: u32 = 1;
const IID_IMALLOC: [u8; 16] = [2, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];

// IMalloc inherits the three IUnknown slots. The x86 frame includes the interface pointer.
const METHODS: &[Method] = &[
    Method::new("IMalloc::QueryInterface", 3, query_interface),
    Method::new("IMalloc::AddRef", 1, add_ref),
    Method::new("IMalloc::Release", 1, release),
    Method::new("IMalloc::Alloc", 2, allocate),
    Method::new("IMalloc::Realloc", 3, reallocate),
    Method::new("IMalloc::Free", 2, free),
    Method::new("IMalloc::GetSize", 2, get_size),
    Method::new("IMalloc::DidAlloc", 2, did_alloc),
    Method::new("IMalloc::HeapMinimize", 1, minimize),
];

const ALLOCATOR: Interface = Interface::new(HOOK_MAP, METHODS);

pub(crate) fn get(emu: &mut Emu, call: WindowsAbi, shell: bool) -> ApiResult {
    let (context, output) = if shell {
        (MEMCTX_TASK, call.arg(emu, 0)?)
    } else {
        (call.arg_u32(emu, 0)?, call.arg(emu, 1)?)
    };
    log_api!(emu, "context={context} output={output:#x}");
    if output == 0 || !memory::writable_pointer(emu, output) {
        return Ok(ApiExit::Return(E_POINTER));
    }
    if context != MEMCTX_TASK {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    }
    let Some(object) = ALLOCATOR.instance(emu) else {
        memory::write_pointer(emu, output, 0);
        return Ok(ApiExit::Return(E_OUTOFMEMORY));
    };
    return_interface(emu, output, object)
}

fn return_interface(emu: &mut Emu, output: u64, object: u64) -> ApiResult {
    if output == 0
        || !memory::writable_pointer(emu, output)
        || !memory::write_pointer(emu, output, object)
    {
        return Ok(ApiExit::Return(E_POINTER));
    }
    if object == 0 {
        return Ok(ApiExit::Return(E_NOINTERFACE));
    }
    emu.task_allocator_refs = emu.task_allocator_refs.saturating_add(1);
    Ok(ApiExit::Return(S_OK))
}

pub(crate) fn invoke(emu: &mut Emu, address: u64) {
    ALLOCATOR.invoke(emu, address, |_, base, this| base == this);
}

fn query_interface(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [object, iid, output] = call.args(emu)?;
    let Some(guid) = memory::read_array(emu, iid) else {
        return Ok(ApiExit::Return(E_POINTER));
    };
    let result = if matches!(guid, IID_IUNKNOWN | IID_IMALLOC) {
        object
    } else {
        0
    };
    return_interface(emu, output, result)
}

fn add_ref(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    emu.task_allocator_refs = emu.task_allocator_refs.saturating_add(1);
    Ok(ApiExit::Return(emu.task_allocator_refs as u64))
}

fn release(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The process owns the singleton even after the last external reference is released.
    emu.task_allocator_refs = emu.task_allocator_refs.saturating_sub(1);
    Ok(ApiExit::Return(emu.task_allocator_refs as u64))
}

fn allocate(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 1)?;
    let ptr = buffers::allocate(emu, size, 16, 0, BufferKind::Task);
    Ok(ApiExit::Return(ptr.unwrap_or(0)))
}

fn reallocate(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    let result = buffers::reallocate(emu, ptr, size, BufferKind::Task);
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

fn free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    buffers::free(emu, call.arg(emu, 1)?, BufferKind::Task);
    Ok(ApiExit::Void)
}

fn get_size(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 1)?;
    let size = buffers::size(emu, ptr, BufferKind::Task).unwrap_or(u64::MAX);
    Ok(ApiExit::Return(size))
}

fn did_alloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 1)?;
    if ptr == 0 {
        return Ok(ApiExit::Return(u32::MAX as u64));
    }
    let allocated = buffers::size(emu, ptr, BufferKind::Task).is_some();
    Ok(ApiExit::Return(allocated.into()))
}

fn minimize(_emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    Ok(ApiExit::Void)
}
