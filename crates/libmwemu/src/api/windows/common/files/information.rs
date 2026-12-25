use std::fs::{self, File, Metadata};
use std::io::{self, SeekFrom};
use std::path::Path;

use self::directory::Layout;
pub(crate) use self::directory::native_query_directory;
use super::cleanup::MAX_CREATED_ENTRIES;
use super::mutation::unlink;
use super::{
    BYTES_PER_SECTOR, SECTORS_PER_CLUSTER, attribute_data, file, file_names, guest_attributes,
    io_error, metadata_times, read_array,
};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::FileHandle;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::winapi::common::modules::{main_module_path, module_path};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::security::{DELETE, GENERIC_ALL};
use crate::windows::structures::{FileStandardInformation, Structure};

mod directory;

const BY_HANDLE_INFORMATION_SIZE: usize = 13 * size_of::<u32>();
const BASIC_INFO_SIZE: usize = 4 * size_of::<u64>() + 2 * size_of::<u32>();
const ATTRIBUTE_TAG_SIZE: usize = 2 * size_of::<u32>();

struct FileIdentity {
    volume: u32,
    links: u32,
    index: u64,
}

#[cfg(windows)]
fn identity(file: &File, _: &Metadata) -> io::Result<FileIdentity> {
    let info = winapi_util::file::information(file)?;
    Ok(FileIdentity {
        volume: info.volume_serial_number() as u32,
        links: info.number_of_links() as u32,
        index: info.file_index(),
    })
}

#[cfg(unix)]
fn identity(_: &File, metadata: &Metadata) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Ok(FileIdentity {
        volume: metadata.dev() as u32,
        links: u32::try_from(metadata.nlink()).map_err(|_| io::ErrorKind::InvalidData)?,
        index: metadata.ino(),
    })
}

#[cfg(not(any(windows, unix)))]
fn identity(_: &File, _: &Metadata) -> io::Result<FileIdentity> {
    Err(io::ErrorKind::Unsupported.into())
}

