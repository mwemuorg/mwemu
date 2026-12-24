use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::internet::{InternetLibrary, InternetObject};
use crate::winapi::common::trace;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::network::*;

mod urls;
pub(crate) use urls::{crack_url, transform_url};

fn result(emu: &mut Emu, value: Result<u64, u64>) -> ApiResult {
    let value = value.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    Ok(ApiExit::Return(value))
}

pub(crate) fn session(
    emu: &mut Emu,
    call: WindowsAbi,
    library: InternetLibrary,
    encoding: Encoding,
) -> ApiResult {
    let [agent, access, proxy, bypass, flags] = call.args(emu)?;
    let agent = trace::input_string(emu, agent, encoding);
    log_api!(
        emu,
        "agent={agent} access_type={access:#x} proxy={proxy:#x} bypass={bypass:#x} flags={flags:#x}"
    );
    let session = emu
        .handle_management
        .open_internet(library, InternetObject::Session, None);
    result(emu, Ok(session))
}

fn text(emu: &Emu, ptr: u64, encoding: Encoding) -> Option<String> {
    String::from_utf16(&encoding.read(emu, ptr).ok()?).ok()
}

pub(crate) fn open_connection(
    emu: &mut Emu,
    call: WindowsAbi,
    library: InternetLibrary,
    encoding: Encoding,
) -> ApiResult {
    let [parent, server, port] = call.args(emu)?;
    let reserved = if library == InternetLibrary::WinHttp {
        call.arg_u32(emu, 3)?
    } else {
        let service = call.arg_u32(emu, 5)?;
        let _context = call.arg(emu, 7)?;
        if service != INTERNET_SERVICE_HTTP {
            return Ok(ApiExit::Unsupported);
        }
        0
    };
    let server = text(emu, server, encoding);
    let port = port as u16;
    log_api!(emu, "session={parent:#x} server={server:?} port={port}");
    let value = match (emu.handle_management.internet(parent, library), server) {
        (None, _) => Err(ERROR_INVALID_HANDLE),
        (Some(InternetObject::Session), Some(server)) if !server.is_empty() && reserved == 0 => {
            Ok(emu.handle_management.open_internet(
                library,
                InternetObject::Connection { server, port },
                Some(parent),
            ))
        }
        (Some(InternetObject::Session), _) => Err(ERROR_INVALID_PARAMETER),
        _ => Err(ERROR_INTERNET_INCORRECT_HANDLE_TYPE),
    };
    result(emu, value)
}

pub(crate) fn request(
    emu: &mut Emu,
    call: WindowsAbi,
    library: InternetLibrary,
    encoding: Encoding,
) -> ApiResult {
    let [parent, verb, path, _version, _referrer, accept_types, flags] = call.args(emu)?;
    if library != InternetLibrary::WinHttp {
        let _context = call.arg(emu, 7)?;
    }
    let verb = trace::input_string(emu, verb, encoding);
    let path = if path == 0 {
        Some(String::new())
    } else {
        text(emu, path, encoding)
    };
    log_api!(
        emu,
        "connection={parent:#x} verb={verb} path={path:?} accept_types={accept_types:#x} flags={flags:#x}"
    );
    let value = match (emu.handle_management.internet(parent, library), path) {
        (None, _) => Err(ERROR_INVALID_HANDLE),
        (Some(InternetObject::Connection { server, port }), Some(path)) => {
            let (scheme, default_port) = if flags & INTERNET_FLAG_SECURE != 0 {
                ("https", INTERNET_DEFAULT_HTTPS_PORT)
            } else {
                ("http", INTERNET_DEFAULT_HTTP_PORT)
            };
            let suffix = if *port == 0 || *port == default_port {
                String::new()
            } else {
                format!(":{port}")
            };
            let slash = if path.starts_with('/') { "" } else { "/" };
            let url = format!("{scheme}://{server}{suffix}{slash}{path}");
            Ok(emu.handle_management.open_internet(
                library,
                InternetObject::Request { url },
                Some(parent),
            ))
        }
        (Some(InternetObject::Connection { .. }), None) => Err(ERROR_INVALID_PARAMETER),
        _ => Err(ERROR_INTERNET_INCORRECT_HANDLE_TYPE),
    };
    result(emu, value)
}

pub(crate) fn close(emu: &mut Emu, call: WindowsAbi, library: InternetLibrary) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "handle={handle:#x}");
    let closed = emu.handle_management.close_internet(handle, library);
    result(emu, closed.then_some(1).ok_or(ERROR_INVALID_HANDLE))
}

