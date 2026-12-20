use super::result;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

fn absolute(url: &str) -> Option<(&str, &str)> {
    let after = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let end = after
        .find('/')
        .map_or(url.len(), |i| url.len() - after.len() + i);
    (!after.is_empty() && !after.starts_with('/')).then(|| (&url[..end], &url[end..]))
}

fn canonical(url: &str) -> Option<String> {
    if !url
        .bytes()
        .all(|ch| ch.is_ascii_alphanumeric() || b"-._~:/".contains(&ch))
    {
        return None;
    }
    let (root, path) = absolute(url)?;
    if path.contains("//") {
        return None;
    }
    let mut parts = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(component),
        }
    }
    let mut value = format!("{root}/{}", parts.join("/"));
    if !parts.is_empty() && (path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..")) {
        value.push('/');
    }
    Some(value)
}

fn combine(base: &str, fragment: &str) -> Option<String> {
    let (origin, _) = absolute(base)?;
    if absolute(fragment).is_some() {
        return canonical(fragment);
    }
    if fragment.starts_with("//") || fragment.is_empty() {
        return None;
    }
    if fragment.starts_with('/') {
        return canonical(&format!("{origin}{fragment}"));
    }
    let directory = base[origin.len()..]
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    canonical(&format!("{origin}{directory}/{fragment}"))
}

pub(crate) fn transform_url(emu: &mut Emu, call: WindowsAbi, wide: bool, join: bool) -> ApiResult {
    let output_slot = if join { 2 } else { 1 };
    let codec = Encoding::from_wide(wide);
    let first = call.arg(emu, 0)?;

    let second = if join { call.arg(emu, 1)? } else { 0 };
    let output = call.arg(emu, output_slot)?;
    let length = call.arg(emu, output_slot + 1)?;
    let flags = call.arg_u32(emu, output_slot + 2)?;
    let decode = |ptr| String::from_utf16(&codec.read(emu, ptr).ok()?).ok();
    let value = if flags != 0 {
        None
    } else if join {
        decode(first)
            .zip(decode(second))
            .and_then(|(base, fragment)| combine(&base, &fragment))
    } else {
        decode(first).and_then(|url| canonical(&url))
    };
    let Some(value) = value else {
        return Ok(ApiExit::Unsupported);
    };
    let units: Vec<_> = value.encode_utf16().chain([0]).collect();
    let bytes = codec.encode(&units);
    let needed = units.len() as u32;
    let status = match emu.maps.read_dword(length) {
        None => Err(ERROR_INVALID_PARAMETER),
        Some(capacity) if capacity < needed || output == 0 => {
            if emu.maps.write_dword(length, needed) {
                Err(ERROR_INSUFFICIENT_BUFFER)
            } else {
                Err(ERROR_INVALID_PARAMETER)
            }
        }
        Some(_)
            if emu.maps.validate_write_range(length, 4) && emu.maps.write_bytes(output, &bytes) =>
        {
            emu.maps.write_dword(length, needed - 1);
            Ok(1)
        }
        Some(_) => Err(ERROR_INVALID_PARAMETER),
    };
    log_api!(
        emu,
        "url={value:?} output={output:#x} length={length:#x} flags={flags:#x}"
    );
    result(emu, status)
}
