use std::borrow::Cow;

use crate::api::abi::unix::UnixApi;
use crate::api::dispatch::ApiExit;
use crate::api::unix::ApiResult;
use crate::api::unix::unix_exports;
use crate::api::unix::{MemoryAccess, MemoryError};
use crate::emu::Emu;
use crate::maps::Maps;
use crate::maps::mem64::Permission;

const COPY_CHUNK_BYTES: usize = 4096;

pub(crate) fn range(
    emu: &Emu,
    address: u64,
    size: u64,
    access: MemoryAccess,
) -> Result<(), MemoryError> {
    let error = MemoryError {
        address,
        size,
        access,
    };
    let count = usize::try_from(size).map_err(|_| error)?;
    let permission = match access {
        MemoryAccess::Read => Permission::READ,
        MemoryAccess::Write => Permission::WRITE,
        MemoryAccess::ObjectBounds => return Err(error),
    };
    if size == 0 || emu.maps.can_access_range(address, count, permission) {
        Ok(())
    } else {
        Err(error)
    }
}

fn offset(address: u64, count: u64, access: MemoryAccess) -> Result<u64, MemoryError> {
    address.checked_add(count).ok_or(MemoryError {
        address,
        size: count,
        access,
    })
}

fn byte(emu: &Emu, address: u64) -> Result<u8, MemoryError> {
    emu.maps.read_byte(address).ok_or(MemoryError {
        address,
        size: 1,
        access: MemoryAccess::Read,
    })
}

pub(crate) fn byte_at(emu: &Emu, address: u64, index: u64) -> Result<u8, MemoryError> {
    byte(emu, offset(address, index, MemoryAccess::Read)?)
}

pub(crate) fn bytes(maps: &Maps, address: u64, size: u64) -> Result<Cow<'_, [u8]>, MemoryError> {
    let error = MemoryError {
        address,
        size,
        access: MemoryAccess::Read,
    };
    let len = usize::try_from(size).map_err(|_| error)?;
    maps.try_read_bytes(address, len).ok_or(error)
}

pub(crate) fn read_u32(emu: &Emu, base: u64, field: u64) -> Result<u32, MemoryError> {
    let access = MemoryAccess::Read;
    let address = offset(base, field, access)?;
    let size = size_of::<u32>() as u64;
    range(emu, address, size, access)?;
    emu.maps.read_dword(address).ok_or(MemoryError {
        address,
        size,
        access,
    })
}

pub(crate) fn read_u64(emu: &Emu, base: u64, field: u64) -> Result<u64, MemoryError> {
    let access = MemoryAccess::Read;
    let address = offset(base, field, access)?;
    let size = size_of::<u64>() as u64;
    range(emu, address, size, access)?;
    emu.maps.read_qword(address).ok_or(MemoryError {
        address,
        size,
        access,
    })
}

pub(crate) fn write_word(emu: &mut Emu, address: u64, value: u64) -> Result<(), MemoryError> {
    let call = UnixApi;
    write(emu, address, &value.to_le_bytes()[..call.word_size(emu)])
}

pub(crate) fn write_field(
    emu: &mut Emu,
    base: u64,
    field: u64,
    bytes: &[u8],
) -> Result<(), MemoryError> {
    write(emu, offset(base, field, MemoryAccess::Write)?, bytes)
}

pub(crate) fn write(emu: &mut Emu, address: u64, bytes: &[u8]) -> Result<(), MemoryError> {
    let size = bytes.len() as u64;
    range(emu, address, size, MemoryAccess::Write)?;
    if bytes.is_empty() || emu.maps.write_bytes(address, bytes) {
        Ok(())
    } else {
        Err(MemoryError {
            address,
            size,
            access: MemoryAccess::Write,
        })
    }
}

fn put_byte(emu: &mut Emu, address: u64, value: u8) -> Result<(), MemoryError> {
    if emu.maps.write_byte(address, value) {
        Ok(())
    } else {
        Err(MemoryError {
            address,
            size: 1,
            access: MemoryAccess::Write,
        })
    }
}

pub(crate) fn length(emu: &Emu, address: u64, limit: u64) -> Result<u64, MemoryError> {
    let mut size = 0;
    while size < limit {
        if byte(emu, offset(address, size, MemoryAccess::Read)?)? == 0 {
            break;
        }
        size += 1;
    }
    Ok(size)
}

pub(crate) fn copy(
    emu: &mut Emu,
    destination: u64,
    source: u64,
    count: u64,
) -> Result<(), MemoryError> {
    range(emu, source, count, MemoryAccess::Read)?;
    range(emu, destination, count, MemoryAccess::Write)?;
    let backwards = destination > source && destination - source < count;
    let mut buffer = [0; COPY_CHUNK_BYTES];
    let mut done = 0;
    while done < count {
        let size = (count - done).min(COPY_CHUNK_BYTES as u64) as usize;
        let at = if backwards {
            count - done - size as u64
        } else {
            done
        };
        for (index, value) in buffer[..size].iter_mut().enumerate() {
            *value = byte(emu, source + at + index as u64)?;
        }
        if !emu.maps.write_bytes(destination + at, &buffer[..size]) {
            return Err(MemoryError {
                address: destination + at,
                size: size as u64,
                access: MemoryAccess::Write,
            });
        }
        done += size as u64;
    }
    Ok(())
}

