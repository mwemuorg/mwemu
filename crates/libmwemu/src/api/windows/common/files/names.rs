use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use goblin::pe::characteristic::IMAGE_FILE_DLL;
use goblin::pe::header::{DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER};
use goblin::pe::optional_header::{MAGIC_32, MAGIC_64};

use super::{
    DOS_ATTRIBUTES, absolute_guest_path, attribute_bits, file_names, io_error, query_metadata,
};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::file_handle::GuestFileAttributes;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::time::guest_file_time;

fn temp_file(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let directory = call.arg(emu, 0)?;
    let prefix = call.arg(emu, 1)?;
    let unique = call.arg_u32(emu, 2)? as u16;
    let out = call.arg(emu, 3)?;
    let codec = file_names::encoding(emu, wide);
    let result = (|| {
        let dir = absolute_guest_path(emu, directory, wide)?;
        if !emu.guest_file_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return Err(ERROR_DIRECTORY);
        }
        let prefix = if prefix == 0 {
            String::new()
        } else {
            file_names::read_path(emu, prefix, wide)?
                .chars()
                .take(3)
                .collect()
        };
        if prefix.contains(['\\', '/', ':']) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let start = if unique == 0 {
            (emu.tick as u16).max(1)
        } else {
            unique
        };
        let mut id = start;
        loop {
            let path = format!(r"{}\{prefix}{id:X}.tmp", dir.trim_end_matches('\\'));
            let bytes = codec.terminated(&path.encode_utf16().collect::<Vec<_>>());
            if bytes.len() / codec.width() > MAX_PATH {
                return Err(ERROR_FILENAME_EXCED_RANGE);
            }
            if out == 0 || !emu.maps.validate_write_range(out, bytes.len() as u64) {
                return Err(ERROR_NOACCESS);
            }
            if unique == 0 {
                let host = emu
                    .guest_operation_path(&path, true)
                    .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
                match fs::File::create_new(host) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        id = id.wrapping_add(1).max(1);
                        if id == start {
                            return Err(ERROR_FILE_EXISTS);
                        }
                        continue;
                    }
                    Err(e) => return Err(io_error(&e, ERROR_ACCESS_DENIED)),
                    Ok(_) => {}
                }
            }
            emu.maps.write_bytes(out, &bytes);
            return Ok(u64::from(id));
        }
    })();
    log_api!(emu, "=> {result:?}");
    let value = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(value))
}

fn set_readonly(host: &Path, meta: &fs::Metadata, readonly: bool) -> Result<(), u64> {
    let mut permissions = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        const WRITE_BITS: u32 = 0o222;
        const OWNER_WRITE: u32 = 0o200;
        let mode = permissions.mode();
        permissions.set_mode(if readonly {
            mode & !WRITE_BITS
        } else {
            mode | OWNER_WRITE
        });
    }
    #[cfg(not(unix))]
    permissions.set_readonly(readonly);
    fs::set_permissions(host, permissions).map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    Ok(())
}

fn attributes(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let attrs = call.arg_u32(emu, 1)? as usize;
    log_api!(
        emu,
        "path={} attributes={attrs:#x}",
        input_string(emu, address, file_names::encoding(emu, wide))
    );
    if attrs & !(DOS_ATTRIBUTES | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let result = absolute_guest_path(emu, address, wide).and_then(|path| {
        let host = emu
            .guest_operation_path(&path, true)
            .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
        let meta = fs::symlink_metadata(&host).map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
        let mut flags = attrs & DOS_ATTRIBUTES & !FILE_ATTRIBUTE_NORMAL;
        if meta.is_file() {
            set_readonly(&host, &meta, attrs & FILE_ATTRIBUTE_READONLY != 0)?;
        } else if meta.is_dir() {
            // Directory read-only is a shell attribute. It must not block guest writes.
            flags |= attrs & FILE_ATTRIBUTE_READONLY;
        } else {
            return Err(ERROR_ACCESS_DENIED);
        }
        let attributes = GuestFileAttributes {
            flags: flags as u32,
            changed: guest_file_time(emu),
        };
        let fs = emu
            .windows_file_system
            .as_mut()
            .ok_or(ERROR_PATH_NOT_FOUND)?;
        fs.set_file_attributes(&path, Some(attributes));
        Ok(())
    });
    log_api!(emu, "=> {result:?}");
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn existing_path(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let out = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)? as usize;
    let codec = file_names::encoding(emu, wide);
    let result = (|| {
        // The guest file system does not generate alternate 8.3 names.
        let spelling = codec.read(emu, input)?;
        let full = file_names::absolute_path(&emu.cfg.cwd_path, spelling.clone())?;
        let name = String::from_utf16(&full).map_err(|_| ERROR_INVALID_PARAMETER)?;
        emu.guest_file_metadata(&name)
            .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
        let bytes = codec.terminated(&spelling);
        let needed = bytes.len() / codec.width();
        if capacity < needed {
            return Ok(needed);
        }
        if out == 0
            || !emu.maps.validate_write_range(out, bytes.len() as u64)
            || !emu.maps.write_bytes(out, &bytes)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(needed - 1)
    })();
    log_api!(emu, "=> {result:?}");
    let length = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(length as u64))
}

