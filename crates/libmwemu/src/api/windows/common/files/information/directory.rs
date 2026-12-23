//! FILE_ID_BOTH_DIR_INFO pages for GetFileInformationByHandleEx.

#[cfg(windows)]
use std::fs::File;
use std::fs::Metadata;

use super::{allocation_size, file, guest_attributes, information_times, io_error};
use crate::emu::Emu;
use crate::windows::constants::errors::*;
#[cfg(windows)]
use crate::windows::constants::files::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

const ALIGNMENT: usize = size_of::<u64>();
const FILE_ID_OFFSET: usize = 96;
const NAME_OFFSET: usize = FILE_ID_OFFSET + size_of::<u64>();
pub(super) const MIN_SIZE: usize = (NAME_OFFSET + size_of::<u16>()).next_multiple_of(ALIGNMENT);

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
    // No extended attributes or DOS short name.
    output.resize(start + FILE_ID_OFFSET, 0);
    output.extend(file_id(emu, path, metadata).to_le_bytes());
    output.extend_from_slice(name);
    Ok(())
}

pub(super) fn query(
    emu: &mut Emu,
    handle: u64,
    buffer: u64,
    capacity: usize,
    restart: bool,
) -> Result<(), u64> {
    let guest = file(emu, handle)?;
    guest
        .require_directory_read()
        .map_err(|error| io_error(&error, ERROR_ACCESS_DENIED))?;
    let directory = guest.guest_name().trim_end_matches('\\').to_owned();
    if restart || guest.directory_entries.is_none() {
        let entries = emu
            .guest_directory_entries(&format!("{directory}\\"))
            .map_err(|error| io_error(&error, ERROR_ACCESS_DENIED))?;
        file(emu, handle)?.directory_entries = Some(entries.into());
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
    for (name, meta) in entries {
        let encoded = name
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let start = output.len().next_multiple_of(ALIGNMENT);
        if start + NAME_OFFSET + encoded.len() > capacity {
            break;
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
        )?;
        consumed += 1;
        previous = Some(start);
    }
    if consumed == 0 {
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
    Ok(())
}
