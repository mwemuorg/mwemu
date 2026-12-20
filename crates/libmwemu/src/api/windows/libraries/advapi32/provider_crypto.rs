use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::crypto_state::{CSP_PROVIDERS, DEFAULT_CSP_NAME};
use crate::winapi::common::{memory, trace::input_string};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::*;

const MAX_CRYPTO_BUFFER: usize = 16 << 20;

pub(super) fn is_csp_key(emu: &Emu, handle: u64) -> bool {
    let uri = emu.crypto.name(handle);
    uri.starts_with("cryptkey:") || uri.starts_with("derivedkey:")
}

pub(super) fn is_csp_hash(emu: &Emu, handle: u64) -> bool {
    emu.crypto.name(handle).starts_with("crypthash:")
}

pub(super) fn return_bool(emu: &mut Emu, operation: Result<(), u64>) -> ApiResult {
    if let Err(error) = operation {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(operation.is_ok().into()))
}

pub(crate) fn acquire(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [output, container, provider_name, provider_type, flags] = call.args(emu)?;
    let encoding = Encoding::from_wide(wide);
    log_api!(
        emu,
        "provider_out={output:#x} container={} provider_name={} provider_type={provider_type} flags={flags:#x}",
        input_string(emu, container, encoding),
        input_string(emu, provider_name, encoding)
    );
    if output == 0 || !memory::writable_pointer(emu, output) {
        return return_bool(emu, Err(ERROR_NOACCESS));
    }
    let provider = if provider_name == 0 {
        Some(DEFAULT_CSP_NAME)
    } else {
        let name = match encoding.read(emu, provider_name) {
            Ok(name) => String::from_utf16_lossy(&name),
            Err(error) => {
                return return_bool(emu, Err(error));
            }
        };
        CSP_PROVIDERS
            .iter()
            .find_map(|&(_, candidate)| candidate.eq_ignore_ascii_case(&name).then_some(candidate))
    };
    let Some(provider) = provider else {
        return Ok(ApiExit::Unsupported);
    };
    if provider_type as u32 != PROV_RSA_FULL
        || container != 0
        || flags as u32 & !(CRYPT_VERIFYCONTEXT | CRYPT_SILENT) != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    let provider = emu.crypto.open(provider);
    memory::write_pointer(emu, output, provider);
    return_bool(emu, Ok(()))
}

pub(crate) fn CryptCreateHash(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [provider, algorithm, key, flags, output] = call.args(emu)?;
    log_api!(
        emu,
        "provider={provider:#x} algorithm={algorithm:#x} key={key:#x} flags={flags:#x} hash_out={output:#x}"
    );
    let operation = if output == 0 || !memory::writable_pointer(emu, output) {
        Err(ERROR_NOACCESS)
    } else if emu.crypto.provider(provider).is_none() {
        Err(ERROR_INVALID_HANDLE)
    } else if flags as u32 != 0
        || key != 0
        || !matches!(algorithm as u32, CALG_MD5 | CALG_SHA1 | CALG_SHA_256)
    {
        return Ok(ApiExit::Unsupported);
    } else {
        let handle = emu.crypto.open("crypthash://");
        if emu.crypto.create_hash(handle, algorithm as u32)
            && memory::write_pointer(emu, output, handle)
        {
            Ok(())
        } else {
            emu.crypto.destroy_hash(handle);
            emu.crypto.close(handle);
            Err(ERROR_INVALID_PARAMETER)
        }
    };
    return_bool(emu, operation)
}

pub(crate) fn CryptHashData(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hash, data] = call.args(emu)?;
    let length = call.arg_u32(emu, 2)? as usize;
    let flags = call.arg_u32(emu, 3)?;
    log_api!(
        emu,
        "hash={hash:#x} data={data:#x} length={length} flags={flags:#x}"
    );
    if !is_csp_hash(emu, hash) {
        return return_bool(emu, Err(NTE_BAD_HASH));
    }
    if flags != 0 || length > MAX_CRYPTO_BUFFER {
        return Ok(ApiExit::Unsupported);
    }
    let operation = if length == 0 {
        Some(Vec::new())
    } else {
        memory::read_guest_bytes(emu, data, length)
    }
    .ok_or(ERROR_NOACCESS)
    .and_then(|bytes| {
        if emu.crypto.hash_data(hash, &bytes) {
            Ok(())
        } else {
            Err(NTE_BAD_HASH_STATE)
        }
    });
    return_bool(emu, operation)
}

pub(crate) fn transform(emu: &mut Emu, call: WindowsAbi, encrypt: bool) -> ApiResult {
    let [key, hash, final_block, flags, data, length_out] = call.args(emu)?;
    let capacity = if encrypt {
        call.arg_u32(emu, 6)?
    } else {
        u32::MAX
    };
    log_api!(
        emu,
        "key={key:#x} hash={hash:#x} final_block={final_block} flags={flags:#x} data={data:#x} data_length={length_out:#x}"
    );
    if !is_csp_key(emu, key) {
        return return_bool(emu, Err(NTE_BAD_KEY));
    }
    if hash != 0 && !is_csp_hash(emu, hash) {
        return return_bool(emu, Err(NTE_BAD_HASH));
    }
    let Some(length) = emu.maps.read_dword(length_out).filter(|_| {
        length_out != 0
            && emu
                .maps
                .validate_write_range(length_out, size_of::<u32>() as u64)
    }) else {
        return return_bool(emu, Err(ERROR_NOACCESS));
    };
    let algorithm = emu
        .crypto
        .get_key_param(key, KP_ALGID)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes);
    let Some(algorithm) = algorithm else {
        return return_bool(emu, Err(NTE_BAD_KEY));
    };
    if algorithm != CALG_RC4
        || flags as u32 != 0
        || hash != 0
        || length as usize > MAX_CRYPTO_BUFFER
    {
        return Ok(ApiExit::Unsupported);
    }
    let operation = if encrypt && data == 0 {
        Ok(())
    } else if length > capacity {
        Err(ERROR_MORE_DATA)
    } else if data == 0 || !emu.maps.validate_write_range(data, length.into()) {
        Err(ERROR_NOACCESS)
    } else {
        memory::read_guest_bytes(emu, data, length as usize)
            .ok_or(ERROR_NOACCESS)
            .and_then(|mut bytes| {
                if !emu
                    .crypto
                    .transform_rc4(key, &mut bytes, final_block as u32 != 0)
                {
                    return Err(NTE_BAD_KEY);
                }
                if !bytes.is_empty() && !emu.maps.write_bytes(data, &bytes) {
                    return Err(ERROR_NOACCESS);
                }
                Ok(())
            })
    };
    return_bool(emu, operation)
}

pub(crate) fn CryptReleaseContext(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [provider, flags] = call.args(emu)?;
    log_api!(emu, "provider={provider:#x} flags={flags:#x}");
    let operation = if flags as u32 != 0 {
        Err(ERROR_INVALID_PARAMETER)
    } else if emu.crypto.provider(provider).is_some() && emu.crypto.close(provider) {
        Ok(())
    } else {
        Err(ERROR_INVALID_HANDLE)
    };
    return_bool(emu, operation)
}
