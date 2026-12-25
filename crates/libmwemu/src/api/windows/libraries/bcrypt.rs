pub(crate) mod dispatch;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::{crypto_state, memory, strings};
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::*;

pub(crate) fn ProcessPrng(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [buffer, size] = call.args(emu)?;
    let ok = emu.fill_random(buffer, size);
    log_api!(emu, "buffer={buffer:#x} size={size} success={ok}");
    Ok(ApiExit::Return(ok.into()))
}

pub fn BCryptGenRandom(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let provider = call.arg(emu, 0)?;
    let buffer = call.arg(emu, 1)?;
    let size = call.arg_u32(emu, 2)?;
    let flags = call.arg_u32(emu, 3)?;
    let system = flags & BCRYPT_USE_SYSTEM_PREFERRED_RNG != 0;
    let status = if flags & !(BCRYPT_USE_SYSTEM_PREFERRED_RNG | BCRYPT_RNG_USE_ENTROPY_IN_BUFFER)
        != 0
        || (system && provider != 0)
    {
        STATUS_INVALID_PARAMETER
    } else if !system
        && provider != BCRYPT_RNG_ALG_HANDLE
        && !emu
            .crypto
            .name(provider)
            .eq_ignore_ascii_case("bcrypt://RNG")
    {
        STATUS_INVALID_HANDLE
    } else if buffer == 0 || !emu.fill_random(buffer, size.into()) {
        STATUS_INVALID_PARAMETER
    } else {
        STATUS_SUCCESS
    };
    log_api!(
        emu,
        "provider={provider:#x} buffer={buffer:#x} size={size} flags={flags:#x} status={status:#x}"
    );
    Ok(ApiExit::Return(status))
}

struct HashAlgorithm {
    name: &'static str,
    id: u32,
    hmac: bool,
}

fn hash_algorithm(emu: &Emu, provider: u64) -> Result<HashAlgorithm, u64> {
    let (algorithm, hmac) = match provider {
        BCRYPT_MD5_ALG_HANDLE => ("MD5", false),
        BCRYPT_SHA1_ALG_HANDLE => ("SHA1", false),
        BCRYPT_SHA256_ALG_HANDLE => ("SHA256", false),
        BCRYPT_HMAC_SHA1_ALG_HANDLE => ("SHA1", true),
        BCRYPT_HMAC_SHA256_ALG_HANDLE => ("SHA256", true),
        _ => {
            let uri = emu.crypto.name(provider);
            if let Some(name) = uri.strip_prefix("bcrypt-hmac://") {
                (name, true)
            } else {
                (
                    uri.strip_prefix("bcrypt://").ok_or(STATUS_INVALID_HANDLE)?,
                    false,
                )
            }
        }
    };
    let (name, id) = match algorithm {
        "MD5" => ("MD5", CALG_MD5),
        "SHA1" => ("SHA1", CALG_SHA1),
        "SHA256" => ("SHA256", CALG_SHA_256),
        _ => return Err(STATUS_NOT_SUPPORTED),
    };
    Ok(HashAlgorithm { name, id, hmac })
}

fn create_hash(emu: &mut Emu, provider: u64, secret: u64, length: u32) -> Result<u64, u64> {
    let algorithm = hash_algorithm(emu, provider)?;
    let key = if algorithm.hmac {
        Some(cng_input(emu, secret, length)?)
    } else if secret != 0 || length != 0 {
        return Err(STATUS_INVALID_PARAMETER);
    } else {
        None
    };
    let handle = emu.crypto.open(format!("bcrypthash://{}", algorithm.name));
    if !emu
        .crypto
        .create_digest(handle, algorithm.id, key.as_deref())
    {
        emu.crypto.close(handle);
        return Err(STATUS_NOT_SUPPORTED);
    }
    Ok(handle)
}

fn release_hash(emu: &mut Emu, handle: u64) -> bool {
    if !emu.crypto.name(handle).starts_with("bcrypthash://") || !emu.crypto.destroy_hash(handle) {
        return false;
    }
    emu.crypto.close(handle);
    true
}

