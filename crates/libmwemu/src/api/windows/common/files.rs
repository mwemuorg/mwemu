use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::trace::input_string;

pub(crate) mod cleanup;
pub(crate) mod information;
pub(crate) mod legacy;
pub(crate) mod lz;
pub(crate) mod mutation;
pub(crate) use mutation::rename;
pub(crate) mod names;
mod native;
pub(crate) use native::{native_query_attributes, open_native_file};
pub(crate) mod search;
pub(crate) mod volume;
pub(crate) use information::{native_query_directory, native_query_file, native_set_file};
pub(crate) use volume::drive_number_type;

use std::fs::Metadata;
use std::io::{self, SeekFrom};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::emu::Emu;
use crate::emu::object_handle::{FileHandle, NativeObject};
use crate::maps::mem64::Permission;
use crate::winapi::common::guest_files::GuestFileRead;
use crate::winapi::common::memory::{
    pointer_size, read_array, read_guest_bytes, read_pointer, write_pointer,
};
use crate::winapi::common::{file_names, guest_files, heap, ipc, wait};
use crate::winapi::environment_store;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{GENERIC_READ, GENERIC_WRITE};
use crate::windows::constants::time::{
    FILETIME_TICKS_PER_SECOND, NANOSECONDS_PER_FILETIME_TICK, UNIX_EPOCH_AS_FILETIME,
};
use crate::windows::structures::{Peb64, RtlUserProcessParameters64};
use crate::windows::time::filetime_ticks;
use goblin::pe::header::COFF_MACHINE_X86;

const SECTORS_PER_CLUSTER: u32 = 8;
const BYTES_PER_SECTOR: u32 = 512;
const FREE_CLUSTERS: u32 = 100_000;
const TOTAL_CLUSTERS: u32 = 200_000;

const STD_OUTPUT_PREVIEW_LEN: usize = 4096;

pub(crate) fn io_error(error: &io::Error, fallback: u64) -> u64 {
    match error.kind() {
        io::ErrorKind::NotFound => ERROR_FILE_NOT_FOUND,
        io::ErrorKind::NotADirectory => ERROR_PATH_NOT_FOUND,
        io::ErrorKind::DirectoryNotEmpty => ERROR_DIR_NOT_EMPTY,
        io::ErrorKind::IsADirectory => ERROR_ACCESS_DENIED,
        io::ErrorKind::PermissionDenied => ERROR_ACCESS_DENIED,
        io::ErrorKind::AlreadyExists => ERROR_FILE_EXISTS,
        io::ErrorKind::InvalidInput => ERROR_INVALID_PARAMETER,
        _ => fallback,
    }
}

fn file(emu: &mut Emu, handle: u64) -> Result<&mut FileHandle, u64> {
    let key = u32::try_from(handle).map_err(|_| ERROR_INVALID_HANDLE)?;
    emu.handle_management
        .get_mut_file_handle(key)
        .ok_or(ERROR_INVALID_HANDLE)
}

pub(crate) fn to_filetime(time: SystemTime) -> u64 {
    let delta = time.duration_since(UNIX_EPOCH);
    let after_epoch = delta.is_ok();
    let duration = delta.unwrap_or_else(|before| before.duration());
    let ticks = filetime_ticks(duration);
    if after_epoch {
        UNIX_EPOCH_AS_FILETIME.saturating_add(ticks)
    } else {
        UNIX_EPOCH_AS_FILETIME.saturating_sub(ticks)
    }
}

fn read_filetime(emu: &Emu, address: u64) -> Result<Option<SystemTime>, u64> {
    if address == 0 {
        return Ok(None);
    }
    let ticks = read_array(emu, address)
        .map(i64::from_le_bytes)
        .ok_or(ERROR_NOACCESS)?;
    // These controls do not supply a replacement timestamp.
    match ticks {
        -2..=0 => return Ok(None),
        ..-2 => return Err(ERROR_INVALID_PARAMETER),
        _ => {}
    }
    let ticks = ticks as u64;
    let delta = ticks.abs_diff(UNIX_EPOCH_AS_FILETIME);
    let elapsed = Duration::new(
        delta / FILETIME_TICKS_PER_SECOND,
        (delta % FILETIME_TICKS_PER_SECOND) as u32 * NANOSECONDS_PER_FILETIME_TICK,
    );
    let time = if ticks < UNIX_EPOCH_AS_FILETIME {
        UNIX_EPOCH.checked_sub(elapsed)
    } else {
        UNIX_EPOCH.checked_add(elapsed)
    };
    time.map(Some).ok_or(ERROR_INVALID_PARAMETER)
}

fn get_file_times(emu: &mut Emu, handle: u64, outputs: [u64; 3]) -> Result<(), u64> {
    let times = file(emu, handle)?
        .times()
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    if outputs
        .iter()
        .any(|&p| p != 0 && !emu.maps.validate_write_range(p, size_of::<u64>() as u64))
    {
        return Err(ERROR_NOACCESS);
    }
    for (address, time) in outputs.into_iter().zip(times) {
        if address != 0
            && !emu
                .maps
                .write_bytes(address, &to_filetime(time).to_le_bytes())
        {
            return Err(ERROR_NOACCESS);
        }
    }
    Ok(())
}

fn set_file_times(emu: &mut Emu, handle: u64, inputs: [u64; 3]) -> Result<(), u64> {
    let [creation, access, write] = inputs;
    let created = read_filetime(emu, creation)?;
    let accessed = read_filetime(emu, access)?;
    let written = read_filetime(emu, write)?;
    file(emu, handle)?
        .set_times(created, accessed, written)
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))
}

