use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

pub(crate) fn AreFileApisANSI(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(u64::from(!emu.oem_file_names)))
}

pub(crate) fn set_file_encoding(emu: &mut Emu, _call: WindowsAbi, oem: bool) -> ApiResult {
    log_api!(emu);
    emu.oem_file_names = oem;
    Ok(ApiExit::Void)
}

pub(crate) fn encoding(emu: &Emu, wide: bool) -> Encoding {
    if !wide && emu.oem_file_names {
        Encoding::Oem
    } else {
        Encoding::from_wide(wide)
    }
}

pub(crate) fn read_path(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    encoding(emu, wide)
        .read(emu, address)
        .and_then(|path| String::from_utf16(&path).map_err(|_| ERROR_INVALID_PARAMETER))
}

const SEP: u16 = b'\\' as u16;
const DOT: u16 = b'.' as u16;
const COLON: u16 = b':' as u16;

fn drive(path: &[u16]) -> Option<u8> {
    match path {
        [letter, COLON, ..] => u8::try_from(*letter).ok().filter(u8::is_ascii_alphabetic),
        _ => None,
    }
}

fn volume(path: &[u16]) -> &[u16] {
    if path.starts_with(&[SEP, SEP]) {
        let end = path
            .iter()
            .enumerate()
            .skip(2)
            .filter(|(_, c)| **c == SEP)
            .nth(1);
        &path[..end.map_or(path.len(), |(i, _)| i)]
    } else if drive(path).is_some() {
        &path[..2]
    } else {
        &[]
    }
}

// Extended drive paths share a DLL identity with the ordinary DOS spelling.
// Keep UNC and device namespaces distinct.
pub(crate) fn drive_path(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix(r"\\?\")
        && let [drive, b':', b'\\', ..] = rest.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        return rest;
    }
    path
}

pub(crate) fn wow64_directory(emu: &Emu) -> String {
    format!(
        r"{}\SysWOW64",
        emu.cfg.windows_directory.trim_end_matches(['\\', '/'])
    )
}

pub(crate) fn fully_qualified(path: &str) -> bool {
    let path = path.replace('/', "\\");
    match drive_path(&path).as_bytes() {
        [letter, b':', b'\\', ..] => letter.is_ascii_alphabetic(),
        [b'\\', b'\\', ..] => path[2..].split_once('\\').is_some_and(|(server, share)| {
            !server.is_empty() && !share.is_empty() && !share.starts_with('\\')
        }),
        _ => false,
    }
}

pub(crate) fn absolute_text(emu: &Emu, path: &str) -> Result<String, u64> {
    absolute_text_from(&emu.cfg.cwd_path, path)
}

pub(crate) fn absolute_text_from(cwd: &str, path: &str) -> Result<String, u64> {
    let units = absolute_path(cwd, path.encode_utf16().collect())?;
    String::from_utf16(&units).map_err(|_| ERROR_INVALID_PARAMETER)
}

pub(crate) fn absolute_path(cwd: &str, mut path: Vec<u16>) -> Result<Vec<u16>, u64> {
    if path.is_empty() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if path.starts_with(&[SEP, SEP, b'?' as u16, SEP]) || path.starts_with(&[SEP, SEP, DOT, SEP]) {
        return Ok(path);
    }
    for c in &mut path {
        if *c == b'/' as u16 {
            *c = SEP;
        }
    }
    let cwd: Vec<u16> = cwd.encode_utf16().collect();
    let scope = volume(&path);
    let (mut base, rest) = if path.starts_with(&[SEP, SEP]) {
        (scope.to_vec(), &path[scope.len()..])
    } else if let Some(letter) = drive(&path) {
        let tail = &path[2..];
        if !tail.starts_with(&[SEP]) && drive(&cwd).is_some_and(|c| c.eq_ignore_ascii_case(&letter))
        {
            (cwd, tail)
        } else {
            (scope.to_vec(), tail)
        }
    } else if path.starts_with(&[SEP]) {
        (volume(&cwd).to_vec(), path.as_slice())
    } else {
        (cwd, path.as_slice())
    };
    if !base.ends_with(&[SEP]) {
        base.push(SEP);
    }
    base.extend_from_slice(rest);
    let root = volume(&base);
    let mut components = Vec::new();
    for part in base[root.len()..].split(|c| *c == SEP) {
        match part {
            [] | [DOT] => {}
            [DOT, DOT] => {
                components.pop();
            }
            _ => components.push(part),
        }
    }
    let mut full = root.to_vec();
    full.push(SEP);
    for (i, part) in components.iter().enumerate() {
        if i != 0 {
            full.push(SEP);
        }
        full.extend_from_slice(part);
    }
    if path.ends_with(&[SEP]) && !full.ends_with(&[SEP]) {
        full.push(SEP);
    }
    Ok(full)
}

