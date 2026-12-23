//! An HGLOBAL stream shares the guest's heap block until resize or final release.

use serde::{Deserialize, Serialize};

use super::interface::{IID_IUNKNOWN, Interface, Method};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_array, write_pointer};
use crate::winapi::common::{heap, memory};
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::HEAP_ZERO_MEMORY;

pub(crate) const HOOK_MAP: &str = "ole32.IStream";
const IID_ISTREAM: [u8; 16] = [12, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
const IID_ISEQUENTIALSTREAM: [u8; 16] = [
    0x30, 0x3a, 0x73, 0x0c, 0x1c, 0x2a, 0xce, 0x11, 0xad, 0xe5, 0, 0xaa, 0, 0x44, 0x77, 0x3d,
];

const STREAM: Interface = Interface::new(
    HOOK_MAP,
    &[
        Method::new("IStream::QueryInterface", 3, query_interface),
        Method::new("IStream::AddRef", 1, add_ref),
        Method::new("IStream::Release", 1, release),
        Method::new("IStream::Read", 4, read),
        Method::new("IStream::Write", 4, write),
        Method::new("IStream::Seek", 5, seek),
        Method::new("IStream::SetSize", 3, set_size),
        Method::new("IStream::CopyTo", 6, unsupported),
        Method::new("IStream::Commit", 2, immediate),
        Method::new("IStream::Revert", 1, immediate),
        Method::new("IStream::LockRegion", 6, no_locking),
        Method::new("IStream::UnlockRegion", 6, no_locking),
        Method::new("IStream::Stat", 3, stat),
        Method::new("IStream::Clone", 2, unsupported),
    ],
);

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct GlobalStream {
    handle: u64,
    delete_on_release: bool,
    references: u32,
    position: u64,
    size: u64,
}

pub(crate) fn invoke(emu: &mut Emu, address: u64) {
    STREAM.invoke(emu, address, |emu, _, this| {
        emu.com_streams.contains_key(&this)
    });
}

pub(crate) fn create(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, delete, output] = call.args(emu)?;
    let delete_on_release = delete as u32 != 0;
    log_api!(
        emu,
        "handle={handle:#x} delete_on_release={delete_on_release} output={output:#x}"
    );
    if output == 0 || !write_pointer(emu, output, 0) {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    }
    let size = if handle == 0 {
        0
    } else if let Some(size) = heap::owned_size(emu, 0, handle) {
        size as u64
    } else {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    };
    let Some(base) = STREAM.instance(emu) else {
        return Ok(ApiExit::Return(E_OUTOFMEMORY));
    };
    let width = pointer_size(emu);
    let Some(this) = heap::heap_allocate(emu, 0, width) else {
        return Ok(ApiExit::Return(E_OUTOFMEMORY));
    };
    let allocated = handle == 0;
    let handle = if allocated {
        let Some(block) = heap::allocate(emu, 0, 0, HEAP_ZERO_MEMORY) else {
            heap::heap_free(emu, 0, this);
            return Ok(ApiExit::Return(E_OUTOFMEMORY));
        };
        block
    } else {
        handle
    };
    if !write_pointer(emu, this, base + width) || !write_pointer(emu, output, this) {
        heap::heap_free(emu, 0, this);
        if allocated {
            heap::heap_free(emu, 0, handle);
        }
        return Ok(ApiExit::Return(E_POINTER));
    }
    emu.com_streams.insert(
        this,
        GlobalStream {
            handle,
            delete_on_release,
            references: 1,
            position: 0,
            size,
        },
    );
    Ok(ApiExit::Return(S_OK))
}

pub(crate) fn get_handle(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [this, output] = call.args(emu)?;
    log_api!(emu, "stream={this:#x} output={output:#x}");
    let handle = emu.com_streams.get(&this).map_or(0, |stream| stream.handle);
    let valid = output != 0 && write_pointer(emu, output, handle) && handle != 0;
    Ok(ApiExit::Return(if valid {
        S_OK
    } else {
        HRESULT_E_INVALID_ARG
    }))
}

fn query_interface(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [this, iid, output] = call.args(emu)?;
    let Some(guid) = read_array(emu, iid) else {
        return Ok(ApiExit::Return(E_POINTER));
    };
    let matches = matches!(guid, IID_IUNKNOWN | IID_ISEQUENTIALSTREAM | IID_ISTREAM);
    if output == 0 || !write_pointer(emu, output, if matches { this } else { 0 }) {
        return Ok(ApiExit::Return(E_POINTER));
    }
    if !matches {
        return Ok(ApiExit::Return(E_NOINTERFACE));
    }
    add_ref(emu, call)?;
    Ok(ApiExit::Return(S_OK))
}

impl GlobalStream {
    pub(crate) fn retain(&mut self) -> u32 {
        self.references = self.references.saturating_add(1);
        self.references
    }

    pub(crate) fn buffer(&self) -> (u64, u64) {
        (self.handle, self.size)
    }

    pub(crate) fn seek_to_end(&mut self) {
        self.position = self.size;
    }
}