fn compressed_size(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let high = call.arg(emu, 1)?;
    let result = query_metadata(emu, input, wide).and_then(|meta| {
        let flags = attribute_bits(&meta);
        if flags
            & (FILE_ATTRIBUTE_COMPRESSED as u32
                | FILE_ATTRIBUTE_SPARSE_FILE
                | FILE_ATTRIBUTE_REPARSE_POINT)
            != 0
        {
            return Ok(None);
        }
        if meta.is_dir() {
            return Err(ERROR_ACCESS_DENIED);
        }
        let size = meta.len();
        if high != 0
            && (!emu.maps.validate_write_range(high, size_of::<u32>() as u64)
                || !emu.maps.write_dword(high, (size >> u32::BITS) as u32))
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(Some(u64::from(size as u32)))
    });
    log_api!(emu, "=> {result:?}");
    let value = match result {
        Ok(Some(value)) => {
            if value == INVALID_FILE_SIZE {
                emu.set_last_error(ERROR_SUCCESS);
            }
            value
        }
        Ok(None) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(error) => {
            emu.set_last_error(error);
            INVALID_FILE_SIZE
        }
    };
    Ok(ApiExit::Return(value))
}

fn executable_kind(emu: &Emu, name: &str) -> Result<Option<u32>, u64> {
    const SCS_32BIT_BINARY: u32 = 0;
    const SCS_64BIT_BINARY: u32 = 6;
    let host = emu
        .guest_operation_path(name, false)
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    let mut image = fs::File::open(host).map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    let mut word = [0; 2];
    if image.read_exact(&mut word).is_err() || u16::from_le_bytes(word) != DOS_MAGIC {
        return Err(ERROR_BAD_EXE_FORMAT);
    }
    let mut dword = [0; 4];
    image
        .seek(SeekFrom::Start(u64::from(PE_POINTER_OFFSET)))
        .and_then(|_| image.read_exact(&mut dword))
        .map_err(|_| ERROR_BAD_EXE_FORMAT)?;
    let pe = u64::from(u32::from_le_bytes(dword));
    image
        .seek(SeekFrom::Start(pe))
        .and_then(|_| image.read_exact(&mut dword))
        .map_err(|_| ERROR_BAD_EXE_FORMAT)?;
    if u32::from_le_bytes(dword) != PE_MAGIC {
        return Ok(None);
    }
    let mut coff = [0; SIZEOF_COFF_HEADER];
    image
        .read_exact(&mut coff)
        .map_err(|_| ERROR_BAD_EXE_FORMAT)?;
    let offset = SIZEOF_COFF_HEADER - size_of::<u16>();
    if u16::from_le_bytes([coff[offset], coff[offset + 1]]) & IMAGE_FILE_DLL != 0 {
        return Err(ERROR_BAD_EXE_FORMAT);
    }
    image
        .read_exact(&mut word)
        .map_err(|_| ERROR_BAD_EXE_FORMAT)?;
    match u16::from_le_bytes(word) {
        MAGIC_32 => Ok(Some(SCS_32BIT_BINARY)),
        MAGIC_64 => Ok(Some(SCS_64BIT_BINARY)),
        _ => Err(ERROR_BAD_EXE_FORMAT),
    }
}