pub(crate) fn query_option(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let [handle, option, buffer, length] = call.args(emu)?;
    log_api!(
        emu,
        "handle={handle:#x} option={option} buffer={buffer:#x} length={length:#x}"
    );
    let Some(object) = emu
        .handle_management
        .internet(handle, InternetLibrary::WinInet)
    else {
        if handle == 0 {
            return Ok(ApiExit::Unsupported);
        }
        return result(emu, Err(ERROR_INVALID_HANDLE));
    };
    let (bytes, terminator) = match (option as u32, object) {
        (INTERNET_OPTION_HANDLE_TYPE, object) => {
            let kind = match object {
                InternetObject::Session => INTERNET_HANDLE_TYPE_INTERNET,
                InternetObject::Connection { .. } => INTERNET_HANDLE_TYPE_CONNECT_HTTP,
                InternetObject::Request { .. } => INTERNET_HANDLE_TYPE_HTTP_REQUEST,
            };
            (kind.to_le_bytes().to_vec(), 0)
        }
        (INTERNET_OPTION_URL, InternetObject::Request { url }) => {
            let units: Vec<_> = url.encode_utf16().chain([0]).collect();
            (encoding.encode(&units), encoding.width())
        }
        _ => {
            return Ok(ApiExit::Unsupported);
        }
    };
    let needed = bytes.len() as u32;
    let value = match emu.maps.read_dword(length) {
        None => Err(ERROR_INVALID_PARAMETER),
        Some(capacity) if buffer == 0 || capacity < needed => {
            if emu.maps.write_dword(length, needed) {
                Err(ERROR_INSUFFICIENT_BUFFER)
            } else {
                Err(ERROR_INVALID_PARAMETER)
            }
        }
        Some(_)
            if emu.maps.write_bytes(buffer, &bytes)
                && emu.maps.write_dword(length, needed - terminator as u32) =>
        {
            Ok(1)
        }
        _ => Err(ERROR_INVALID_PARAMETER),
    };
    result(emu, value)
}

pub fn CreateUrlCacheGroup(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [flags, reserved] = call.args(emu)?;
    let group = if reserved == 0
        && flags as u32 & !(CACHEGROUP_FLAG_NONPURGEABLE | CACHEGROUP_FLAG_GIDONLY) == 0
    {
        emu.handle_management.create_cache_group()
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    };
    log_api!(
        emu,
        "flags={flags:#x} reserved={reserved:#x} group={group:#x}"
    );
    Ok(ApiExit::Return64(group))
}

pub fn DeleteUrlCacheGroup(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let group = call.arg_u64(emu, 0)?;
    let flags_slot = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let flags = call.arg_u32(emu, flags_slot)?;
    let reserved = call.arg(emu, flags_slot + 1)?;
    let value = if flags & !CACHEGROUP_FLAG_FLUSHURL_ONDELETE != 0 || reserved != 0 {
        Err(ERROR_INVALID_PARAMETER)
    } else if emu.handle_management.delete_cache_group(group) {
        Ok(1)
    } else {
        Err(ERROR_FILE_NOT_FOUND)
    };
    log_api!(
        emu,
        "group={group:#x} flags={flags:#x} reserved={reserved:#x}"
    );
    result(emu, value)
}

pub(crate) fn connection_status(
    emu: &mut Emu,
    call: WindowsAbi,
    ext: bool,
    encoding: Encoding,
) -> ApiResult {
    let destination = call.arg(emu, 0)?;

    let reserved = call.arg_u32(emu, if ext { 3 } else { 1 })?;
    let value = (|| {
        if reserved != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if destination != 0
            && !emu
                .maps
                .write_dword(destination, INTERNET_CONNECTION_OFFLINE)
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        Ok(0)
    })();
    if ext && value.is_ok() {
        let name = call.arg(emu, 1)?;
        let capacity = call.arg_u32(emu, 2)?;
        if name != 0 && capacity != 0 {
            emu.maps.write_bytes(name, &encoding.encode(&[0]));
        }
    }
    log_api!(
        emu,
        "flags_out={destination:#x} reserved={reserved} offline=true"
    );
    result(emu, value)
}

pub(crate) fn cookie(
    emu: &mut Emu,
    call: WindowsAbi,
    encoding: Encoding,
    extended: bool,
) -> ApiResult {
    let [url, cookie_name, data, size] = call.args(emu)?;
    if extended {
        let _reserved = call.arg(emu, 5)?;
    }
    log_api!(
        emu,
        "url={url} cookie_name={cookie} data={data:#x} size={size:#x}",
        url = trace::input_string(emu, url, encoding),
        cookie = trace::input_string(emu, cookie_name, encoding)
    );
    let error = if url == 0 || size == 0 || !emu.maps.write_dword(size, 0) {
        ERROR_INVALID_PARAMETER
    } else {
        ERROR_NO_MORE_ITEMS
    };
    result(emu, Err(error))
}