pub(crate) fn fill(
    emu: &mut Emu,
    destination: u64,
    value: u8,
    count: u64,
) -> Result<(), MemoryError> {
    range(emu, destination, count, MemoryAccess::Write)?;
    if emu.maps.fill_range(destination, value, count as usize) {
        Ok(())
    } else {
        Err(MemoryError {
            address: destination,
            size: count,
            access: MemoryAccess::Write,
        })
    }
}

fn object_bounds(destination: u64, count: u64, capacity: u64) -> Result<(), MemoryError> {
    if count <= capacity {
        Ok(())
    } else {
        Err(MemoryError {
            address: destination,
            size: count,
            access: MemoryAccess::ObjectBounds,
        })
    }
}

unix_exports! {
    Memory, |_symbol| {
        memcpy => memcpy(false),
        memmove => memcpy(false),
        __memcpy_chk => memcpy(true),
        __memmove_chk => memcpy(true),
        memset => memset(false),
        __memset_chk => memset(true),
        bzero => bzero(false),
        memcmp => memcmp(false),
        memchr => memchr(false),
        strlen => strlen(false),
        strnlen => strnlen(false),
        strcasecmp => strcasecmp(false),
        strncasecmp => strncasecmp(false),
        strcmp => strcmp(false),
        strncmp => strncmp(false),
        strcpy => strcpy(false),
        __strcpy_chk => strcpy(true),
        strncpy => strncpy(false),
        __strncpy_chk => strncpy(true),
        strcat => strcat(false),
        __strcat_chk => strcat(true),
        strncat => strncat(false),
        __strncat_chk => strncat(true),
        strlcpy => strlcpy(false),
        __strlcpy_chk => strlcpy(true),
        strlcat => strlcat(false),
        __strlcat_chk => strlcat(true),
        strchr => strchr(false),
        strrchr => strrchr(false),
        strstr => strstr(false),
    }
}

fn memcpy(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    if checked {
        let capacity = call.arg(emu, 3)?;
        object_bounds(destination, count, capacity)?;
    }
    copy(emu, destination, source, count)?;
    Ok(ApiExit::Return(destination))
}

fn memset(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let value = call.arg_u8(emu, 1)?;
    let count = call.arg(emu, 2)?;
    if checked {
        let capacity = call.arg(emu, 3)?;
        object_bounds(destination, count, capacity)?;
    }
    fill(emu, destination, value, count)?;
    Ok(ApiExit::Return(destination))
}

fn bzero(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let count = call.arg(emu, 1)?;
    fill(emu, destination, 0, count)?;
    Ok(ApiExit::Void)
}

fn memcmp(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    let difference = compare_bytes(emu, left, right, count)?;
    Ok(ApiExit::Return(difference as u64))
}

pub(crate) fn compare_bytes(
    emu: &Emu,
    left: u64,
    right: u64,
    count: u64,
) -> Result<i32, MemoryError> {
    range(emu, left, count, MemoryAccess::Read)?;
    range(emu, right, count, MemoryAccess::Read)?;
    let mut difference = 0;
    for index in 0..count {
        difference = i32::from(byte(emu, left + index)?) - i32::from(byte(emu, right + index)?);
        if difference != 0 {
            break;
        }
    }
    Ok(difference)
}

fn memchr(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let value = call.arg_u8(emu, 1)?;
    let count = call.arg(emu, 2)?;
    for index in 0..count {
        let address = offset(source, index, MemoryAccess::Read)?;
        if byte(emu, address)? == value {
            return Ok(ApiExit::Return(address));
        }
    }
    Ok(ApiExit::Return(0))
}

fn strlen(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let size = length(emu, source, u64::MAX)?;
    Ok(ApiExit::Return(size))
}

pub(crate) fn compare_strings(
    emu: &Emu,
    left: u64,
    right: u64,
    count: u64,
    fold_case: bool,
) -> Result<i32, MemoryError> {
    for index in 0..count {
        let a = byte(emu, offset(left, index, MemoryAccess::Read)?)?;
        let b = byte(emu, offset(right, index, MemoryAccess::Read)?)?;
        let (a, b) = if fold_case {
            (a.to_ascii_lowercase(), b.to_ascii_lowercase())
        } else {
            (a, b)
        };
        if a != b || a == 0 {
            return Ok(i32::from(a) - i32::from(b));
        }
    }
    Ok(0)
}

fn strcmp(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    let result = compare_strings(emu, left, right, u64::MAX, false)?;
    Ok(ApiExit::Return(result as u64))
}

fn strncmp(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    let result = compare_strings(emu, left, right, count, false)?;
    Ok(ApiExit::Return(result as u64))
}