fn update_hash(emu: &mut Emu, handle: u64, input: u64, size: usize) -> Result<(), u64> {
    if !emu.crypto.name(handle).starts_with("bcrypthash://") || !emu.crypto.hash_data(handle, &[]) {
        return Err(STATUS_INVALID_HANDLE);
    }
    if size != 0 && (input == 0 || !emu.maps.can_access_range(input, size, Permission::READ)) {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let mut consumed = 0;
    while consumed < size {
        let address = input + consumed as u64;
        let map = emu
            .maps
            .get_mem_by_addr(address)
            .ok_or(STATUS_INVALID_PARAMETER)?;
        let length = (map.get_bottom() - address).min((size - consumed) as u64) as usize;
        let data = map.read_bytes(address, length);
        if data.len() != length || !emu.crypto.hash_data(handle, &data) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        consumed += length;
    }
    Ok(())
}

fn finish_hash(emu: &mut Emu, handle: u64, output: u64, size: u32) -> Result<(), u64> {
    if !emu.crypto.name(handle).starts_with("bcrypthash://") || !emu.crypto.hash_data(handle, &[]) {
        return Err(STATUS_INVALID_HANDLE);
    }
    let expected = emu
        .crypto
        .get_hash_param(handle, HP_HASHSIZE)
        .ok_or(STATUS_INVALID_HANDLE)?;
    if output == 0
        || size.to_le_bytes().as_slice() != expected
        || !emu.maps.validate_write_range(output, u64::from(size))
    {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let digest = emu
        .crypto
        .get_hash_param(handle, HP_HASHVAL)
        .ok_or(STATUS_INVALID_HANDLE)?;
    if emu.maps.write_bytes(output, &digest) {
        Ok(())
    } else {
        Err(STATUS_INVALID_PARAMETER)
    }
}

pub fn BCryptCreateHash(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [
        provider,
        output,
        object,
        object_size,
        secret,
        secret_size,
        flags,
    ] = call.args(emu)?;
    let result =
        if !memory::writable_pointer(emu, output) || (object == 0 && object_size as u32 != 0) {
            Err(STATUS_INVALID_PARAMETER)
        } else if flags as u32 != 0 {
            Err(STATUS_NOT_SUPPORTED)
        } else {
            create_hash(emu, provider, secret, secret_size as u32).and_then(|handle| {
                if memory::write_pointer(emu, output, handle) {
                    Ok(())
                } else {
                    release_hash(emu, handle);
                    Err(STATUS_INVALID_PARAMETER)
                }
            })
        };
    log_api!(
        emu,
        "provider={provider:#x} output={output:#x} flags={flags:#x}"
    );
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptHashData(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, input, size, flags] = call.args(emu)?;
    let result = if flags as u32 == 0 {
        update_hash(emu, handle, input, size as u32 as usize)
    } else {
        Err(STATUS_INVALID_PARAMETER)
    };
    log_api!(
        emu,
        "hash={handle:#x} input={input:#x} size={size} flags={flags:#x}"
    );
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptFinishHash(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, output, size, flags] = call.args(emu)?;
    let result = if flags as u32 == 0 {
        finish_hash(emu, handle, output, size as u32)
    } else {
        Err(STATUS_INVALID_PARAMETER)
    };
    log_api!(
        emu,
        "hash={handle:#x} output={output:#x} size={size} flags={flags:#x}"
    );
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptHash(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [provider, secret, secret_size, input, size, output, capacity] = call.args(emu)?;
    let result = create_hash(emu, provider, secret, secret_size as u32).and_then(|handle| {
        let result = update_hash(emu, handle, input, size as u32 as usize)
            .and_then(|()| finish_hash(emu, handle, output, capacity as u32));
        release_hash(emu, handle);
        result
    });
    log_api!(
        emu,
        "provider={provider:#x} input_size={size} output_size={capacity}"
    );
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptDestroyHash(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hash = call.arg(emu, 0)?;
    let status = if release_hash(emu, hash) {
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_HANDLE
    };
    log_api!(emu, "hash={hash:#x}");
    Ok(ApiExit::Return(status))
}

pub fn BCryptOpenAlgorithmProvider(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [output, algorithm, implementation, flags] = call.args(emu)?;
    let name = strings::read_text_checked(emu, algorithm, true);
    let provider = if implementation == 0 {
        None
    } else {
        strings::read_text_checked(emu, implementation, true)
    };
    let result = if !memory::writable_pointer(emu, output)
        || name.is_none()
        || (implementation != 0 && provider.is_none())
    {
        Err(STATUS_INVALID_PARAMETER)
    } else if flags as u32 & !BCRYPT_ALG_HANDLE_HMAC_FLAG != 0
        || provider
            .as_deref()
            .is_some_and(|p| !p.eq_ignore_ascii_case(MS_PRIMITIVE_PROVIDER))
    {
        Err(STATUS_NOT_SUPPORTED)
    } else {
        let name = name.as_deref().unwrap_or_default().to_ascii_uppercase();
        match name.as_str() {
            "MD5" | "SHA1" | "SHA256" | "AES" | "3DES" | "RC4" | "RNG" | "RSA" | "DSA"
            | "ECDSA_P256" | "ECDH_P256" => {
                let prefix = if flags as u32 & BCRYPT_ALG_HANDLE_HMAC_FLAG != 0 {
                    "bcrypt-hmac"
                } else {
                    "bcrypt"
                };
                let handle = emu.crypto.open(format!("{prefix}://{name}"));
                if memory::write_pointer(emu, output, handle) {
                    Ok(())
                } else {
                    emu.crypto.close(handle);
                    Err(STATUS_INVALID_PARAMETER)
                }
            }
            _ => Err(STATUS_NOT_SUPPORTED),
        }
    };
    log_api!(
        emu,
        "algorithm={name:?} implementation={provider:?} flags={flags:#x}"
    );
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptCloseAlgorithmProvider(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [provider, flags] = call.args(emu)?;
    let uri = emu.crypto.name(provider);
    let status = if flags as u32 != 0 {
        STATUS_INVALID_PARAMETER
    } else if uri.starts_with("bcrypt://") || uri.starts_with("bcrypt-hmac://") {
        emu.crypto.close(provider);
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_HANDLE
    };
    log_api!(emu, "provider={provider:#x} flags={flags:#x}");
    Ok(ApiExit::Return(status))
}

fn cng_input(emu: &Emu, address: u64, length: u32) -> Result<Vec<u8>, u64> {
    if u64::from(length) > emu.maps.max_alloc_size {
        return Err(STATUS_NOT_SUPPORTED);
    }
    if length == 0 {
        return Ok(Vec::new());
    }
    memory::read_guest_bytes(emu, address, length as usize).ok_or(STATUS_INVALID_PARAMETER)
}

pub fn BCryptDeriveKeyPBKDF2(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const MAX_HMAC_OPERATIONS: u64 = 1_000_000;

    let [provider, password, password_size, salt, salt_size] = call.args(emu)?;
    let iterations = call.arg_u64(emu, 5)?;
    let next = if emu.cfg.arch.is_64bits() { 6 } else { 7 };
    let output = call.arg(emu, next)?;
    let size = call.arg_u32(emu, next + 1)?;
    let flags = call.arg_u32(emu, next + 2)?;
    log_api!(
        emu,
        "provider={provider:#x} password_size={password_size} salt_size={salt_size} iterations={iterations} output_size={size}"
    );
    let result = (|| {
        let uri = emu.crypto.name(provider);
        let (alg_id, block) = match (provider, uri) {
            (BCRYPT_HMAC_SHA1_ALG_HANDLE, _) | (_, "bcrypt-hmac://SHA1") => (CALG_SHA1, 20),
            (BCRYPT_HMAC_SHA256_ALG_HANDLE, _) | (_, "bcrypt-hmac://SHA256") => (CALG_SHA_256, 32),
            _ => return Err(STATUS_INVALID_HANDLE),
        };
        if flags != 0
            || size == 0
            || iterations == 0
            || output == 0
            || !emu.maps.validate_write_range(output, u64::from(size))
        {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if iterations.saturating_mul(u64::from(size).div_ceil(block)) > MAX_HMAC_OPERATIONS
            || u64::from(size) > emu.maps.max_alloc_size
        {
            return Err(STATUS_NOT_SUPPORTED);
        }
        let password = cng_input(emu, password, password_size as u32)?;
        let salt = cng_input(emu, salt, salt_size as u32)?;
        let mut key = vec![0; size as usize];
        crypto_state::pbkdf2_derive(alg_id, &password, &salt, iterations as u32, &mut key);
        if emu.maps.write_bytes(output, &key) {
            Ok(())
        } else {
            Err(STATUS_INVALID_PARAMETER)
        }
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptGenerateSymmetricKey(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [
        provider,
        output,
        object,
        object_size,
        secret,
        secret_size,
        flags,
    ] = call.args(emu)?;
    log_api!(
        emu,
        "provider={provider:#x} secret_size={secret_size} output={output:#x}"
    );
    let result = (|| {
        let length = secret_size as u32;
        if flags as u32 != 0
            || !memory::writable_pointer(emu, output)
            || (object == 0 && object_size as u32 != 0)
        {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let uri = emu.crypto.name(provider);
        let (algorithm, key_type) = match (provider, uri, length) {
            (BCRYPT_AES_CBC_ALG_HANDLE, _, 16) | (_, "bcrypt://AES", 16) => {
                (CALG_AES_128, "aes-cbc")
            }
            (BCRYPT_AES_CBC_ALG_HANDLE, _, 32) | (_, "bcrypt://AES", 32) => {
                (CALG_AES_256, "aes-cbc")
            }
            (BCRYPT_3DES_CBC_ALG_HANDLE, _, 24) | (_, "bcrypt://3DES", 24) => {
                (CALG_3DES, "3des-cbc")
            }
            (BCRYPT_RC4_ALG_HANDLE, _, 1..=256) | (_, "bcrypt://RC4", 1..=256) => (CALG_RC4, "rc4"),
            (_, uri, _) if uri.starts_with("bcrypt://") => return Err(STATUS_NOT_SUPPORTED),
            _ => return Err(STATUS_INVALID_HANDLE),
        };
        let bytes = cng_input(emu, secret, length)?;
        let key = emu.crypto.open(format!("bcryptkey://{key_type}"));
        emu.crypto.create_key(key, algorithm, length * 8);
        emu.crypto.set_key_data(key, &bytes);
        if memory::write_pointer(emu, output, key) {
            Ok(())
        } else {
            emu.crypto.destroy_key(key);
            emu.crypto.close(key);
            Err(STATUS_INVALID_PARAMETER)
        }
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptDestroyKey(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let key = call.arg(emu, 0)?;
    let ok = emu.crypto.name(key).starts_with("bcryptkey://") && emu.crypto.destroy_key(key);
    if ok {
        emu.crypto.close(key);
    }
    log_api!(emu, "key={key:#x}");
    Ok(ApiExit::Return(if ok {
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_HANDLE
    }))
}

pub(crate) fn cipher(emu: &mut Emu, call: WindowsAbi, decrypt: bool) -> ApiResult {
    let [
        key,
        input,
        input_len,
        padding,
        iv,
        iv_len,
        output,
        capacity,
        written,
        flags,
    ] = call.args(emu)?;
    let length = input_len as u32 as usize;
    let flags = flags as u32;
    log_api!(
        emu,
        "key={key:#x} input_size={length} iv_size={iv_len} output_size={capacity} flags={flags:#x}"
    );
    let result = (|| {
        let block: usize = match emu.crypto.name(key) {
            "bcryptkey://rc4" => 1,
            "bcryptkey://aes-cbc" => 16,
            "bcryptkey://3des-cbc" => 8,
            _ => return Err(STATUS_INVALID_HANDLE),
        };
        if padding != 0 || flags & !BCRYPT_BLOCK_PADDING != 0 || (block == 1 && flags != 0) {
            return Err(STATUS_NOT_SUPPORTED);
        }
        let padded = flags & BCRYPT_BLOCK_PADDING != 0;
        if (decrypt || !padded) && !length.is_multiple_of(block) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if written == 0 || !emu.maps.validate_write_range(written, 4) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let required = if padded && !decrypt {
            length
                .checked_add(block - length % block)
                .ok_or(STATUS_INVALID_PARAMETER)?
        } else {
            length
        };
        if required as u64 > emu.maps.max_alloc_size {
            return Err(STATUS_NOT_SUPPORTED);
        }
        if output == 0 {
            emu.maps.write_dword(written, required as u32);
            return Ok(());
        }
        if (!padded || !decrypt) && (capacity as u32 as usize) < required {
            return Err(STATUS_BUFFER_TOO_SMALL);
        }
        let mut data = cng_input(emu, input, length as u32)?;
        let mut chain = if iv != 0 {
            if iv_len as u32 as usize != block
                || block == 1
                || !emu.maps.validate_write_range(iv, block as u64)
            {
                return Err(STATUS_INVALID_PARAMETER);
            }
            cng_input(emu, iv, block as u32)?
        } else {
            if iv_len as u32 != 0 {
                return Err(STATUS_INVALID_PARAMETER);
            }
            vec![0; block]
        };
        if padded && !decrypt {
            data.resize(required, (required - length) as u8);
        }
        if block == 1 {
            if !emu.crypto.encrypt_data(key, &mut data) {
                return Err(STATUS_INVALID_HANDLE);
            }
        } else {
            for chunk in data.chunks_exact_mut(block) {
                if decrypt {
                    let mut next = [0; 16];
                    next[..block].copy_from_slice(chunk);
                    if !emu.crypto.decrypt_data(key, chunk) {
                        return Err(STATUS_INVALID_HANDLE);
                    }
                    for (byte, prev) in chunk.iter_mut().zip(&chain) {
                        *byte ^= prev;
                    }
                    chain.copy_from_slice(&next[..block]);
                } else {
                    for (byte, prev) in chunk.iter_mut().zip(&chain) {
                        *byte ^= prev;
                    }
                    if !emu.crypto.encrypt_data(key, chunk) {
                        return Err(STATUS_INVALID_HANDLE);
                    }
                    chain.copy_from_slice(chunk);
                }
            }
            if padded && decrypt {
                let count = usize::from(*data.last().ok_or(STATUS_INVALID_PARAMETER)?);
                if count == 0
                    || count > block
                    || !data[data.len() - count..]
                        .iter()
                        .all(|&b| usize::from(b) == count)
                {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                data.truncate(data.len() - count);
            }
        }
        if (capacity as u32 as usize) < data.len() {
            return Err(STATUS_BUFFER_TOO_SMALL);
        }
        if !data.is_empty() && !emu.maps.write_bytes(output, &data) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if iv != 0 {
            emu.maps.write_bytes(iv, &chain);
        }
        emu.maps.write_dword(written, data.len() as u32);
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}

pub fn BCryptSetProperty(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [object, property, input, length, flags] = call.args(emu)?;
    let name = strings::read_text_checked(emu, property, true);
    let uri = emu.crypto.name(object);
    let status = if flags as u32 != 0 || name.is_none() || input == 0 {
        STATUS_INVALID_PARAMETER
    } else if uri.is_empty() {
        STATUS_INVALID_HANDLE
    } else if name.as_deref() != Some(BCRYPT_CHAINING_MODE)
        || !matches!(
            uri,
            "bcrypt://AES" | "bcrypt://3DES" | "bcryptkey://aes-cbc" | "bcryptkey://3des-cbc"
        )
    {
        STATUS_NOT_SUPPORTED
    } else {
        // CNG requires a NUL-terminated mode string regardless of cbInput.
        // CBC is the default and the only chaining mode modeled for these objects.
        match strings::read_text_checked(emu, input, true).as_deref() {
            Some(BCRYPT_CHAIN_MODE_CBC) => STATUS_SUCCESS,
            Some(_) => STATUS_NOT_SUPPORTED,
            None => STATUS_INVALID_PARAMETER,
        }
    };
    log_api!(
        emu,
        "object={object:#x} property={name:?} length={length} status={status:#x}"
    );
    Ok(ApiExit::Return(status))
}

pub fn BCryptGetProperty(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const HASH_OBJECT_BYTES: u32 = 128;

    let [object, property, output, capacity, written, flags] = call.args(emu)?;
    let name = strings::read_text_checked(emu, property, true);
    log_api!(
        emu,
        "object={object:#x} property={name:?} output={output:#x} capacity={capacity}"
    );
    let result = (|| {
        if flags as u32 != 0 || written == 0 || !emu.maps.validate_write_range(written, 4) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let uri = emu.crypto.name(object);
        let alg = hash_algorithm(emu, object)
            .ok()
            .map(|algorithm| algorithm.name)
            .or_else(|| {
                uri.strip_prefix("bcrypthash://")
                    .or_else(|| uri.strip_prefix("bcrypt-hmac://"))
                    .or_else(|| uri.strip_prefix("bcrypt://"))
            })
            .ok_or(STATUS_INVALID_HANDLE)?;
        let value = match (name.as_deref().ok_or(STATUS_INVALID_PARAMETER)?, alg) {
            ("HashDigestLength", "MD5") => 16,
            ("HashDigestLength", "SHA1") => 20,
            ("HashDigestLength", "SHA256") => 32,
            ("HashBlockLength", "MD5" | "SHA1" | "SHA256") => 64,
            ("ObjectLength", "MD5" | "SHA1" | "SHA256") => HASH_OBJECT_BYTES,
            ("BlockLength", "AES") => 16,
            ("BlockLength", "3DES") => 8,
            ("BlockLength", "RC4") => 1,
            _ => return Err(STATUS_NOT_SUPPORTED),
        };
        emu.maps.write_dword(written, 4);
        if output != 0 {
            if (capacity as u32) < 4 {
                return Err(STATUS_BUFFER_TOO_SMALL);
            }
            if !emu.maps.write_dword(output, value) {
                return Err(STATUS_INVALID_PARAMETER);
            }
        }
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(STATUS_SUCCESS)))
}
