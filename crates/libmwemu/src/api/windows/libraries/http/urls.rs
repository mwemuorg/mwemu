use std::ops::Range;

use super::result;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::common::strings::string_bytes;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::network::*;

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

struct UrlParts {
    scheme: u32,
    port: u16,
    scheme_name: Range<usize>,
    host: Range<usize>,
    user: Option<Range<usize>>,
    password: Option<Range<usize>>,
    path: Range<usize>,
    extra: Option<Range<usize>>,
}

fn split_url(url: &str, split_extra: bool) -> Result<Option<UrlParts>, u64> {
    let (name, rest) = url
        .split_once("://")
        .ok_or(ERROR_INTERNET_UNRECOGNIZED_SCHEME)?;
    let (scheme, default_port) = if name.eq_ignore_ascii_case("https") {
        (INTERNET_SCHEME_HTTPS, INTERNET_DEFAULT_HTTPS_PORT)
    } else if name.eq_ignore_ascii_case("http") {
        (INTERNET_SCHEME_HTTP, INTERNET_DEFAULT_HTTP_PORT)
    } else {
        return Ok(None);
    };
    let start = url.len() - rest.len();
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let path_start = start + authority.len();
    let (user, password, server) = match authority.rsplit_once('@') {
        Some((info, server)) => {
            let end = start + info.len();
            match info.find(':') {
                Some(i) => (Some(start..start + i), Some(start + i + 1..end), server),
                None => (Some(start..end), None, server),
            }
        }
        None => (None, None, authority),
    };
    let host_start = path_start - server.len();
    let (host, port) = match server.rsplit_once(':') {
        Some((host, digits)) if !server.ends_with(']') => {
            let port = digits
                .parse::<u16>()
                .map_err(|_| ERROR_INTERNET_INVALID_URL)?;
            (host, port)
        }
        _ => (server, default_port),
    };
    if host.is_empty() || host.starts_with('[') != host.ends_with(']') {
        return Err(ERROR_INTERNET_INVALID_URL);
    }
    let path_end = if split_extra {
        url[path_start..]
            .find(['?', '#'])
            .map_or(url.len(), |i| path_start + i)
    } else {
        url.len()
    };
    Ok(Some(UrlParts {
        scheme,
        port,
        scheme_name: 0..name.len(),
        host: host_start..host_start + host.len(),
        user,
        password,
        path: path_start..path_end,
        extra: (path_end < url.len()).then_some(path_end..url.len()),
    }))
}

struct UrlInput {
    address: u64,
    width: usize,
    bytes: Vec<u8>,
}

impl UrlInput {
    fn write_part(
        &self,
        emu: &mut Emu,
        field: u64,
        range: Option<Range<usize>>,
    ) -> Result<(), u64> {
        let length = field + pointer_size(emu);
        let capacity = emu.maps.read_dword(length).ok_or(ERROR_NOACCESS)?;
        let output = read_pointer(emu, field).ok_or(ERROR_NOACCESS)?;
        if capacity == 0 && output == 0 {
            return Ok(());
        }
        let count = range.as_ref().map_or(0, Range::len) as u32;
        if output == 0 {
            if let Some(range) = range {
                let ptr = self
                    .address
                    .checked_add((range.start * self.width) as u64)
                    .ok_or(ERROR_NOACCESS)?;
                if !write_pointer(emu, field, ptr) {
                    return Err(ERROR_NOACCESS);
                }
            }
        } else {
            if capacity <= count {
                emu.maps.write_dword(length, count + 1);
                return Err(ERROR_INSUFFICIENT_BUFFER);
            }
            let mut value = match range {
                Some(r) => self.bytes[r.start * self.width..r.end * self.width].to_vec(),
                None => Vec::new(),
            };
            value.resize(value.len() + self.width, 0);
            if !emu.maps.write_bytes(output, &value) {
                return Err(ERROR_NOACCESS);
            }
        }
        emu.maps.write_dword(length, count);
        Ok(())
    }

    fn write_components(&self, emu: &mut Emu, out: u64) -> Result<Option<u64>, u64> {
        // URL_COMPONENTS packs nScheme and nPort after the first two pointer/length pairs.
        let word = pointer_size(emu);
        let dword = size_of::<u32>() as u64;
        let scheme = word;
        let scheme_id = scheme + word + dword;
        let host = scheme_id + dword;
        let port = host + word + dword;
        let user = port + dword;
        let stride = 2 * word;
        let password = user + stride;
        let path = password + stride;
        let extra = path + stride;
        let size = extra + stride;
        if out == 0 || emu.maps.read_dword(out) != Some(size as u32) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !emu.maps.validate_write_range(out, size) {
            return Err(ERROR_NOACCESS);
        }
        let split_extra = emu
            .maps
            .read_dword(out + extra + word)
            .ok_or(ERROR_NOACCESS)?
            != 0
            || read_pointer(emu, out + extra).ok_or(ERROR_NOACCESS)? != 0;
        // Parse delimiters in code units. Copy the original bytes, including non-ASCII text.
        let view: String = self
            .bytes
            .chunks_exact(self.width)
            .map(|unit| {
                if unit[0].is_ascii() && (self.width == 1 || unit[1] == 0) {
                    unit[0] as char
                } else {
                    '_'
                }
            })
            .collect();
        let Some(parts) = split_url(&view, split_extra)? else {
            return Ok(None);
        };
        emu.maps.write_dword(out + scheme_id, parts.scheme);
        emu.maps.write_word(out + port, parts.port);
        let mut status = Ok(Some(1));
        for (field, range) in [
            (scheme, Some(parts.scheme_name)),
            (host, Some(parts.host)),
            (user, parts.user),
            (password, parts.password),
            (path, Some(parts.path)),
            (extra, parts.extra),
        ] {
            match self.write_part(emu, out + field, range) {
                Err(ERROR_INSUFFICIENT_BUFFER) => status = Err(ERROR_INSUFFICIENT_BUFFER),
                other => other?,
            }
        }
        status
    }
}

pub(crate) fn crack_url(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let [url, length, flags, components] = call.args(emu)?;
    let length = length as u32;
    let flags = flags as u32;
    log_api!(
        emu,
        "url={url:#x} length={length} flags={flags:#x} components={components:#x}"
    );
    if flags != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let limit = (length != 0).then_some(length as usize);
    let Some(bytes) = string_bytes(emu, url, matches!(encoding, Encoding::Wide), limit) else {
        return result(emu, Err(ERROR_INVALID_PARAMETER));
    };
    let input = UrlInput {
        address: url,
        width: encoding.width(),
        bytes,
    };
    match input.write_components(emu, components) {
        Ok(None) => Ok(ApiExit::Unsupported),
        Ok(Some(value)) => result(emu, Ok(value)),
        Err(error) => result(emu, Err(error)),
    }
}
