//! Guest-owned STARTUPINFOEX lists for explicit handle inheritance.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer, writable_pointer, write_pointer};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::PROC_THREAD_ATTRIBUTE_HANDLE_LIST;

// An opaque list starts with four DWORDs and one pointer. Each attribute
// occupies three pointer-sized fields (key, byte length, value pointer).
const MASK: u64 = 0;
const CAPACITY: u64 = 4;
const COUNT: u64 = 8;
const HEADER_DWORDS: u64 = 4;
const ENTRY_WORDS: u64 = 3;
const MAX_ATTRIBUTES: u32 = 37;
const HANDLE_LIST_BIT: u32 = 1 << (PROC_THREAD_ATTRIBUTE_HANDLE_LIST as u16);

fn header_size(emu: &Emu) -> u64 {
    HEADER_DWORDS * size_of::<u32>() as u64 + pointer_size(emu)
}

fn list_size(emu: &Emu, capacity: u32) -> u64 {
    header_size(emu) + capacity as u64 * ENTRY_WORDS * pointer_size(emu)
}

fn fail(emu: &mut Emu, error: u64) -> ApiResult {
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

pub(super) fn initialize(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [list, count, flags, size] = call.args(emu)?;
    let capacity = count as u32;
    log_api!(
        emu,
        "list={list:#x} capacity={capacity} flags={flags:#x} size={size:#x}"
    );
    if flags as u32 != 0 || capacity > MAX_ATTRIBUTES {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    if !writable_pointer(emu, size) {
        return fail(emu, ERROR_NOACCESS);
    }
    let required = list_size(emu, capacity);
    let supplied = read_pointer(emu, size);
    if !write_pointer(emu, size, required) {
        return fail(emu, ERROR_NOACCESS);
    }
    if list == 0 || supplied.is_some_and(|bytes| bytes < required) {
        return fail(emu, ERROR_INSUFFICIENT_BUFFER);
    }
    if supplied.is_none() || !emu.maps.validate_write_range(list, required) {
        return fail(emu, ERROR_NOACCESS);
    }
    emu.maps.memset(list, 0, header_size(emu) as usize);
    if !emu.maps.write_dword(list + CAPACITY, capacity) {
        return fail(emu, ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(1))
}

pub(super) fn update(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [list, flags, key, value, bytes, previous, returned] = call.args(emu)?;
    log_api!(
        emu,
        "list={list:#x} flags={flags:#x} attribute={key:#x} value={value:#x} size={bytes}"
    );
    if key != PROC_THREAD_ATTRIBUTE_HANDLE_LIST {
        return Ok(ApiExit::Unsupported);
    }
    if flags as u32 != 0 || previous != 0 || returned != 0 {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    let width = pointer_size(emu);
    if bytes == 0 || !bytes.is_multiple_of(width) {
        return fail(emu, ERROR_BAD_LENGTH);
    }
    if !emu.maps.validate_write_range(list, list_size(emu, 1)) {
        return fail(emu, ERROR_NOACCESS);
    }
    let Some(capacity) = emu.maps.read_dword(list + CAPACITY) else {
        return fail(emu, ERROR_NOACCESS);
    };
    if capacity > MAX_ATTRIBUTES {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    if capacity == 0 {
        return fail(emu, ERROR_GEN_FAILURE);
    }
    if emu.maps.read_dword(list + COUNT) != Some(0) {
        return fail(emu, ERROR_OBJECT_NAME_EXISTS);
    }
    // Update retains the guest pointer. CreateProcess reads its contents later.
    let entry = list + header_size(emu);
    if !write_pointer(emu, entry, key)
        || !write_pointer(emu, entry + width, bytes)
        || !write_pointer(emu, entry + 2 * width, value)
        || !emu.maps.write_dword(list + MASK, HANDLE_LIST_BIT)
        || !emu.maps.write_dword(list + COUNT, 1)
    {
        return fail(emu, ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(1))
}

pub(super) fn delete(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let list = call.arg(emu, 0)?;
    log_api!(emu, "list={list:#x}");
    // Storage belongs to the caller. The handle list owns no references.
    Ok(ApiExit::Void)
}

pub(super) fn handles(emu: &Emu, list: u64) -> Result<Option<Vec<u64>>, u64> {
    if list == 0 {
        return Ok(None);
    }
    let entry = list.checked_add(header_size(emu)).ok_or(ERROR_NOACCESS)?;
    let capacity = emu.maps.read_dword(list + CAPACITY).ok_or(ERROR_NOACCESS)?;
    let count = emu.maps.read_dword(list + COUNT).ok_or(ERROR_NOACCESS)?;
    if capacity > MAX_ATTRIBUTES || count > capacity {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if count == 0 {
        return Ok(None);
    }
    let width = pointer_size(emu);
    if count != 1 || read_pointer(emu, entry) != Some(PROC_THREAD_ATTRIBUTE_HANDLE_LIST) {
        return Err(ERROR_NOT_SUPPORTED);
    }
    entry
        .checked_add(ENTRY_WORDS * width)
        .ok_or(ERROR_NOACCESS)?;
    let size = read_pointer(emu, entry + width).ok_or(ERROR_NOACCESS)?;
    let array = read_pointer(emu, entry + 2 * width).ok_or(ERROR_NOACCESS)?;
    if size == 0 || !size.is_multiple_of(width) {
        return Err(ERROR_BAD_LENGTH);
    }
    array.checked_add(size).ok_or(ERROR_NOACCESS)?;
    if size > emu.maps.max_alloc_size {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let mut handles = Vec::new();
    for index in 0..size / width {
        let handle = read_pointer(emu, array + index * width).ok_or(ERROR_NOACCESS)?;
        handles.push(handle);
    }
    Ok(Some(handles))
}