fn dos_device_component(leaf: &[u16]) -> Option<&[u16]> {
    let text = String::from_utf16(leaf).ok()?;
    let plain = text.trim_end_matches([' ', '.']);
    let plain = plain
        .strip_suffix(':')
        .unwrap_or(plain)
        .trim_end_matches([' ', '.']);
    let upper = plain.to_ascii_uppercase();
    let numbered_port = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered_port
        || matches!(
            upper.as_str(),
            "NUL" | "CON" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
    {
        Some(&leaf[..plain.encode_utf16().count()])
    } else {
        None
    }
}

pub(crate) fn is_null_device(emu: &Emu, path: &[u16]) -> Result<bool, u64> {
    let leaf = path
        .rsplit(|&c| c == SEP || c == b'/' as u16)
        .next()
        .unwrap_or_default();
    if !dos_device_component(leaf)
        .is_some_and(|name| String::from_utf16_lossy(name).eq_ignore_ascii_case("NUL"))
    {
        return Ok(false);
    }
    let (native, _) = native_path(emu, path.to_vec())?;
    Ok(String::from_utf16_lossy(&native).eq_ignore_ascii_case(r"\??\NUL"))
}

pub(crate) fn native_path(emu: &Emu, path: Vec<u16>) -> Result<(Vec<u16>, Option<usize>), u64> {
    let explicit_parent = path.iter().any(|&c| c == SEP || c == b'/' as u16);
    let full = absolute_path(&emu.cfg.cwd_path, path)?;
    let mut name: Vec<u16> = r"\??\".encode_utf16().collect();
    if full.starts_with(&[SEP, SEP, b'?' as u16, SEP]) || full.starts_with(&[SEP, SEP, DOT, SEP]) {
        name.extend_from_slice(&full[4..]);
    } else if let Some(unc) = full.strip_prefix(&[SEP, SEP]) {
        name.extend(r"UNC\".encode_utf16());
        name.extend_from_slice(unc);
    } else {
        if let Some(split) = full.iter().rposition(|&c| c == SEP)
            && let Some(device) = dos_device_component(&full[split + 1..])
        {
            if explicit_parent && split > volume(&full).len() {
                let parent =
                    String::from_utf16(&full[..split]).map_err(|_| ERROR_PATH_NOT_FOUND)?;
                if !emu
                    .guest_file_metadata(&parent)
                    .is_ok_and(|metadata| metadata.is_dir())
                {
                    return Err(ERROR_PATH_NOT_FOUND);
                }
            }
            name.extend_from_slice(device);
            return Ok((name, None));
        }
        name.extend(full);
    }
    let part = name
        .iter()
        .rposition(|&c| c == SEP)
        .map(|i| i + 1)
        .filter(|&i| i < name.len());
    Ok((name, part))
}

pub(crate) fn get_full_path(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let capacity = call.arg_u32(emu, 1)? as usize;
    let buffer = call.arg(emu, 2)?;
    let part = call.arg(emu, 3)?;
    let codec = encoding(emu, wide);
    let result = codec.read(emu, input).and_then(|path| {
        let full = absolute_path(&emu.cfg.cwd_path, path)?;
        let bytes = codec.terminated(&full);
        let needed = bytes.len() / codec.width();
        if capacity < needed {
            return Ok(needed);
        }
        if buffer == 0
            || !emu.maps.validate_write_range(buffer, bytes.len() as u64)
            || (part != 0 && !writable_pointer(emu, part))
        {
            return Err(ERROR_NOACCESS);
        }
        if !emu.maps.write_bytes(buffer, &bytes) {
            return Err(ERROR_NOACCESS);
        }
        if part != 0 {
            let start = full.iter().rposition(|c| *c == SEP).map_or(0, |i| i + 1);
            let ptr = if start == full.len() {
                0
            } else {
                buffer + codec.encode(&full[..start]).len() as u64
            };
            write_pointer(emu, part, ptr);
        }
        Ok(needed - 1)
    });
    log_api!(emu, "=> {result:?}");
    let length = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(length as u64))
}
