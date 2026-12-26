use std::collections::VecDeque;
use std::mem;

use super::{absolute_guest_path, file_names, guest_attributes, io_error, metadata_times};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::FoundFile;
use crate::winapi::catalog::windows_exports;
use crate::windows::constants::{errors::*, files::MAX_PATH, process::*};

const FIND_EX_INFO_BASIC: u32 = 1;
const FIND_EX_SEARCH_LIMIT_TO_DIRECTORIES: u32 = 1;
const FIND_FIRST_EX_CASE_SENSITIVE: u32 = 1;
const FIND_FIRST_EX_LARGE_FETCH: u32 = 2;
const FIND_DATA_NAME_OFFSET: usize = 11 * size_of::<u32>();
const ALTERNATE_NAME_LENGTH: usize = 14;

pub(crate) fn matches(pattern: &str, name: &str, sensitive: bool) -> bool {
    let pattern = if pattern == "*.*" { "*" } else { pattern };
    let (pattern, name) = if sensitive {
        (pattern.to_owned(), name.to_owned())
    } else {
        (pattern.to_uppercase(), name.to_uppercase())
    };
    let pattern: Vec<_> = pattern.chars().collect();
    let name: Vec<_> = name.chars().collect();
    let (mut p, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                p += 1;
                star = Some((p, n));
            }
            Some(c) if *c == '?' || *c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((after, prev)) => {
                    p = after;
                    n = prev + 1;
                    star = Some((p, n));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Native directory queries receive DOS expressions already translated by Win32.
/// Track reachable UTF-16 offsets rather than backtracking over adjacent wildcards.
pub(super) fn native_matches(pattern: &str, name: &str) -> bool {
    const DOS_STAR: u16 = b'<' as u16;
    const DOS_QM: u16 = b'>' as u16;
    const DOS_DOT: u16 = b'"' as u16;
    const DOT: u16 = b'.' as u16;
    const STAR: u16 = b'*' as u16;
    const QUESTION: u16 = b'?' as u16;

    if !pattern.contains(['<', '>', '"']) {
        return matches(pattern, name, false);
    }
    let name: Vec<_> = name.to_uppercase().encode_utf16().collect();
    let after_dot = name
        .iter()
        .rposition(|&unit| unit == DOT)
        .map(|pos| pos + 1);
    let mut reachable = vec![false; name.len() + 1];
    let mut next = vec![false; reachable.len()];
    reachable[0] = true;
    for token in pattern.to_uppercase().encode_utf16() {
        next.fill(false);
        for (i, &active) in reachable.iter().enumerate() {
            if matches!(token, STAR | DOS_STAR) {
                next[i] |= active;
                // DOS_STAR can consume the last period, but cannot continue past it.
                if i < name.len()
                    && (active || (next[i] && (token == STAR || Some(i) != after_dot)))
                {
                    next[i + 1] = true;
                }
                continue;
            }
            if !active {
                continue;
            }
            let unit = name.get(i).copied();
            match token {
                DOS_QM if unit.is_none() || unit == Some(DOT) => next[i] = true,
                DOS_DOT if unit.is_none() => next[i] = true,
                DOS_DOT if unit == Some(DOT) => next[i + 1] = true,
                QUESTION | DOS_QM if unit.is_some() => next[i + 1] = true,
                _ if unit == Some(token) => next[i + 1] = true,
                _ => {}
            }
        }
        mem::swap(&mut reachable, &mut next);
    }
    reachable[name.len()]
}

fn find_entries(
    emu: &Emu,
    path: &str,
    directories: bool,
    sensitive: bool,
) -> Result<VecDeque<FoundFile>, u64> {
    let (directory, pattern) = path.rsplit_once('\\').ok_or(ERROR_PATH_NOT_FOUND)?;
    if pattern.is_empty() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    let entries = emu
        .guest_directory_entries(&format!("{directory}\\"))
        .map_err(|e| io_error(&e, ERROR_ACCESS_DENIED))?;
    Ok(entries
        .into_iter()
        .filter(|(name, metadata)| {
            (!directories || metadata.is_dir()) && matches(pattern, name, sensitive)
        })
        .map(|(name, metadata)| FoundFile {
            attributes: guest_attributes(emu, &format!("{directory}\\{name}"), &metadata),
            name,
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            times: metadata_times(&metadata),
        })
        .collect())
}

fn write_entry(emu: &mut Emu, output: u64, wide: bool, entry: &FoundFile) -> Result<(), u64> {
    let codec = file_names::encoding(emu, wide);
    let name = codec.terminated(&entry.name.encode_utf16().collect::<Vec<_>>());
    if name.len() > MAX_PATH * codec.width() {
        return Err(ERROR_INSUFFICIENT_BUFFER);
    }
    let size = (FIND_DATA_NAME_OFFSET + (MAX_PATH + ALTERNATE_NAME_LENGTH) * codec.width())
        .next_multiple_of(size_of::<u32>());
    if output == 0 || !emu.maps.validate_write_range(output, size as u64) {
        return Err(ERROR_NOACCESS);
    }
    let mut bytes = entry.attributes.to_le_bytes().to_vec();
    for time in entry.times {
        bytes.extend(time.to_le_bytes());
    }
    bytes.extend(((entry.size >> u32::BITS) as u32).to_le_bytes());
    bytes.extend((entry.size as u32).to_le_bytes());
    bytes.resize(FIND_DATA_NAME_OFFSET, 0);
    bytes.extend(name);
    bytes.resize(size, 0);
    emu.maps
        .write_bytes(output, &bytes)
        .then_some(())
        .ok_or(ERROR_NOACCESS)
}

fn first(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let path = call.arg(emu, 0)?;
    let (output, level, mode, filter, flags) = if extended {
        (
            call.arg(emu, 2)?,
            call.arg_u32(emu, 1)?,
            call.arg_u32(emu, 3)?,
            call.arg(emu, 4)?,
            call.arg_u32(emu, 5)?,
        )
    } else {
        (call.arg(emu, 1)?, 0, 0, 0, 0)
    };
    if mode > FIND_EX_SEARCH_LIMIT_TO_DIRECTORIES
        || flags & !(FIND_FIRST_EX_CASE_SENSITIVE | FIND_FIRST_EX_LARGE_FETCH) != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if level > FIND_EX_INFO_BASIC || filter != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let path = absolute_guest_path(emu, path, wide)?;
        let mut entries = find_entries(
            emu,
            &path,
            mode == FIND_EX_SEARCH_LIMIT_TO_DIRECTORIES,
            flags & FIND_FIRST_EX_CASE_SENSITIVE != 0,
        )?;
        write_entry(
            emu,
            output,
            wide,
            &entries.pop_front().ok_or(ERROR_FILE_NOT_FOUND)?,
        )?;
        Ok(u64::from(emu.handle_management.insert_file_search(entries)))
    })();
    log_api!(emu, "=> {result:?}");
    let handle = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        if emu.cfg.arch.is_64bits() {
            INVALID_HANDLE_VALUE_64
        } else {
            INVALID_HANDLE_VALUE_32
        }
    });
    Ok(ApiExit::Return(handle))
}

fn next(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = (|| {
        let entries = emu
            .handle_management
            .file_search(handle)
            .ok_or(ERROR_INVALID_HANDLE)?;
        let entry = entries.front().ok_or(ERROR_NO_MORE_FILES)?.clone();
        write_entry(emu, output, wide, &entry)?;
        if let Some(entries) = emu.handle_management.file_search(handle) {
            entries.pop_front();
        }
        Ok::<_, u64>(())
    })();
    log_api!(emu, "handle={handle:#x} => {result:?}");
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn close(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let closed = emu.handle_management.close_file_search(handle);
    log_api!(emu, "handle={handle:#x} => {closed}");
    if !closed {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    }
    Ok(ApiExit::Return(u64::from(closed)))
}

windows_exports! {
    Kernel32, EXPORTS, {
        FindFirstFileA => first(false, false),
        FindFirstFileW => first(true, false),
        FindFirstFileExA => first(false, true),
        FindFirstFileExW => first(true, true),
        FindNextFileA => next(false),
        FindNextFileW => next(true),
        FindClose => close(),
    }
}

windows_exports! {
    Kernel32, BASE_ONLY, {
        FindFirstFileExFromAppW => first(true, true),
    }
}