fn allocation_size(length: u64) -> io::Result<u64> {
    let cluster = SECTORS_PER_CLUSTER as u64 * BYTES_PER_SECTOR as u64;
    length
        .checked_next_multiple_of(cluster)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn standard_information(guest: &FileHandle) -> io::Result<FileStandardInformation> {
    let links = match guest.open_file() {
        Ok(file) => identity(file, &file.metadata()?)?.links,
        // A file supplied by the guest has one directory entry and no host metadata.
        Err(error) if error.kind() == io::ErrorKind::Unsupported => 1,
        Err(error) => return Err(error),
    };
    let length = if guest.is_dir() { 0 } else { guest.length()? };
    Ok(FileStandardInformation {
        allocation_size: allocation_size(length)?,
        end_of_file: length,
        number_of_links: links,
        delete_pending: u8::from(guest.posix_delete_pending || links == 0),
        directory: u8::from(guest.is_dir()),
        reserved: [0; 2],
    })
}

fn native_file_position(
    emu: &mut Emu,
    handle: u64,
    io: u64,
    buffer: u64,
    capacity: u32,
    set: bool,
) -> u64 {
    const SIZE: u64 = size_of::<i64>() as u64;
    let width = pointer_size(emu);
    if capacity < SIZE as u32 {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if io == 0 || buffer == 0 || !emu.maps.validate_write_range(io, 2 * width) {
        return STATUS_ACCESS_VIOLATION;
    }
    let position = if set {
        let Some(value) = emu.maps.read_qword(buffer) else {
            return STATUS_ACCESS_VIOLATION;
        };
        if value > i64::MAX as u64 {
            return STATUS_INVALID_PARAMETER;
        }
        Some(value)
    } else {
        if !emu.maps.validate_write_range(buffer, SIZE) {
            return STATUS_ACCESS_VIOLATION;
        }
        None
    };
    let Ok(guest) = file(emu, handle) else {
        return STATUS_INVALID_HANDLE;
    };
    if guest.is_dir() || guest.is_null_device() {
        return STATUS_INVALID_PARAMETER;
    }
    let bytes = if let Some(value) = position {
        if guest.seek(SeekFrom::Start(value)).is_err() {
            return STATUS_UNSUCCESSFUL;
        }
        0
    } else {
        let current = guest.get_position();
        if !emu.maps.write_qword(buffer, current) {
            return STATUS_ACCESS_VIOLATION;
        }
        SIZE
    };
    if !write_pointer(emu, io, STATUS_SUCCESS) || !write_pointer(emu, io + width, bytes) {
        return STATUS_ACCESS_VIOLATION;
    }
    STATUS_SUCCESS
}

pub(crate) fn native_query_file(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, io, output, capacity, class] = call.args(emu)?;
    let class = class as u32;
    log_api!(
        emu,
        "handle={handle:#x} class={class} capacity={}",
        capacity as u32
    );
    if class == FILE_POSITION_INFORMATION {
        return Ok(ApiExit::Return(native_file_position(
            emu,
            handle,
            io,
            output,
            capacity as u32,
            false,
        )));
    }
    if class != FILE_STANDARD_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    let size = FileStandardInformation::size();
    let width = pointer_size(emu);
    let status = if (capacity as u32) < size {
        STATUS_INFO_LENGTH_MISMATCH
    } else if io == 0
        || !emu.maps.validate_write_range(io, width * 2)
        || output == 0
        || !emu.maps.validate_write_range(output, size as u64)
    {
        STATUS_ACCESS_VIOLATION
    } else if let Ok(guest) = file(emu, handle) {
        match standard_information(guest) {
            Ok(info)
                if info.save(output, &mut emu.maps).is_ok()
                    && write_pointer(emu, io, STATUS_SUCCESS)
                    && write_pointer(emu, io + width, size as u64) =>
            {
                STATUS_SUCCESS
            }
            Ok(_) => STATUS_ACCESS_VIOLATION,
            Err(_) => STATUS_UNSUCCESSFUL,
        }
    } else {
        STATUS_INVALID_HANDLE
    };
    Ok(ApiExit::Return(status))
}

fn information_times(emu: &Emu, name: &str, metadata: &Metadata) -> [u64; 4] {
    let [created, accessed, written] = metadata_times(metadata);
    // Use the last write until the guest makes a separate attribute change.
    let changed = emu
        .windows_file_system
        .as_ref()
        .and_then(|fs| fs.file_attributes(name))
        .map_or(written, |entry| entry.changed);
    [created, accessed, written, changed]
}

pub(super) fn basic_information(emu: &Emu, name: &str, metadata: &Metadata) -> Vec<u8> {
    let mut output = Vec::with_capacity(BASIC_INFO_SIZE);
    for time in information_times(emu, name, metadata) {
        output.extend_from_slice(&time.to_le_bytes());
    }
    output.extend_from_slice(&guest_attributes(emu, name, metadata).to_le_bytes());
    output.resize(BASIC_INFO_SIZE, 0);
    output
}

fn information(
    emu: &Emu,
    name: &str,
    file: &File,
    class: Option<u32>,
) -> io::Result<Option<Vec<u8>>> {
    let metadata = file.metadata()?;
    if class == Some(FILE_BASIC_INFO_CLASS) {
        return Ok(Some(basic_information(emu, name, &metadata)));
    }
    let attributes = guest_attributes(emu, name, &metadata);
    if class == Some(FILE_ATTRIBUTE_TAG_INFO_CLASS) {
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(None);
        }
        let mut output = attributes.to_le_bytes().to_vec();
        output.extend_from_slice(&0u32.to_le_bytes());
        return Ok(Some(output));
    }
    let id = identity(file, &metadata)?;
    let mut output = attribute_data(&metadata, attributes);
    // The classic handle layout inserts the volume serial before the two size DWORDs.
    let size_offset = size_of::<u32>() + 3 * size_of::<u64>();
    output.splice(size_offset..size_offset, id.volume.to_le_bytes());
    for word in [id.links, (id.index >> u32::BITS) as u32, id.index as u32] {
        output.extend_from_slice(&word.to_le_bytes());
    }
    Ok(Some(output))
}

