//! Directory scans shared by native and Win32 file queries.

#[cfg(windows)]
use std::fs::File;
use std::fs::Metadata;

use super::{allocation_size, file, guest_attributes, information_times, io_error};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::files::search;
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::winapi::common::ntdll::read_unicode_string;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::{
    FILE_BOTH_DIRECTORY_INFORMATION, FILE_DIRECTORY_INFORMATION, FILE_FULL_DIRECTORY_INFORMATION,
    FILE_ID_BOTH_DIRECTORY_INFORMATION, SL_RESTART_SCAN, SL_RETURN_SINGLE_ENTRY,
};
#[cfg(windows)]
use crate::windows::constants::files::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

const ALIGNMENT: usize = size_of::<u64>();
const BOTH_NAME_OFFSET: usize = 94;
const FILE_ID_OFFSET: usize = 96;
const EA_SIZE_OFFSET: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum Layout {
    Basic,
    Both,
    Full,
    IdBoth,
}

impl Layout {
    fn name_offset(self) -> usize {
        match self {
            Self::Basic => EA_SIZE_OFFSET,
            Self::Both => BOTH_NAME_OFFSET,
            Self::Full => EA_SIZE_OFFSET + size_of::<u32>(),
            Self::IdBoth => FILE_ID_OFFSET + size_of::<u64>(),
        }
    }

    pub(super) fn minimum(self) -> usize {
        (self.name_offset() + size_of::<u16>()).next_multiple_of(ALIGNMENT)
    }
}

#[cfg(windows)]
fn file_id(emu: &Emu, path: &str, _: &Metadata) -> u64 {
    use std::os::windows::fs::OpenOptionsExt;

    // A directory can be listed even when a particular child cannot be opened.
    emu.guest_operation_path(path, false)
        .and_then(|host| {
            File::options()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) as u32)
                .open(host)
        })
        .and_then(|file| winapi_util::file::information(&file))
        .map_or(0, |info| info.file_index())
}

#[cfg(unix)]
fn file_id(_: &Emu, _: &str, metadata: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.ino()
}

#[cfg(not(any(windows, unix)))]
fn file_id(_: &Emu, _: &str, _: &Metadata) -> u64 {
    0
}

fn append(
    emu: &Emu,
    output: &mut Vec<u8>,
    path: &str,
    metadata: &Metadata,
    name: &[u8],
    layout: Layout,
) -> Result<(), u64> {
    let length = if metadata.is_dir() { 0 } else { metadata.len() };
    let allocation = allocation_size(length).map_err(|_| ERROR_INVALID_DATA)?;
    let start = output.len();
    // NextEntryOffset is filled in only if another record fits. FileIndex is optional.
    output.extend(0u32.to_le_bytes());
    output.extend(0u32.to_le_bytes());
    for time in information_times(emu, path, metadata) {
        output.extend(time.to_le_bytes());
    }
    output.extend(length.to_le_bytes());
    output.extend(allocation.to_le_bytes());
    output.extend(guest_attributes(emu, path, metadata).to_le_bytes());
    output.extend((name.len() as u32).to_le_bytes());
    // No extended attributes or DOS short names are synthesized.
    output.resize(start + layout.name_offset(), 0);
    if matches!(layout, Layout::IdBoth) {
        output[start + FILE_ID_OFFSET..]
            .copy_from_slice(&file_id(emu, path, metadata).to_le_bytes());
    }
    output.extend_from_slice(name);
    Ok(())
}

pub(super) struct Scan {
    pub(super) restart: bool,
    pub(super) single: bool,
    pub(super) partial: bool,
}

pub(super) fn query(
    emu: &mut Emu,
    handle: u64,
    buffer: u64,
    capacity: usize,
    layout: Layout,
    scan: Scan,
) -> Result<(usize, bool), u64> {
    let guest = file(emu, handle)?;
    guest
        .require_directory_read()
        .map_err(|error| io_error(&error, ERROR_ACCESS_DENIED))?;
    let directory = guest.guest_name().trim_end_matches('\\').to_owned();
    if scan.restart || guest.directory_entries.is_none() {
        let mut entries = emu
            .guest_directory_entries(&format!("{directory}\\"))
            .map_err(|error| io_error(&error, ERROR_ACCESS_DENIED))?;
        let guest = file(emu, handle)?;
        if let Some(filter) = &guest.directory_filter {
            entries.retain(|(name, _)| search::native_matches(filter, name));
        }
        guest.directory_entries = Some(entries.into());
    }
    let entries = emu
        .handle_management
        .file_handle(handle)
        .and_then(|guest| guest.directory_entries.as_ref())
        .ok_or(ERROR_INVALID_HANDLE)?;
    if entries.is_empty() {
        return Err(ERROR_NO_MORE_FILES);
    }
    let mut output = Vec::new();
    let mut previous: Option<usize> = None;
    let mut consumed = 0;
    let mut partial = false;
    for (name, meta) in entries {
        let encoded = name
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let start = output.len().next_multiple_of(ALIGNMENT);
        if start + layout.name_offset() + encoded.len() > capacity {
            if consumed != 0 || !scan.partial {
                break;
            }
            partial = true;
        }
        if let Some(offset) = previous {
            output[offset..offset + size_of::<u32>()]
                .copy_from_slice(&((start - offset) as u32).to_le_bytes());
        }
        output.resize(start, 0);
        append(
            emu,
            &mut output,
            &format!("{directory}\\{name}"),
            meta,
            &encoded,
            layout,
        )?;
        if partial {
            output.truncate(capacity);
            break;
        }
        consumed += 1;
        previous = Some(start);
        if scan.single {
            break;
        }
    }
    if output.is_empty() {
        return Err(ERROR_MORE_DATA);
    }
    if !emu.maps.validate_write_range(buffer, output.len() as u64)
        || !emu.maps.write_bytes(buffer, &output)
    {
        return Err(ERROR_NOACCESS);
    }
    let cursor = file(emu, handle)?
        .directory_entries
        .as_mut()
        .ok_or(ERROR_INVALID_HANDLE)?;
    cursor.drain(..consumed);
    Ok((output.len(), partial))
}