fn add_ref(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let Some(stream) = emu.com_streams.get_mut(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    Ok(ApiExit::Return(stream.retain().into()))
}

fn release(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    Ok(match release_reference(emu, this) {
        Some(remaining) => ApiExit::Return(remaining.into()),
        None => ApiExit::bad_address(emu),
    })
}

pub(crate) fn release_reference(emu: &mut Emu, this: u64) -> Option<u32> {
    let stream = emu.com_streams.get_mut(&this)?;
    stream.references = stream.references.checked_sub(1)?;
    if stream.references != 0 {
        return Some(stream.references);
    }
    let stream = emu.com_streams.remove(&this)?;
    if stream.delete_on_release {
        heap::heap_free(emu, 0, stream.handle);
    }
    heap::heap_free(emu, 0, this);
    Some(0)
}

fn resize(emu: &mut Emu, stream: &mut GlobalStream, size: u64) -> bool {
    if size != stream.size {
        let Some(handle) = heap::reallocate(emu, 0, stream.handle, size, HEAP_ZERO_MEMORY) else {
            return false;
        };
        stream.handle = handle;
        stream.size = size;
    }
    true
}

fn read(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let buffer = call.arg(emu, 1)?;
    let requested = call.arg_u32(emu, 2)? as u64;
    let count = call.arg(emu, 3)?;
    let Some(stream) = emu.com_streams.get_mut(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let length = requested.min(stream.size.saturating_sub(stream.position));
    if count != 0 && !emu.maps.write_dword(count, 0) {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    if length != 0
        && !emu
            .maps
            .copy_range(buffer, stream.handle + stream.position, length as usize)
    {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    stream.position += length;
    if count != 0 {
        emu.maps.write_dword(count, length as u32);
    }
    // The Windows HGLOBAL implementation reports a short read through pcbRead, even at EOF.
    Ok(ApiExit::Return(S_OK))
}

fn write(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [this, buffer, requested, count] = call.args(emu)?;
    let length = requested as u32;
    if count != 0 && !emu.maps.write_dword(count, 0) {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    if length == 0 {
        return Ok(ApiExit::Return(S_OK));
    }
    let Some(mut stream) = emu.com_streams.get(&this).copied() else {
        return Ok(ApiExit::bad_address(emu));
    };
    let Some(end) = stream
        .position
        .checked_add(length as u64)
        .filter(|v| *v <= emu.maps.max_alloc_size)
    else {
        return Ok(ApiExit::Return(STG_E_MEDIUMFULL));
    };
    // A resize can move the source if the guest writes from the same block.
    let Some(bytes) = memory::read_guest_bytes(emu, buffer, length as usize) else {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    };
    if end > stream.size && !resize(emu, &mut stream, end) {
        return Ok(ApiExit::Return(STG_E_MEDIUMFULL));
    }
    if !emu
        .maps
        .write_bytes(stream.handle + stream.position, &bytes)
    {
        emu.com_streams.insert(this, stream);
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    stream.position = end;
    emu.com_streams.insert(this, stream);
    if count != 0 {
        emu.maps.write_dword(count, length);
    }
    Ok(ApiExit::Return(S_OK))
}

fn set_size(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let size = call.arg_u64(emu, 1)?;
    let Some(mut stream) = emu.com_streams.get(&this).copied() else {
        return Ok(ApiExit::bad_address(emu));
    };
    if !resize(emu, &mut stream, size) {
        return Ok(ApiExit::Return(STG_E_MEDIUMFULL));
    }
    emu.com_streams.insert(this, stream);
    Ok(ApiExit::Return(S_OK))
}

fn seek(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const STREAM_SEEK_SET: u32 = 0;
    const STREAM_SEEK_CUR: u32 = 1;
    const STREAM_SEEK_END: u32 = 2;
    let this = call.arg(emu, 0)?;
    // This stream uses the signed low DWORD, while the ABI still takes a LARGE_INTEGER.
    let delta = call.arg_i64(emu, 1)? as i32 as i64;
    let origin_slot = if emu.cfg.arch.is_64bits() { 2 } else { 3 };
    let origin = call.arg_u32(emu, origin_slot)?;
    let output = call.arg(emu, origin_slot + 1)?;
    let Some(stream) = emu.com_streams.get_mut(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let position = match origin {
        STREAM_SEEK_SET => u64::try_from(delta).ok(),
        STREAM_SEEK_CUR => stream.position.checked_add_signed(delta),
        STREAM_SEEK_END => stream.size.checked_add_signed(delta),
        _ => return Ok(ApiExit::Return(STG_E_INVALIDFUNCTION)),
    };
    let Some(position) = position.filter(|p| *p <= u32::MAX as u64) else {
        if output != 0 && !emu.maps.write_qword(output, 0) {
            return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
        }
        return Ok(ApiExit::Return(STG_E_SEEKERROR));
    };
    if output != 0 && !emu.maps.write_qword(output, position) {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    stream.position = position;
    Ok(ApiExit::Return(S_OK))
}

fn stat(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const STGTY_STREAM: u32 = 2;
    let [this, output, _flags] = call.args(emu)?;
    let Some(stream) = emu.com_streams.get(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    // STATSTG aligns cbSize to eight bytes, including on x86.
    let type_offset = pointer_size(emu) as usize;
    let size_offset = (type_offset + size_of::<u32>()).next_multiple_of(8);
    const STATSTG32_SIZE: usize = 72;
    const STATSTG64_SIZE: usize = 80;
    let length = if emu.cfg.arch.is_64bits() {
        STATSTG64_SIZE
    } else {
        STATSTG32_SIZE
    };
    let mut data = vec![0; length];
    data[type_offset..type_offset + 4].copy_from_slice(&STGTY_STREAM.to_le_bytes());
    data[size_offset..size_offset + 8].copy_from_slice(&stream.size.to_le_bytes());
    if !emu.maps.write_bytes(output, &data) {
        return Ok(ApiExit::Return(STG_E_INVALIDPOINTER));
    }
    Ok(ApiExit::Return(S_OK))
}

fn immediate(_emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // Writes to this stream are immediate and have no transaction to flush.
    Ok(ApiExit::Return(S_OK))
}

fn no_locking(_emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    Ok(ApiExit::Return(STG_E_INVALIDFUNCTION))
}

fn unsupported(_emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    Ok(ApiExit::Unsupported)
}