fn write_information(
    emu: &mut Emu,
    handle: u64,
    class: Option<u32>,
    output: u64,
    capacity: usize,
) -> Result<(), u64> {
    let (size, listing) = match class {
        None => (BY_HANDLE_INFORMATION_SIZE, None),
        Some(FILE_BASIC_INFO_CLASS) => (BASIC_INFO_SIZE, None),
        Some(FILE_ATTRIBUTE_TAG_INFO_CLASS) => (ATTRIBUTE_TAG_SIZE, None),
        Some(
            kind @ (FILE_ID_BOTH_DIRECTORY_INFO_CLASS | FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS),
        ) => {
            let restart = kind == FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS;
            (Layout::IdBoth.minimum(), Some((Layout::IdBoth, restart)))
        }
        Some(kind @ (FILE_FULL_DIRECTORY_INFO_CLASS | FILE_FULL_DIRECTORY_RESTART_INFO_CLASS)) => {
            let restart = kind == FILE_FULL_DIRECTORY_RESTART_INFO_CLASS;
            (Layout::Full.minimum(), Some((Layout::Full, restart)))
        }
        Some(_) => return Err(ERROR_NOT_SUPPORTED),
    };
    if capacity < size {
        return Err(ERROR_BAD_LENGTH);
    }
    if output == 0 || !emu.maps.validate_write_range(output, size as u64) {
        return Err(ERROR_NOACCESS);
    }
    if let Some((layout, restart)) = listing {
        return directory::query(
            emu,
            handle,
            output,
            capacity,
            layout,
            directory::Scan {
                restart,
                single: false,
                partial: false,
            },
        )
        .map(|_| ());
    }
    let guest = emu
        .handle_management
        .file_handle(handle)
        .ok_or(ERROR_INVALID_HANDLE)?;
    let bytes = guest
        .open_file()
        .and_then(|file| information(emu, guest.guest_name(), file, class))
        .map_err(|error| io_error(&error, ERROR_READ_FAULT))?
        .ok_or(ERROR_NOT_SUPPORTED)?;
    if !emu.maps.write_bytes(output, &bytes) {
        return Err(ERROR_NOACCESS);
    }
    Ok(())
}

fn query(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let (class, output, capacity) = if extended {
        (
            Some(call.arg_u32(emu, 1)?),
            call.arg(emu, 2)?,
            call.arg_u32(emu, 3)? as usize,
        )
    } else {
        (None, call.arg(emu, 1)?, BY_HANDLE_INFORMATION_SIZE)
    };
    log_api!(
        emu,
        "handle={handle:#x} class={class:?} capacity={capacity}"
    );
    match write_information(emu, handle, class, output, capacity) {
        Ok(()) => Ok(ApiExit::Return(1)),
        Err(ERROR_NOT_SUPPORTED) => Ok(ApiExit::Unsupported),
        Err(error) => {
            emu.set_last_error(error);
            Ok(ApiExit::Return(0))
        }
    }
}

fn final_path(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)? as usize;
    let flags = call.arg_u32(emu, 3)?;
    let codec = file_names::encoding(emu, wide);
    let result = file(emu, handle)
        .and_then(|file| {
            let name = file.guest_name();
            let name = name.strip_prefix(r"\\?\").unwrap_or(name);
            let (drive, tail) = name.split_once(':').ok_or(ERROR_PATH_NOT_FOUND)?;
            let path = match flags & !FILE_NAME_OPENED {
                0 => format!(r"\\?\{name}"),
                VOLUME_NAME_NONE => tail.to_owned(),
                VOLUME_NAME_NT if drive.eq_ignore_ascii_case("c") => {
                    format!("{SYSTEM_VOLUME_DEVICE}{tail}")
                }
                VOLUME_NAME_GUID | VOLUME_NAME_NT => return Err(ERROR_PATH_NOT_FOUND),
                _ => return Err(ERROR_INVALID_PARAMETER),
            };
            Ok(codec.terminated(&path.encode_utf16().collect::<Vec<_>>()))
        })
        .and_then(|bytes| {
            let needed = bytes.len() / codec.width();
            if capacity < needed {
                Ok(needed as u64)
            } else if output != 0
                && emu.maps.validate_write_range(output, bytes.len() as u64)
                && emu.maps.write_bytes(output, &bytes)
            {
                Ok((needed - 1) as u64)
            } else {
                Err(ERROR_NOACCESS)
            }
        });
    log_api!(emu, "handle={handle:#x} flags={flags:#x} => {result:?}");
    let length = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(length))
}