fn binary_type(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let out = call.arg(emu, 1)?;
    let result = absolute_guest_path(emu, input, wide).and_then(|name| executable_kind(emu, &name));
    log_api!(emu, "=> {result:?}");
    match result {
        Ok(None) => Ok(ApiExit::Unsupported),
        Ok(Some(kind))
            if out != 0
                && emu.maps.validate_write_range(out, size_of::<u32>() as u64)
                && emu.maps.write_dword(out, kind) =>
        {
            Ok(ApiExit::Return(1))
        }
        other => {
            emu.set_last_error(other.err().unwrap_or(ERROR_NOACCESS));
            Ok(ApiExit::Return(0))
        }
    }
}

fn needs_current_directory(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let name = file_names::read_path(emu, address, wide);
    let key: Vec<_> = "NoDefaultCurrentDirectoryInExePath"
        .encode_utf16()
        .collect();
    let value = name.is_ok_and(|name| {
        name.contains('\\') || environment_store::process(emu).get(&key).is_none()
    });
    log_api!(emu, "=> {value}");
    Ok(ApiExit::Return(u64::from(value)))
}

fn search_path(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let dirs = call.arg(emu, 0)?;
    let input = call.arg(emu, 1)?;
    let extension = call.arg(emu, 2)?;
    let size = call.arg_u32(emu, 3)? as usize;
    let out = call.arg(emu, 4)?;
    let part = call.arg(emu, 5)?;
    let codec = file_names::encoding(emu, wide);
    let result = (|| {
        let mut name = file_names::read_path(emu, input, wide)?;
        if name.is_empty() {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        if extension != 0
            && !name
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or_default()
                .contains('.')
        {
            name.push_str(&file_names::read_path(emu, extension, wide)?);
        }
        let absolute = name.starts_with(['\\', '/']) || name.as_bytes().get(1) == Some(&b':');
        // A null list requests the process search order, which depends on SetSearchPathMode.
        if !absolute && dirs == 0 {
            return Ok(None);
        }
        let list = if absolute {
            String::new()
        } else {
            file_names::read_path(emu, dirs, wide)?
        };
        for dir in list.split(';') {
            let path = if dir.is_empty() {
                name.clone()
            } else {
                format!(r"{}\{name}", dir.trim_end_matches(['\\', '/']))
            };
            let full = file_names::absolute_path(&emu.cfg.cwd_path, path.encode_utf16().collect())?;
            let path = String::from_utf16(&full).map_err(|_| ERROR_INVALID_PARAMETER)?;
            if !emu.guest_file_metadata(&path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let bytes = codec.terminated(&full);
            let needed = bytes.len() / codec.width();
            if size < needed {
                return Ok(Some(needed));
            }
            if out == 0
                || !emu.maps.validate_write_range(out, bytes.len() as u64)
                || part != 0 && !writable_pointer(emu, part)
            {
                return Err(ERROR_NOACCESS);
            }
            emu.maps.write_bytes(out, &bytes);
            if part != 0 {
                let index = full
                    .iter()
                    .rposition(|c| *c == u16::from(b'\\'))
                    .map_or(0, |i| i + 1);
                write_pointer(emu, part, out + codec.encode(&full[..index]).len() as u64);
            }
            return Ok(Some(needed - 1));
        }
        Err(ERROR_FILE_NOT_FOUND)
    })();
    log_api!(emu, "=> {result:?}");
    match result {
        Ok(Some(length)) => Ok(ApiExit::Return(length as u64)),
        Ok(None) => Ok(ApiExit::Unsupported),
        Err(error) => {
            emu.set_last_error(error);
            Ok(ApiExit::Return(0))
        }
    }
}

windows_exports! {
    Kernel32, EXPORTS, {
        GetShortPathNameA => existing_path(false),
        GetShortPathNameW => existing_path(true),
        GetLongPathNameA => existing_path(false),
        GetLongPathNameW => existing_path(true),
        GetCompressedFileSizeA => compressed_size(false),
        GetCompressedFileSizeW => compressed_size(true),
        NeedCurrentDirectoryForExePathA => needs_current_directory(false),
        NeedCurrentDirectoryForExePathW => needs_current_directory(true),
        SearchPathA => search_path(false),
        SearchPathW => search_path(true),
        GetBinaryType => binary_type(false),
        GetBinaryTypeA => binary_type(false),
        GetBinaryTypeW => binary_type(true),
        GetTempFileNameA => temp_file(false),
        GetTempFileNameW => temp_file(true),
        SetFileAttributesA => attributes(false),
        SetFileAttributesW => attributes(true),
    }
}

windows_exports! {
    Kernel32, BASE_ONLY, {
        SetFileAttributesFromAppW => attributes(true),
    }
}