pub(crate) fn terminated_copy(
    emu: &mut Emu,
    destination: u64,
    source: u64,
    length: u64,
) -> Result<(), MemoryError> {
    let end = offset(destination, length, MemoryAccess::Write)?;
    range(
        emu,
        destination,
        length.saturating_add(1),
        MemoryAccess::Write,
    )?;
    copy(emu, destination, source, length)?;
    put_byte(emu, end, 0)
}

fn strcpy(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let capacity = if checked { call.arg(emu, 2)? } else { u64::MAX };
    let size = length(emu, source, capacity)?;
    object_bounds(destination, size.saturating_add(1), capacity)?;
    terminated_copy(emu, destination, source, size)?;
    Ok(ApiExit::Return(destination))
}

fn strncpy(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    if checked {
        let capacity = call.arg(emu, 3)?;
        object_bounds(destination, count, capacity)?;
    }
    let size = length(emu, source, count)?;
    range(emu, destination, count, MemoryAccess::Write)?;
    copy(emu, destination, source, size)?;
    if size < count {
        fill(emu, destination + size, 0, count - size)?;
    }
    Ok(ApiExit::Return(destination))
}

fn append(
    emu: &mut Emu,
    destination: u64,
    source: u64,
    count: u64,
    capacity: u64,
) -> Result<(), MemoryError> {
    let existing = length(emu, destination, capacity)?;
    object_bounds(destination, existing.saturating_add(1), capacity)?;
    let size = length(emu, source, count.min(capacity - existing))?;
    object_bounds(
        destination,
        existing.saturating_add(size).saturating_add(1),
        capacity,
    )?;
    terminated_copy(
        emu,
        offset(destination, existing, MemoryAccess::Write)?,
        source,
        size,
    )
}

fn strcat(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let capacity = if checked { call.arg(emu, 2)? } else { u64::MAX };
    append(emu, destination, source, u64::MAX, capacity)?;
    Ok(ApiExit::Return(destination))
}

fn strncat(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    let capacity = if checked { call.arg(emu, 3)? } else { u64::MAX };
    append(emu, destination, source, count, capacity)?;
    Ok(ApiExit::Return(destination))
}

fn strlcpy(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    if checked {
        let capacity = call.arg(emu, 3)?;
        object_bounds(destination, count, capacity)?;
    }
    let size = length(emu, source, u64::MAX)?;
    if count > 0 {
        terminated_copy(emu, destination, source, size.min(count - 1))?;
    }
    Ok(ApiExit::Return(size))
}

fn strlcat(emu: &mut Emu, call: UnixApi, checked: bool) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    if checked {
        let capacity = call.arg(emu, 3)?;
        object_bounds(destination, count, capacity)?;
    }
    let existing = length(emu, destination, count)?;
    let size = length(emu, source, u64::MAX)?;
    if existing < count {
        terminated_copy(
            emu,
            destination + existing,
            source,
            size.min(count - existing - 1),
        )?;
    }
    Ok(ApiExit::Return(existing.wrapping_add(size)))
}

pub(crate) fn find_character(
    emu: &Emu,
    source: u64,
    value: u8,
    last: bool,
) -> Result<u64, MemoryError> {
    let mut found = 0;
    let mut address = source;
    loop {
        let current = byte(emu, address)?;
        if current == value {
            found = address;
            if !last {
                return Ok(found);
            }
        }
        if current == 0 {
            return Ok(found);
        }
        address = offset(address, 1, MemoryAccess::Read)?;
    }
}

fn strchr(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let value = call.arg_u8(emu, 1)?;
    let result = find_character(emu, source, value, false)?;
    Ok(ApiExit::Return(result))
}

fn strrchr(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let value = call.arg_u8(emu, 1)?;
    let result = find_character(emu, source, value, true)?;
    Ok(ApiExit::Return(result))
}

pub(crate) fn find_string(emu: &Emu, mut source: u64, needle: u64) -> Result<u64, MemoryError> {
    if byte(emu, needle)? == 0 {
        return Ok(source);
    }
    loop {
        let mut index = 0;
        loop {
            let b = byte(emu, offset(needle, index, MemoryAccess::Read)?)?;
            if b == 0 {
                return Ok(source);
            }
            let a = byte(emu, offset(source, index, MemoryAccess::Read)?)?;
            if a == 0 {
                return Ok(0);
            }
            if a != b {
                break;
            }
            index += 1;
        }
        source = offset(source, 1, MemoryAccess::Read)?;
    }
}

fn strstr(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let needle = call.arg(emu, 1)?;
    let result = find_string(emu, source, needle)?;
    Ok(ApiExit::Return(result))
}

fn strnlen(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let count = call.arg(emu, 1)?;
    let size = length(emu, source, count)?;
    Ok(ApiExit::Return(size))
}

fn strcasecmp(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    let result = compare_strings(emu, left, right, u64::MAX, true)?;
    Ok(ApiExit::Return(result as u64))
}

fn strncasecmp(emu: &mut Emu, call: UnixApi, _checked: bool) -> ApiResult {
    let left = call.arg(emu, 0)?;
    let right = call.arg(emu, 1)?;
    let count = call.arg(emu, 2)?;
    let result = compare_strings(emu, left, right, count, true)?;
    Ok(ApiExit::Return(result as u64))
}