pub(crate) fn remember_created_file(
    emu: &mut Emu,
    file: &FileHandle,
    disposition: u32,
    existed: bool,
) {
    if !existed
        && matches!(
            disposition as usize,
            CREATE_NEW | CREATE_ALWAYS | OPEN_ALWAYS
        )
        && let Some(fs) = emu.windows_file_system.as_mut()
        && fs.created_entries.len() < MAX_CREATED_ENTRIES
        && let Ok(handle) = file.open_file()
        && let Ok(id) = handle
            .metadata()
            .and_then(|metadata| identity(handle, &metadata))
    {
        fs.created_entries
            .insert(file.guest_name().to_lowercase(), (id.volume, id.index));
    }
}

pub(crate) fn path_identity(path: &Path) -> io::Result<(u32, u64)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) as u32);
    }
    let entry = options.open(path)?;
    let id = identity(&entry, &entry.metadata()?)?;
    Ok((id.volume, id.index))
}

// A path can be replaced while its old file object is still open. Check the directory
// entry against the handle again before unlinking, including at the last close.
fn disposition_target(emu: &Emu, guest: &FileHandle) -> io::Result<Metadata> {
    let name = guest.guest_name();
    let path = emu.guest_operation_path(name, true)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !(metadata.is_file() || metadata.is_dir()) || metadata.is_dir() != guest.is_dir() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let original = guest.open_file()?;
    let expected = identity(original, &original.metadata()?)?;
    if (expected.volume, expected.index) != path_identity(&path)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    if guest.is_dir() && fs::read_dir(path)?.next().transpose()?.is_some() {
        return Err(io::ErrorKind::DirectoryNotEmpty.into());
    }
    Ok(metadata)
}

fn set_disposition(emu: &mut Emu, handle: u64, buffer: u64, size: u32) -> Result<(), u64> {
    if size < size_of::<u32>() as u32 {
        return Err(ERROR_BAD_LENGTH);
    }
    let flags = emu
        .maps
        .read_dword(buffer)
        .filter(|_| buffer != 0)
        .ok_or(ERROR_NOACCESS)?;
    const POSIX_DELETE: u32 = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
    const OPTIONS: u32 =
        FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE | FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK;
    if flags != 0 && flags & !OPTIONS != POSIX_DELETE {
        return Err(ERROR_NOT_SUPPORTED);
    }
    let guest = emu
        .handle_management
        .file_handle(handle)
        .ok_or(ERROR_INVALID_HANDLE)?;
    guest
        .require_access(DELETE | GENERIC_ALL)
        .map_err(|_| ERROR_ACCESS_DENIED)?;
    if flags != 0 {
        let metadata =
            disposition_target(emu, guest).map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
        if flags & FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK != 0 && !guest.is_dir() {
            let path = file_names::absolute_text(emu, guest.guest_name())?;
            if path.eq_ignore_ascii_case(&main_module_path(emu))
                || emu.export_indexes.iter_ordered().any(|module| {
                    module_path(emu, module.base)
                        .is_some_and(|image| image.eq_ignore_ascii_case(&path))
                })
            {
                return Err(ERROR_ACCESS_DENIED);
            }
        }
        if !guest.is_dir()
            && flags & FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE == 0
            && guest_attributes(emu, guest.guest_name(), &metadata) & FILE_ATTRIBUTE_READONLY as u32
                != 0
        {
            return Err(ERROR_ACCESS_DENIED);
        }
    }
    file(emu, handle)?.posix_delete_pending = flags != 0;
    Ok(())
}