pub(crate) fn native_query_directory(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let [
        handle,
        event,
        apc,
        context,
        io,
        buffer,
        length,
        class,
        options,
        name,
    ] = call.args(emu)?;
    let (single, restart) = if extended {
        let flags = options as u32;
        if flags & !(SL_RESTART_SCAN | SL_RETURN_SINGLE_ENTRY) != 0 {
            return Ok(ApiExit::Unsupported);
        }
        (
            flags & SL_RETURN_SINGLE_ENTRY != 0,
            flags & SL_RESTART_SCAN != 0,
        )
    } else {
        (options as u8 != 0, call.arg_u8(emu, 10)? != 0)
    };
    let capacity = length as u32 as usize;
    let class = class as u32;
    log_api!(
        emu,
        "handle={handle:#x} class={class} capacity={capacity} filter={name:#x}"
    );
    if event != 0 || apc != 0 || context != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let layout = match class {
        FILE_DIRECTORY_INFORMATION => Layout::Basic,
        FILE_FULL_DIRECTORY_INFORMATION => Layout::Full,
        FILE_BOTH_DIRECTORY_INFORMATION => Layout::Both,
        FILE_ID_BOTH_DIRECTORY_INFORMATION => Layout::IdBoth,
        _ => return Ok(ApiExit::Unsupported),
    };
    if capacity < layout.minimum() {
        return Ok(ApiExit::Return(STATUS_INFO_LENGTH_MISMATCH));
    }
    let width = pointer_size(emu);
    if io == 0
        || buffer == 0
        || !emu.maps.validate_write_range(io, 2 * width)
        || !emu.maps.validate_write_range(buffer, capacity as u64)
    {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    let Ok(guest) = file(emu, handle) else {
        return Ok(ApiExit::Return(STATUS_INVALID_HANDLE));
    };
    if !guest.is_dir() {
        return Ok(ApiExit::Return(STATUS_NOT_A_DIRECTORY));
    }
    let first = guest.directory_entries.is_none();
    if (first || restart) && name != 0 {
        let filter = match read_unicode_string(emu, name) {
            Ok(filter) => filter,
            Err(status) => return Ok(ApiExit::Return(status)),
        };
        if filter.contains(['\\', '/', '\0']) {
            return Ok(ApiExit::Return(STATUS_OBJECT_NAME_INVALID));
        }
        let Ok(guest) = file(emu, handle) else {
            return Ok(ApiExit::Return(STATUS_INVALID_HANDLE));
        };
        guest.directory_filter = (!filter.is_empty()).then_some(filter);
    }
    let scan = Scan {
        restart,
        single,
        partial: first,
    };
    let (status, size) = match query(emu, handle, buffer, capacity, layout, scan) {
        Ok((size, false)) => (STATUS_SUCCESS, size),
        Ok((size, true)) => (STATUS_BUFFER_OVERFLOW, size),
        Err(ERROR_MORE_DATA) => (STATUS_SUCCESS, 0),
        Err(ERROR_NO_MORE_FILES) if first && name != 0 => {
            return Ok(ApiExit::Return(STATUS_NO_SUCH_FILE));
        }
        Err(ERROR_NO_MORE_FILES) => (STATUS_NO_MORE_FILES, 0),
        Err(ERROR_ACCESS_DENIED) => (STATUS_ACCESS_DENIED, 0),
        Err(ERROR_NOACCESS) => (STATUS_ACCESS_VIOLATION, 0),
        Err(_) => (STATUS_UNSUCCESSFUL, 0),
    };
    if !write_pointer(emu, io, status) || !write_pointer(emu, io + width, size as u64) {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    Ok(ApiExit::Return(status))
}