fn file_times(emu: &mut Emu, call: WindowsAbi, set: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let pointers = [call.arg(emu, 1)?, call.arg(emu, 2)?, call.arg(emu, 3)?];
    let result = if set {
        set_file_times(emu, handle, pointers)
    } else {
        get_file_times(emu, handle, pointers)
    };
    log_api!(emu, "handle={handle:#x} => {result:?}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn query_metadata(emu: &Emu, pointer: u64, wide: bool) -> Result<Metadata, u64> {
    query_attributes_and_metadata(emu, pointer, wide).map(|(_, metadata)| metadata)
}

fn guest_attributes(emu: &Emu, path: &str, metadata: &Metadata) -> u32 {
    let host = attribute_bits(metadata);
    let Some(attributes) = emu
        .windows_file_system
        .as_ref()
        .and_then(|fs| fs.file_attributes(path))
    else {
        return host;
    };
    let mutable = if metadata.is_dir() {
        DOS_ATTRIBUTES | FILE_ATTRIBUTE_READONLY
    } else {
        DOS_ATTRIBUTES
    };
    let attributes = (host & !(mutable as u32)) | attributes.flags;
    if attributes == 0 {
        FILE_ATTRIBUTE_NORMAL as u32
    } else {
        attributes
    }
}

const DOS_ATTRIBUTES: usize =
    FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;

fn query_attributes_and_metadata(
    emu: &Emu,
    pointer: u64,
    wide: bool,
) -> Result<(u32, Metadata), u64> {
    if pointer == 0 {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let path = absolute_guest_path(emu, pointer, wide)?;
    let meta = emu
        .guest_file_metadata(&path)
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    Ok((guest_attributes(emu, &path, &meta), meta))
}

pub(crate) fn absolute_guest_path(emu: &Emu, pointer: u64, wide: bool) -> Result<String, u64> {
    let path = file_names::encoding(emu, wide).read(emu, pointer)?;
    if path.is_empty() {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let path = file_names::absolute_path(&emu.cfg.cwd_path, path)?;
    String::from_utf16(&path).map_err(|_| ERROR_INVALID_PARAMETER)
}

#[cfg(windows)]
fn attribute_bits(metadata: &Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes()
}

#[cfg(not(windows))]
fn attribute_bits(metadata: &Metadata) -> u32 {
    let mut bits = if metadata.is_dir() {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_ARCHIVE
    };
    if metadata.permissions().readonly() {
        bits |= FILE_ATTRIBUTE_READONLY;
    }
    bits as u32
}

pub(crate) enum FileQuery {
    Attributes,
    Extended,
    FromApp,
    Exists,
}

pub(crate) fn query_attributes(
    emu: &mut Emu,
    call: WindowsAbi,
    wide: bool,
    query: FileQuery,
) -> ApiResult {
    let extended = matches!(query, FileQuery::Extended | FileQuery::FromApp);
    let path = call.arg(emu, 0)?;

    let detail = if extended {
        Some((call.arg_u32(emu, 1)?, call.arg(emu, 2)?))
    } else {
        None
    };
    log_api!(
        emu,
        "path={}",
        input_string(emu, path, file_names::encoding(emu, wide))
    );
    let result = match detail {
        Some((level, _)) if level != GET_FILEEX_INFO_STANDARD => Err(ERROR_INVALID_PARAMETER),
        Some((_, output)) => {
            query_attributes_and_metadata(emu, path, wide).and_then(|(flags, metadata)| {
                let bytes = attribute_data(&metadata, flags);
                if output != 0
                    && emu.maps.validate_write_range(output, bytes.len() as u64)
                    && emu.maps.write_bytes(output, &bytes)
                {
                    Ok(1)
                } else {
                    Err(ERROR_NOACCESS)
                }
            })
        }
        None => query_attributes_and_metadata(emu, path, wide).map(|(flags, _)| match query {
            FileQuery::Exists => 1,
            _ => flags as u64,
        }),
    };
    log_api!(emu, "result={result:?}");
    if result.is_ok() && matches!(query, FileQuery::FromApp) {
        emu.set_last_error(ERROR_SUCCESS);
    }
    let value = result.unwrap_or_else(|error| {
        if path != 0 || !matches!(query, FileQuery::Exists) {
            emu.set_last_error(error);
        }
        if matches!(query, FileQuery::Attributes) {
            u64::from(INVALID_FILE_ATTRIBUTES)
        } else {
            0
        }
    });
    Ok(ApiExit::Return(value))
}

fn metadata_times(metadata: &Metadata) -> [u64; 3] {
    [metadata.created(), metadata.accessed(), metadata.modified()]
        .map(|time| time.map(to_filetime).unwrap_or(0))
}

fn attribute_data(metadata: &Metadata, attributes: u32) -> Vec<u8> {
    let mut bytes = attributes.to_le_bytes().to_vec();
    for time in metadata_times(metadata) {
        bytes.extend_from_slice(&time.to_le_bytes());
    }
    let size = metadata.len();
    bytes.extend_from_slice(&((size >> u32::BITS) as u32).to_le_bytes());
    bytes.extend_from_slice(&(size as u32).to_le_bytes());
    bytes
}

fn open_win32_file(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let name_ptr = call.arg(emu, 0)?;
    let access = call.arg_u32(emu, 1)?;
    let share = call.arg_u32(emu, 2)?;

    let (disposition, attributes) = if extended {
        let disposition = call.arg_u32(emu, 3)?;
        let params = call.arg(emu, 4)?;
        (disposition, extended_attributes(emu, params))
    } else {
        let disposition = call.arg_u32(emu, 4)?;
        let attributes = call.arg_u32(emu, 5)?;
        (disposition, Ok(attributes))
    };
    let name = file_names::encoding(emu, wide)
        .read(emu, name_ptr)
        .and_then(|path| {
            if path.is_empty() {
                return Err(ERROR_PATH_NOT_FOUND);
            }
            let name = if file_names::is_null_device(emu, &path)? {
                r"\??\NUL".to_owned()
            } else {
                let full = file_names::absolute_path(&emu.cfg.cwd_path, path)?;
                String::from_utf16(&full).map_err(|_| ERROR_INVALID_PARAMETER)?
            };
            Ok(name)
        });
    log_api!(
        emu,
        "path={name:?} access={access:#x} disposition={disposition}"
    );
    let result = match (attributes, name) {
        (Ok(flags), Ok(name)) => {
            let Some(result) = open_file(emu, name, access, disposition, flags, share) else {
                return Ok(ApiExit::Stopped);
            };
            result
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
    };
    let handle = match result {
        Ok((handle, existed)) => {
            if matches!(disposition as usize, OPEN_ALWAYS | CREATE_ALWAYS) {
                emu.set_last_error(if existed {
                    ERROR_ALREADY_EXISTS
                } else {
                    ERROR_SUCCESS
                });
            }
            handle
        }
        Err(error) => {
            emu.set_last_error(error);
            if emu.cfg.arch.is_64bits() {
                INVALID_HANDLE_VALUE_64
            } else {
                INVALID_HANDLE_VALUE_32
            }
        }
    };
    Ok(ApiExit::Return(handle))
}

fn open_file(
    emu: &mut Emu,
    name: String,
    access: u32,
    disposition: u32,
    flags: u32,
    share: u32,
) -> Option<Result<(u64, bool), u64>> {
    if name.eq_ignore_ascii_case(r"\??\NUL") {
        if !matches!(
            disposition as usize,
            OPEN_EXISTING | OPEN_ALWAYS | CREATE_ALWAYS
        ) {
            return Some(Err(ERROR_INVALID_PARAMETER));
        }
        let file = FileHandle::null_device(name, access, flags, share);
        let handle = emu.handle_management.insert_file_handle(file);
        return Some(Ok((handle as u64, true)));
    }
    if let Some(result) = ipc::open(emu, &name, access, disposition, flags) {
        return Some(result.map(|handle| (handle, false)));
    }
    if disposition as usize == OPEN_EXISTING
        && matches!(access, GENERIC_READ | FILE_READ_DATA)
        && flags as usize
            & (FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
            == 0
    {
        match guest_files::read_file(emu, &name, share) {
            GuestFileRead::File(bytes) => {
                let file = FileHandle::from_guest_bytes(name, bytes, access, flags, share);
                return Some(Ok((
                    u64::from(emu.handle_management.insert_file_handle(file)),
                    true,
                )));
            }
            GuestFileRead::Failed(status) => return Some(Err(guest_files::win32_error(status))),
            GuestFileRead::Stopped => return None,
            GuestFileRead::NotIntercepted => {}
        }
    }
    Some(
        FileHandle::open(emu, name, access, disposition, flags, share)
            .map(|(file, existed)| {
                information::remember_created_file(emu, &file, disposition, existed);
                (
                    u64::from(emu.handle_management.insert_file_handle(file)),
                    existed,
                )
            })
            .map_err(|error| {
                error
                    .downcast_ref::<io::Error>()
                    .map_or(ERROR_INVALID_PARAMETER, |e| {
                        io_error(e, ERROR_ACCESS_DENIED)
                    })
            }),
    )
}

fn extended_attributes(emu: &Emu, pointer: u64) -> Result<u32, u64> {
    if pointer == 0 {
        return Ok(FILE_ATTRIBUTE_NORMAL as u32);
    }
    // Four DWORDs followed by two guest pointers in CREATEFILE2_EXTENDED_PARAMETERS.
    let expected = 4 * size_of::<u32>() + 2 * pointer_size(emu) as usize;
    let header = read_array::<16>(emu, pointer).ok_or(ERROR_NOACCESS)?;
    let word = |offset: usize| {
        u32::from_le_bytes([
            header[offset],
            header[offset + 1],
            header[offset + 2],
            header[offset + 3],
        ])
    };
    if word(0) != expected as u32 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if !(16..expected).all(|offset| {
        pointer
            .checked_add(offset as u64)
            .and_then(|p| emu.maps.read_byte(p))
            .is_some()
    }) {
        return Err(ERROR_NOACCESS);
    }
    Ok(word(4) | word(8))
}

pub(crate) fn get_file_size(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = if (extended && output == 0)
        || (output != 0
            && !emu.maps.validate_write_range(
                output,
                if extended {
                    size_of::<u64>()
                } else {
                    size_of::<u32>()
                } as u64,
            )) {
        Err(ERROR_NOACCESS)
    } else {
        file(emu, handle).and_then(|file| file.length().map_err(|e| io_error(&e, ERROR_READ_FAULT)))
    };
    log_api!(emu, "handle=0x{:x} => {:?}", handle, result);
    let value = match result {
        Ok(size) => {
            if extended {
                emu.maps.write_qword(output, size);
            } else if output != 0 {
                emu.maps.write_dword(output, (size >> u32::BITS) as u32);
            }
            // INVALID_FILE_SIZE is also a valid low DWORD.
            emu.set_last_error(0);
            if extended { 1 } else { size as u32 as u64 }
        }
        Err(error) => {
            emu.set_last_error(error);
            if extended { 0 } else { INVALID_FILE_SIZE }
        }
    };
    Ok(ApiExit::Return(value))
}

fn seek(
    emu: &mut Emu,
    handle: u64,
    distance: i64,
    method: u32,
    low_only: bool,
) -> Result<u64, u64> {
    let file = file(emu, handle)?;
    let start = match method {
        FILE_BEGIN => 0,
        FILE_CURRENT => file.get_position(),
        FILE_END => file.length().map_err(|e| io_error(&e, ERROR_READ_FAULT))?,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    let position = start
        .checked_add_signed(distance)
        .ok_or(ERROR_NEGATIVE_SEEK)?;
    if low_only && position > u32::MAX as u64 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    file.seek(SeekFrom::Start(position))
        .map_err(|e| io_error(&e, ERROR_NEGATIVE_SEEK))
}

fn set_file_pointer(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let low = call.arg(emu, 1)?;
    let handle = call.arg(emu, 0)?;
    let split_distance = extended && !emu.cfg.arch.is_64bits();
    let output = call.arg(emu, if split_distance { 3 } else { 2 })?;
    let method = call.arg_u32(emu, if split_distance { 4 } else { 3 })?;
    let distance = if split_distance {
        Some(((call.arg(emu, 2)? << u32::BITS) | low) as i64)
    } else if extended {
        Some(low as i64)
    } else if output != 0 {
        emu.maps
            .read_dword(output)
            .map(|high| (((high as u64) << u32::BITS) | low as u32 as u64) as i64)
    } else {
        Some(low as i32 as i64)
    };
    let result = if output != 0
        && !emu.maps.validate_write_range(
            output,
            if extended {
                size_of::<u64>()
            } else {
                size_of::<u32>()
            } as u64,
        ) {
        Err(ERROR_NOACCESS)
    } else {
        distance
            .ok_or(ERROR_NOACCESS)
            .and_then(|distance| seek(emu, handle, distance, method, !extended && output == 0))
    };
    log_api!(
        emu,
        "handle=0x{:x} distance={:?} method={} => {:?}",
        handle,
        distance,
        method,
        result
    );
    let value = match result {
        Ok(position) => {
            if output != 0 {
                if extended {
                    emu.maps.write_qword(output, position);
                } else {
                    emu.maps.write_dword(output, (position >> u32::BITS) as u32);
                }
            }
            emu.set_last_error(0);
            if extended { 1 } else { position as u32 as u64 }
        }
        Err(error) => {
            emu.set_last_error(error);
            if extended {
                0
            } else {
                INVALID_SET_FILE_POINTER
            }
        }
    };
    Ok(ApiExit::Return(value))
}

struct Overlapped {
    address: u64,
    offset: u64,
    event_id: Option<u64>,
}

impl Overlapped {
    fn load(emu: &mut Emu, overlapped: u64) -> Result<Self, u64> {
        let width = pointer_size(emu);
        let offset_field = 2 * width;
        let event_field = offset_field + size_of::<u64>() as u64;
        if !emu
            .maps
            .validate_write_range(overlapped, event_field + width)
        {
            return Err(ERROR_NOACCESS);
        }
        let offset = emu
            .maps
            .read_qword(overlapped + offset_field)
            .ok_or(ERROR_NOACCESS)?;
        let event = read_pointer(emu, overlapped + event_field).ok_or(ERROR_NOACCESS)?;
        let event_id = if event == 0 {
            None
        } else {
            if !wait::is_notification_event(emu, event) {
                return Err(ERROR_INVALID_HANDLE);
            }
            emu.handle_management.waitable_id(event)
        };
        Ok(Self {
            address: overlapped,
            offset,
            event_id,
        })
    }

    fn complete(&self, emu: &mut Emu, status: u64, count: usize) {
        let high = self.address + pointer_size(emu);
        write_pointer(emu, self.address, status);
        write_pointer(emu, high, count as u64);
        if let Some(event) = self
            .event_id
            .and_then(|id| emu.handle_management.waitable(id))
        {
            event.set_event(true);
        }
    }

    fn read_at(&self, emu: &mut Emu, handle: u64, buffer: u64, size: usize) -> Result<usize, u64> {
        // A synchronous handle accepts an explicit offset without queuing an I/O request.
        if file(emu, handle)?.is_overlapped() {
            return Err(ERROR_NOT_SUPPORTED);
        }
        let count = transfer(emu, handle, buffer, size, false, Some(self.offset))?;
        if count == 0 && size != 0 {
            self.complete(emu, STATUS_END_OF_FILE, 0);
            return Err(ERROR_HANDLE_EOF);
        }
        self.complete(emu, STATUS_SUCCESS, count);
        Ok(count)
    }
}

fn change_file_lock(emu: &mut Emu, call: WindowsAbi, unlock: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let flags = if unlock { 0 } else { call.arg_u32(emu, 1)? };
    let reserved_index = if unlock { 1 } else { 2 };
    let reserved = call.arg_u32(emu, reserved_index)?;
    let low = call.arg_u32(emu, reserved_index + 1)?;
    let high = call.arg_u32(emu, reserved_index + 2)?;
    let length = (high as u64) << u32::BITS | low as u64;
    let overlapped = call.arg(emu, reserved_index + 3)?;
    log_api!(
        emu,
        "handle={handle:#x} flags={flags:#x} length={length} overlapped={overlapped:#x}"
    );
    let result = (|| {
        if reserved != 0
            || flags & !(LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY) != 0
            || overlapped == 0
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let request = Overlapped::load(emu, overlapped)?;
        let offset = request.offset;
        let end = offset.checked_add(length).ok_or(ERROR_INVALID_PARAMETER)?;
        emu.handle_management.change_file_lock(
            handle,
            offset..end,
            flags & LOCKFILE_EXCLUSIVE_LOCK != 0,
            unlock,
        )?;
        request.complete(emu, STATUS_SUCCESS, 0);
        Ok(())
    })();
    match result {
        Ok(()) => Ok(ApiExit::Return(1)),
        Err(ERROR_LOCK_VIOLATION) if flags & LOCKFILE_FAIL_IMMEDIATELY == 0 => {
            Ok(ApiExit::Unsupported)
        }
        Err(error) => {
            emu.set_last_error(error);
            Ok(ApiExit::Return(0))
        }
    }
}

// The guest x64 loader duplicates its ConDrv output handle for stderr.
// Consult the live process parameters so a reused handle cannot redirect a file.
fn native_console_output(emu: &Emu, handle: u64) -> Result<Option<u32>, u64> {
    let Some(NativeObject::ConsoleDevice { access, .. }) =
        emu.handle_management.native_object(handle)
    else {
        return Ok(None);
    };
    if access & (FILE_WRITE_DATA | GENERIC_WRITE) == 0 {
        return Err(ERROR_ACCESS_DENIED);
    }
    let params = emu
        .maps
        .get_map_by_name("peb")
        .and_then(|peb| {
            emu.maps
                .read_qword(peb.get_base() + Peb64::PROCESS_PARAMETERS_OFFSET)
        })
        .filter(|&address| address != 0)
        .ok_or(ERROR_INVALID_HANDLE)?;
    for (offset, selector) in [
        (
            RtlUserProcessParameters64::STANDARD_OUTPUT_OFFSET,
            STD_OUTPUT_HANDLE,
        ),
        (
            RtlUserProcessParameters64::STANDARD_ERROR_OFFSET,
            STD_ERROR_HANDLE,
        ),
    ] {
        if params
            .checked_add(offset)
            .and_then(|at| emu.maps.read_qword(at))
            == Some(handle)
        {
            return Ok(Some(selector));
        }
    }
    Err(ERROR_INVALID_HANDLE)
}

fn transfer(
    emu: &mut Emu,
    handle: u64,
    buffer: u64,
    size: usize,
    write: bool,
    offset: Option<u64>,
) -> Result<usize, u64> {
    if size as u64 > emu.maps.max_alloc_size
        && (write || emu.handle_management.file_handle(handle).is_none())
    {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let accessible = if write {
        emu.maps.can_access_range(buffer, size, Permission::READ)
    } else {
        emu.maps.validate_write_range(buffer, size as u64)
    };
    if size != 0 && !accessible {
        return Err(ERROR_NOACCESS);
    }
    emu.handle_management
        .check_file_locks(handle, offset, size, write)?;
    if offset.is_none()
        && let Some(result) = ipc::transfer(emu, handle, buffer, size, write)
    {
        return result;
    }
    if write {
        let bytes = read_guest_bytes(emu, buffer, size).ok_or(ERROR_NOACCESS)?;
        let standard = handle == (handle as u32 as u64) || handle == (handle as i32 as i64 as u64);
        let selector = native_console_output(emu, handle)?
            .or_else(|| {
                emu.handle_management
                    .console(handle)
                    .map(|(selector, _)| selector)
            })
            .or_else(|| standard.then_some(handle as u32));
        if matches!(selector, Some(STD_OUTPUT_HANDLE | STD_ERROR_HANDLE)) {
            if selector == Some(STD_OUTPUT_HANDLE) {
                emu.emulated_stdout.extend_from_slice(&bytes);
            }
            log_api!(
                emu,
                "standard handle=0x{:x}> {}",
                handle,
                String::from_utf8_lossy(&bytes[..bytes.len().min(STD_OUTPUT_PREVIEW_LEN)])
            );
            return Ok(size);
        }
        file(emu, handle)?
            .write(&bytes)
            .map_err(|e| io_error(&e, ERROR_WRITE_FAULT))
    } else {
        let guest = file(emu, handle)?;
        let remaining = guest
            .length()
            .map_err(|e| io_error(&e, ERROR_READ_FAULT))?
            .saturating_sub(offset.unwrap_or_else(|| guest.get_position()));
        let requested = (size as u64).min(remaining) as usize;
        let original_position = guest.get_position();
        let seek = offset.filter(|_| requested != 0);
        if let Some(start) = seek {
            guest
                .seek(SeekFrom::Start(start))
                .map_err(|e| io_error(&e, ERROR_READ_FAULT))?;
        }
        let result = read_chunks(emu, handle, buffer, requested);
        if result.is_err() && seek.is_some() {
            let _ = file(emu, handle)?.seek(SeekFrom::Start(original_position));
        }
        result
    }
}

fn read_chunks(emu: &mut Emu, handle: u64, buffer: u64, requested: usize) -> Result<usize, u64> {
    const CHUNK_SIZE: u64 = 64 * 1024;
    let limit = emu.maps.max_alloc_size.min(CHUNK_SIZE) as usize;
    if limit == 0 && requested != 0 {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let mut bytes = vec![0; requested.min(limit)];
    let mut total = 0;
    loop {
        // Even a zero-length read checks access rights on the guest file.
        let chunk = bytes.len().min(requested - total);
        let read = file(emu, handle)?
            .read(&mut bytes[..chunk])
            .map_err(|error| io_error(&error, ERROR_READ_FAULT))?;
        if read != 0 && !emu.maps.write_bytes(buffer + total as u64, &bytes[..read]) {
            return Err(ERROR_NOACCESS);
        }
        total += read;
        if total == requested || read < chunk {
            return Ok(total);
        }
    }
}

fn read_write_file(emu: &mut Emu, call: WindowsAbi, write: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let buffer = call.arg(emu, 1)?;
    let size = call.arg_u32(emu, 2)? as usize;
    let count = call.arg(emu, 3)?;
    let overlapped = call.arg(emu, 4)?;
    log_api!(
        emu,
        "handle=0x{:x} buffer=0x{:x} size={} overlapped=0x{:x}",
        handle,
        buffer,
        size,
        overlapped
    );
    let valid_count = if count == 0 {
        overlapped != 0
    } else {
        emu.maps
            .validate_write_range(count, size_of::<u32>() as u64)
            && emu.maps.write_dword(count, 0)
    };
    let result = if !valid_count {
        Err(ERROR_NOACCESS)
    } else if overlapped == 0 {
        match transfer(emu, handle, buffer, size, write, None) {
            Err(ERROR_INVALID_HANDLE) if write => {
                match guest_files::write_file(emu, handle, buffer, size) {
                    Ok(written) => Ok(written),
                    Err(guest_files::Failure::Stopped) => return Ok(ApiExit::Stopped),
                    Err(
                        guest_files::Failure::Status(status)
                        | guest_files::Failure::UnsupportedSection(status),
                    ) => Err(guest_files::win32_error(status)),
                }
            }
            result => result,
        }
    } else if write {
        Err(ERROR_NOT_SUPPORTED)
    } else {
        Overlapped::load(emu, overlapped)
            .and_then(|request| request.read_at(emu, handle, buffer, size))
    };
    let success = match result {
        Ok(bytes) => {
            if count != 0 {
                emu.maps.write_dword(count, bytes as u32);
            }
            true
        }
        Err(error) => {
            emu.set_last_error(error);
            false
        }
    };
    if write {
        emu.count_write += 1;
    } else {
        emu.count_read += 1;
    }
    Ok(ApiExit::Return(success as u64))
}

fn flush_file(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let result = file(emu, handle).and_then(|file| {
        file.flush()
            .map_err(|error| io_error(&error, ERROR_WRITE_FAULT))
    });
    log_api!(emu, "handle=0x{:x} => {:?}", handle, result);
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

fn set_end_of_file(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let result = file(emu, handle).and_then(|file| {
        file.set_end_of_file()
            .map_err(|error| io_error(&error, ERROR_WRITE_FAULT))
    });
    log_api!(emu, "handle=0x{:x} => {:?}", handle, result);
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

fn get_file_type(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let ty = if let Ok(guest) = file(emu, handle) {
        if guest.is_null_device() {
            FILE_TYPE_CHAR
        } else {
            FILE_TYPE_DISK
        }
    } else if emu.ipc.contains(handle) {
        FILE_TYPE_PIPE
    } else if emu.handle_management.is_console_device(handle)
        || emu.handle_management.console(handle).is_some()
        || (handle == u64::from(handle as u32) || handle == handle as i32 as i64 as u64)
            && matches!(
                handle as u32,
                STD_INPUT_HANDLE | STD_OUTPUT_HANDLE | STD_ERROR_HANDLE
            )
    {
        FILE_TYPE_CHAR
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        FILE_TYPE_UNKNOWN
    };
    log_api!(emu, "handle={handle:#x} => {ty}");
    Ok(ApiExit::Return(ty))
}

fn get_disk_free_space(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let root_ptr = call.arg(emu, 0)?;
    let outputs = [
        (call.arg(emu, 1)?, SECTORS_PER_CLUSTER),
        (call.arg(emu, 2)?, BYTES_PER_SECTOR),
        (call.arg(emu, 3)?, FREE_CLUSTERS),
        (call.arg(emu, 4)?, TOTAL_CLUSTERS),
    ];
    let root = volume::check_disk_directory(emu, root_ptr, wide);
    log_api!(emu, "root={root_ptr:#x} => {root:?}");
    if let Err(error) = root {
        emu.set_last_error(error);
        return Ok(ApiExit::Return(0));
    }
    if outputs.iter().any(|(address, _)| {
        *address != 0
            && !emu
                .maps
                .validate_write_range(*address, size_of::<u32>() as u64)
    }) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    for (address, value) in outputs {
        if address != 0 {
            emu.maps.write_dword(address, value);
        }
    }
    Ok(ApiExit::Return(1))
}

fn set_current_directory(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let path_ptr = call.arg(emu, 0)?;
    let path = absolute_guest_path(emu, path_ptr, wide).and_then(|path| {
        match emu.guest_file_metadata(&path) {
            Ok(meta) if meta.is_dir() => Ok(path),
            Ok(_) => Err(ERROR_DIRECTORY),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(ERROR_PATH_NOT_FOUND),
            Err(error) => Err(io_error(&error, ERROR_PATH_NOT_FOUND)),
        }
    });
    log_api!(emu, "path={:?}", path);
    match path {
        Ok(path) => {
            emu.cfg.cwd_path = path;
            Ok(ApiExit::Return(1))
        }
        Err(error) => {
            emu.set_last_error(error);
            Ok(ApiExit::Return(0))
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Directory {
    Windows,
    System,
    Temporary,
    Temporary2,
    Wow64,
    Wow64Machine,
    Current,
}

fn directory_path(emu: &mut Emu, call: WindowsAbi, wide: bool, directory: Directory) -> ApiResult {
    let size_first = matches!(
        directory,
        Directory::Temporary | Directory::Temporary2 | Directory::Current
    );

    let buffer = call.arg(emu, usize::from(size_first))?;
    let capacity = call.arg_u32(emu, usize::from(!size_first))? as usize;
    let mut path = match directory {
        Directory::Windows => emu.cfg.windows_directory.clone(),
        Directory::System => emu.cfg.system_directory.clone(),
        Directory::Wow64 | Directory::Wow64Machine => {
            if matches!(directory, Directory::Wow64Machine)
                && call.arg_u16(emu, 2)? != COFF_MACHINE_X86
            {
                emu.set_last_error(ERROR_BAD_ARGUMENTS);
                return Ok(ApiExit::Return(0));
            }
            file_names::wow64_directory(emu)
        }
        Directory::Temporary2 if emu.cfg.user_name.eq_ignore_ascii_case("SYSTEM") => {
            let key: Vec<_> = "SystemTemp".encode_utf16().collect();
            environment_store::process(emu)
                .get(&key)
                .and_then(|v| String::from_utf16(v).ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        r"{}\SystemTemp",
                        emu.cfg.windows_directory.trim_end_matches('\\')
                    )
                })
        }
        Directory::Temporary2 => emu.cfg.temp_path.clone(),
        Directory::Temporary => emu.cfg.temp_path.clone(),
        Directory::Current => emu.cfg.cwd_path.clone(),
    };
    if matches!(directory, Directory::Temporary | Directory::Temporary2) && !path.ends_with('\\') {
        path.push('\\');
    }
    let codec = file_names::encoding(emu, wide);
    let bytes = codec.terminated(&path.encode_utf16().collect::<Vec<_>>());
    let length = bytes.len() / codec.width() - 1;
    log_api!(
        emu,
        "buffer=0x{:x} capacity={} length={}",
        buffer,
        capacity,
        length
    );
    let result = if capacity <= length {
        length + 1
    } else if buffer == 0
        || !emu.maps.validate_write_range(buffer, bytes.len() as u64)
        || !emu.maps.write_bytes(buffer, &bytes)
    {
        emu.set_last_error(ERROR_NOACCESS);
        0
    } else {
        length
    };
    Ok(ApiExit::Return(result as u64))
}

fn reparse_query(file: &FileHandle) -> Option<u64> {
    if file.is_null_device() {
        return Some(ERROR_INVALID_FUNCTION);
    }

    // FILE_FLAG_OPEN_REPARSE_POINT controls opening, not whether the file has a tag.
    let backing = match file.open_file() {
        Ok(backing) => backing,
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            return Some(ERROR_NOT_A_REPARSE_POINT);
        }
        Err(_) => return Some(ERROR_INVALID_HANDLE),
    };
    match backing.metadata() {
        Ok(info) if attribute_bits(&info) & FILE_ATTRIBUTE_REPARSE_POINT != 0 => None,
        Ok(_) => Some(ERROR_NOT_A_REPARSE_POINT),
        Err(error) => Some(io_error(&error, ERROR_INVALID_FUNCTION)),
    }
}

pub(crate) fn device_io_control(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [
        device,
        code,
        input,
        input_size,
        output,
        output_size,
        returned,
        overlapped,
    ] = call.args(emu)?;
    log_api!(
        emu,
        "device={device:#x} control_code={:#x} input={input:#x} input_size={} output={output:#x} output_size={} bytes_returned={returned:#x} overlapped={overlapped:#x}",
        code as u32,
        input_size as u32,
        output_size as u32
    );
    let console = emu.handle_management.console(device).is_some()
        || emu.handle_management.is_console_device(device);
    let native_file = emu.file_handles.contains_key(&device);
    let writable = returned == 0
        || emu
            .maps
            .validate_write_range(returned, size_of::<u32>() as u64);
    let handle = file(emu, device);
    let error = if !console && !native_file && handle.is_err() {
        ERROR_INVALID_HANDLE
    } else if !writable {
        ERROR_NOACCESS
    } else if code as u32 != FSCTL_GET_REPARSE_POINT || overlapped != 0 {
        return Ok(ApiExit::Unsupported);
    } else if returned == 0 {
        ERROR_INVALID_PARAMETER
    } else {
        let status = match handle {
            Ok(file) => reparse_query(file),
            Err(_) if console => Some(ERROR_INVALID_FUNCTION),
            Err(_) => Some(ERROR_NOT_A_REPARSE_POINT),
        };
        let Some(error) = status else {
            return Ok(ApiExit::Unsupported);
        };
        if emu.maps.write_dword(returned, 0) {
            error
        } else {
            ERROR_NOACCESS
        }
    };
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

pub(crate) fn nt_transfer_file(emu: &mut Emu, call: WindowsAbi, write: bool) -> ApiResult {
    let api = if write { "NtWriteFile" } else { "NtReadFile" };

    let [handle, event, apc, context, iosb, buf, len, offset, key] = call.args(emu)?;
    log_api!(emu, "handle=0x{:x} size={}", handle, len as u32);
    if event != 0 || apc != 0 || context != 0 || (write && offset != 0) || key != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let width = pointer_size(emu);
    let status = if iosb == 0 || !emu.maps.validate_write_range(iosb, width * 2) {
        STATUS_ACCESS_VIOLATION
    } else {
        let byte_offset = if offset == 0 {
            Ok(None)
        } else {
            match emu.maps.read_qword(offset).map(|value| value as i64) {
                Some(FILE_USE_FILE_POINTER_POSITION) => Ok(None),
                Some(value) if value >= 0 => Ok(Some(value as u64)),
                Some(_) => Err(STATUS_INVALID_PARAMETER),
                None => Err(STATUS_ACCESS_VIOLATION),
            }
        };
        let offset = match byte_offset {
            Ok(offset) => offset,
            Err(status) => {
                return Ok(ApiExit::Return(status));
            }
        };
        let result = transfer(emu, handle, buf, len as u32 as usize, write, offset);
        let (status, bytes) = match result {
            Ok(0) if !write && len as u32 != 0 && file(emu, handle).is_ok() => {
                (STATUS_END_OF_FILE, 0)
            }
            Ok(transferred) => (STATUS_SUCCESS, transferred as u64),
            Err(ERROR_INVALID_HANDLE) => (STATUS_INVALID_HANDLE, 0),
            Err(ERROR_LOCK_VIOLATION) => (STATUS_FILE_LOCK_CONFLICT, 0),
            Err(ERROR_NOACCESS) => (STATUS_ACCESS_VIOLATION, 0),
            Err(ERROR_NOT_ENOUGH_MEMORY) => (STATUS_NO_MEMORY, 0),
            Err(ERROR_ACCESS_DENIED) => (STATUS_ACCESS_DENIED, 0),
            Err(_) => (STATUS_UNSUCCESSFUL, 0),
        };
        write_pointer(emu, iosb, status);
        write_pointer(emu, iosb + width, bytes);
        status
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn query_volume_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, io, output, length, class] = call.args(emu)?;
    if class as u32 != FILE_FS_DEVICE_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    let (device, flags) = if emu.handle_management.is_console_device(handle)
        || emu.handle_management.console(handle).is_some()
    {
        (
            FILE_DEVICE_CONSOLE,
            FILE_DEVICE_ALLOW_APPCONTAINER_TRAVERSAL,
        )
    } else if emu.file_handles.contains_key(&handle)
        || emu
            .handle_management
            .file_handle(handle)
            .is_some_and(|file| !file.is_null_device())
    {
        (FILE_DEVICE_DISK, FILE_DEVICE_IS_MOUNTED)
    } else {
        return Ok(ApiExit::Unsupported);
    };
    let width = pointer_size(emu);
    let size = size_of::<[u32; 2]>() as u64;
    let status = if (length as u32) < size as u32 {
        STATUS_INFO_LENGTH_MISMATCH
    } else if !emu.maps.validate_write_range(output, size)
        || !emu.maps.validate_write_range(io, 2 * width)
    {
        STATUS_ACCESS_VIOLATION
    } else {
        emu.maps.write_dword(output, device);
        emu.maps
            .write_dword(output + size_of::<u32>() as u64, flags);
        write_pointer(emu, io, STATUS_SUCCESS);
        write_pointer(emu, io + width, size);
        STATUS_SUCCESS
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn native_path(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dos, descriptor, part, relative] = call.args(emu)?;
    let width = pointer_size(emu);
    let result = (|| {
        let units = file_names::encoding(emu, true).read(emu, dos).ok()?;
        log_api!(emu, "path={:?}", String::from_utf16_lossy(&units));
        let (name, last) = file_names::native_path(emu, units).ok()?;
        let size = u16::try_from(name.len().checked_add(1)?.checked_mul(2)?).ok()?;
        if descriptor == 0
            || !emu.maps.validate_write_range(descriptor, 2 * width)
            || (part != 0 && !emu.maps.validate_write_range(part, width))
            || (relative != 0 && !emu.maps.validate_write_range(relative, 4 * width))
        {
            return None;
        }
        let buffer = heap::heap_allocate(emu, 0, u64::from(size))?;
        let bytes: Vec<_> = name
            .into_iter()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let ok = emu.maps.write_bytes(buffer, &bytes)
            && emu
                .maps
                .write_bytes(descriptor, &[0; 16][..(2 * width) as usize])
            && emu.maps.write_word(descriptor, size - 2)
            && emu.maps.write_word(descriptor + 2, size)
            && write_pointer(emu, descriptor + width, buffer)
            && (part == 0 || write_pointer(emu, part, last.map_or(0, |i| buffer + 2 * i as u64)))
            && (relative == 0
                || emu
                    .maps
                    .write_bytes(relative, &[0; 32][..(4 * width) as usize]));
        if !ok {
            heap::heap_free(emu, 0, buffer);
        }
        ok.then_some(())
    })();
    log_api!(emu, "result={result:?}");
    Ok(ApiExit::Return(u64::from(result.is_some())))
}

windows_exports! {
    Kernel32, EXPORTS, {
        SetFileApisToANSI => file_names::set_file_encoding(false),
        SetFileApisToOEM => file_names::set_file_encoding(true),
        AreFileApisANSI => file_names::AreFileApisANSI(),
        AreFileApiIsAnsi => file_names::AreFileApisANSI(),
        GetFullPathNameA => file_names::get_full_path(false),
        GetFullPathNameW => file_names::get_full_path(true),
        GetFileType => get_file_type(),
        LockFileEx => change_file_lock(false),
        UnlockFileEx => change_file_lock(true),
        ReadFile => read_write_file(false),
        WriteFile => read_write_file(true),
        GetFileSize => get_file_size(false),
        GetFileSizeEx => get_file_size(true),
        SetFilePointer => set_file_pointer(false),
        SetFilePointerEx => set_file_pointer(true),
        SetEndOfFile => set_end_of_file(),
        FlushFileBuffers => flush_file(),
        GetFileTime => file_times(false),
        SetFileTime => file_times(true),
        GetDiskFreeSpaceA => get_disk_free_space(false),
        GetDiskFreeSpaceW => get_disk_free_space(true),
        SetCurrentDirectoryA => set_current_directory(false),
        SetCurrentDirectoryW => set_current_directory(true),
        CreateFileA => open_win32_file(false, false),
        CreateFileW => open_win32_file(true, false),
        CreateFile2 => open_win32_file(true, true),
        GetWindowsDirectoryA => directory_path(false, Directory::Windows),
        GetWindowsDirectoryW => directory_path(true, Directory::Windows),
        GetSystemWindowsDirectoryA => directory_path(false, Directory::Windows),
        GetSystemWindowsDirectoryW => directory_path(true, Directory::Windows),
        GetSystemDirectoryA => directory_path(false, Directory::System),
        GetSystemDirectoryW => directory_path(true, Directory::System),
        GetSystemWow64DirectoryA => directory_path(false, Directory::Wow64),
        GetSystemWow64DirectoryW => directory_path(true, Directory::Wow64),
        GetSystemWow64Directory2A => directory_path(false, Directory::Wow64Machine),
        GetSystemWow64Directory2W => directory_path(true, Directory::Wow64Machine),
        GetTempPath2A => directory_path(false, Directory::Temporary2),
        GetTempPath2W => directory_path(true, Directory::Temporary2),
        GetTempPathA => directory_path(false, Directory::Temporary),
        GetTempPathW => directory_path(true, Directory::Temporary),
        GetCurrentDirectoryA => directory_path(false, Directory::Current),
        GetCurrentDirectoryW => directory_path(true, Directory::Current),
    }
}

windows_exports! {
    Kernel32, BASE_ONLY, {
        PathFileExistsA => query_attributes(false, FileQuery::Exists),
        PathFileExistsW => query_attributes(true, FileQuery::Exists),
        GetFileAttributesExFromAppW => query_attributes(true, FileQuery::FromApp),
        CreateFile2FromAppW => open_win32_file(true, true),
        CreateFileFromAppW => open_win32_file(true, false),
    }
}