pub(crate) fn native_set_file(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, io, buffer, length, class] = call.args(emu)?;
    let class = class as u32;
    let length = length as u32;
    log_api!(
        emu,
        "handle={handle:#x} class={class} buffer={buffer:#x} length={length}"
    );
    if class == FILE_POSITION_INFORMATION {
        return Ok(ApiExit::Return(native_file_position(
            emu, handle, io, buffer, length, true,
        )));
    }
    if class != FILE_DISPOSITION_INFORMATION_EX {
        return Ok(ApiExit::Unsupported);
    }
    let width = pointer_size(emu);
    let status = if io == 0 || !emu.maps.validate_write_range(io, 2 * width) {
        STATUS_ACCESS_VIOLATION
    } else {
        match set_disposition(emu, handle, buffer, length) {
            Ok(()) => {
                write_pointer(emu, io, STATUS_SUCCESS);
                write_pointer(emu, io + width, 0);
                STATUS_SUCCESS
            }
            Err(ERROR_NOT_SUPPORTED) => return Ok(ApiExit::Unsupported),
            Err(ERROR_BAD_LENGTH) => STATUS_INFO_LENGTH_MISMATCH,
            Err(ERROR_NOACCESS) => STATUS_ACCESS_VIOLATION,
            Err(ERROR_INVALID_HANDLE) => STATUS_INVALID_HANDLE,
            Err(ERROR_ACCESS_DENIED) => STATUS_ACCESS_DENIED,
            Err(ERROR_DIR_NOT_EMPTY) => STATUS_DIRECTORY_NOT_EMPTY,
            Err(ERROR_FILE_NOT_FOUND) => STATUS_OBJECT_NAME_NOT_FOUND,
            Err(_) => STATUS_UNSUCCESSFUL,
        }
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn unlink_on_close(emu: &mut Emu, handle: u64) {
    let Some(guest) = emu.handle_management.file_pending_unlink(handle) else {
        return;
    };
    if disposition_target(emu, guest).is_ok() {
        let name = guest.guest_name().to_owned();
        if let Err(error) = unlink(emu, &name, guest.is_dir()) {
            log::debug!("failed to remove guest directory entry {name:?} on close, error={error}");
        }
    }
}

fn set_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let class = call.arg_u32(emu, 1)?;
    let buffer = call.arg(emu, 2)?;
    let size = call.arg_u32(emu, 3)?;
    let result = (|| {
        match class {
            FILE_DISPOSITION_INFO_EX_CLASS => return set_disposition(emu, handle, buffer, size),
            FILE_END_OF_FILE_INFO_CLASS => (),
            _ => return Err(ERROR_NOT_SUPPORTED),
        }
        if size < size_of::<i64>() as u32 {
            return Err(ERROR_BAD_LENGTH);
        }
        let bytes = read_array(emu, buffer)
            .filter(|_| buffer != 0)
            .ok_or(ERROR_NOACCESS)?;
        let length =
            u64::try_from(i64::from_le_bytes(bytes)).map_err(|_| ERROR_INVALID_PARAMETER)?;
        file(emu, handle)?
            .set_length(length)
            .map_err(|error| io_error(&error, ERROR_WRITE_FAULT))
    })();
    if result == Err(ERROR_NOT_SUPPORTED) {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "handle={handle:#x} class={class} => {result:?}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

windows_exports! {
    Kernel32, EXPORTS, {
        GetFinalPathNameByHandleA => final_path(false),
        GetFinalPathNameByHandleW => final_path(true),
        SetFileInformationByHandle => set_information(),
        GetFileInformationByHandle => query(false),
        GetFileInformationByHandleEx => query(true),
    }
}
