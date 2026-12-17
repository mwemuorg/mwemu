use super::provider_crypto::{is_csp_hash, is_csp_key, return_bool};
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::winapi::common::crypto_state::{CSP_PROVIDERS, DEFAULT_CSP_NAME};
use crate::winapi::common::{memory, trace};
use crate::winapi::environment_store::Encoding;
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::*;

const MAX_RC4_KEY_BYTES: usize = 256;

fn valid_object(emu: &Emu, handle: u64, is_hash: bool) -> bool {
    if is_hash {
        is_csp_hash(emu, handle)
    } else {
        is_csp_key(emu, handle)
    }
}

fn destroy(emu: &mut Emu, name: &str, is_hash: bool) {
    let call = WinApi(Stdcall);
    let handle = api_try!(emu, call.arg(emu, 0));
    let ok = if is_hash {
        is_csp_hash(emu, handle) && emu.crypto.destroy_hash(handle)
    } else {
        is_csp_key(emu, handle) && emu.crypto.destroy_key(handle)
    };
    if ok {
        emu.crypto.close(handle);
    }
    log_red!(emu, "advapi32!{name} handle={handle:#x}");
    return_bool(
        emu,
        if ok {
            Ok(())
        } else {
            Err(ERROR_INVALID_HANDLE)
        },
        1,
    );
}

pub fn CryptDestroyKey(emu: &mut Emu) {
    destroy(emu, "CryptDestroyKey", false);
}

pub fn CryptDestroyHash(emu: &mut Emu) {
    destroy(emu, "CryptDestroyHash", true);
}

fn parameter(emu: &mut Emu, name: &str, is_hash: bool) {
    let call = WinApi(Stdcall);
    let [handle, parameter, output, size, flags] = api_try!(emu, call.args(emu));
    log_red!(
        emu,
        "advapi32!{name} handle={handle:#x} parameter={parameter} output={output:#x} size={size:#x} flags={flags:#x}"
    );
    let result = (|| {
        if flags as u32 != 0
            || size == 0
            || !emu.maps.validate_write_range(size, size_of::<u32>() as u64)
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !valid_object(emu, handle, is_hash) {
            return Err(ERROR_INVALID_HANDLE);
        }
        let capacity = if output == 0 {
            None
        } else {
            Some(emu.maps.read_dword(size).ok_or(ERROR_NOACCESS)? as usize)
        };
        if is_hash && parameter as u32 == HP_HASHVAL {
            let bytes = emu
                .crypto
                .get_hash_param(handle, HP_HASHSIZE)
                .ok_or(ERROR_INVALID_HANDLE)?;
            let length = u32::from_le_bytes(bytes.try_into().map_err(|_| ERROR_INVALID_PARAMETER)?);
            emu.maps.write_dword(size, length);
            if output == 0 {
                return Ok(());
            }
            if capacity.is_some_and(|available| available < length as usize) {
                return Err(ERROR_MORE_DATA);
            }
            if !emu.maps.validate_write_range(output, u64::from(length)) {
                return Err(ERROR_NOACCESS);
            }
        }
        let bytes = if is_hash {
            emu.crypto.get_hash_param(handle, parameter as u32)
        } else {
            emu.crypto.get_key_param(handle, parameter as u32)
        }
        .ok_or(ERROR_INVALID_PARAMETER)?;
        emu.maps.write_dword(size, bytes.len() as u32);
        if let Some(capacity) = capacity {
            if capacity < bytes.len() {
                return Err(ERROR_MORE_DATA);
            }
            if !emu.maps.write_bytes(output, &bytes) {
                return Err(ERROR_NOACCESS);
            }
        }
        Ok(())
    })();
    return_bool(emu, result, 5);
}

pub fn CryptGetHashParam(emu: &mut Emu) {
    parameter(emu, "CryptGetHashParam", true);
}

pub fn CryptGetKeyParam(emu: &mut Emu) {
    parameter(emu, "CryptGetKeyParam", false);
}

pub fn CryptGenKey(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let [provider, alg_id, flags, output] = api_try!(emu, call.args(emu));
    log_red!(
        emu,
        "advapi32!CryptGenKey provider={provider:#x} algorithm={alg_id:#x} flags={flags:#x} output={output:#x}"
    );
    let bits = flags as u32 >> u16::BITS;
    let options = flags as u32 & u16::MAX as u32;
    let requested = (bits / u8::BITS) as usize;
    if alg_id as u32 != CALG_RC4
        || options & !CRYPT_EXPORTABLE != 0
        || !bits.is_multiple_of(u8::BITS)
        || (requested != 0 && !(RC4_BASE_KEY_BYTES..=MAX_RC4_KEY_BYTES).contains(&requested))
    {
        policy::unsupported(emu, "advapi32", "CryptGenKey", emu.pc());
        return;
    }
    let Some(default_length) = emu.crypto.rc4_key_bytes(provider) else {
        return_bool(emu, Err(ERROR_INVALID_HANDLE), 4);
        return;
    };
    let result = if !memory::writable_pointer(emu, output) {
        Err(ERROR_NOACCESS)
    } else {
        let handle = emu.crypto.open("cryptkey:rc4");
        let length = if requested == 0 {
            default_length
        } else {
            requested
        };
        let bytes: Vec<u8> = (0..length.div_ceil(size_of::<u64>()))
            .flat_map(|_| emu.random_u64().to_le_bytes())
            .take(length)
            .collect();
        emu.crypto
            .create_key(handle, CALG_RC4, length as u32 * u8::BITS);
        emu.crypto.set_key_data(handle, &bytes);
        emu.crypto
            .set_exportable(handle, options & CRYPT_EXPORTABLE != 0);
        memory::write_pointer(emu, output, handle);
        Ok(())
    };
    return_bool(emu, result, 4);
}

pub fn CryptDeriveKey(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let [provider, alg_id, base_hash, flags, output] = api_try!(emu, call.args(emu));
    log_red!(
        emu,
        "advapi32!CryptDeriveKey provider={provider:#x} algorithm={alg_id:#x} hash={base_hash:#x} flags={flags:#x} output={output:#x}"
    );
    if alg_id as u32 != CALG_RC4 || flags as u32 & !CRYPT_EXPORTABLE != 0 {
        policy::unsupported(emu, "advapi32", "CryptDeriveKey", emu.pc());
        return;
    }
    let result = if emu.crypto.provider(provider).is_none() || !is_csp_hash(emu, base_hash) {
        Err(ERROR_INVALID_HANDLE)
    } else if !memory::writable_pointer(emu, output) {
        Err(ERROR_NOACCESS)
    } else {
        let handle = emu.crypto.open("derivedkey:rc4");
        if emu.crypto.derive_rc4(handle, base_hash, provider) {
            emu.crypto
                .set_exportable(handle, flags as u32 & CRYPT_EXPORTABLE != 0);
            memory::write_pointer(emu, output, handle);
            Ok(())
        } else {
            emu.crypto.close(handle);
            Err(NTE_BAD_HASH_STATE)
        }
    };
    return_bool(emu, result, 5);
}

const PROVIDER_TYPES: &[(u32, &str)] = &[(PROV_RSA_FULL, "RSA Full (Signature and Key Exchange)")];

pub fn CryptEnumProviderTypesA(emu: &mut Emu) {
    enumerate_providers(
        emu,
        "CryptEnumProviderTypesA",
        Encoding::Ansi,
        PROVIDER_TYPES,
    );
}

pub fn CryptEnumProviderTypesW(emu: &mut Emu) {
    enumerate_providers(
        emu,
        "CryptEnumProviderTypesW",
        Encoding::Wide,
        PROVIDER_TYPES,
    );
}

pub fn CryptEnumProvidersA(emu: &mut Emu) {
    enumerate_providers(emu, "CryptEnumProvidersA", Encoding::Ansi, CSP_PROVIDERS);
}

pub fn CryptEnumProvidersW(emu: &mut Emu) {
    enumerate_providers(emu, "CryptEnumProvidersW", Encoding::Wide, CSP_PROVIDERS);
}

pub fn CryptGetDefaultProviderA(emu: &mut Emu) {
    default_provider(emu, "CryptGetDefaultProviderA", Encoding::Ansi);
}

pub fn CryptGetDefaultProviderW(emu: &mut Emu) {
    default_provider(emu, "CryptGetDefaultProviderW", Encoding::Wide);
}

fn put_bytes(emu: &mut Emu, output: u64, size: u64, data: &[u8]) -> Result<(), u64> {
    if size == 0 || !emu.maps.validate_write_range(size, size_of::<u32>() as u64) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let capacity = emu.maps.read_dword(size).ok_or(ERROR_NOACCESS)? as usize;
    emu.maps.write_dword(size, data.len() as u32);
    if output != 0 {
        if capacity < data.len() {
            return Err(ERROR_MORE_DATA);
        }
        if !emu.maps.validate_write_range(output, data.len() as u64)
            || !emu.maps.write_bytes(output, data)
        {
            return Err(ERROR_NOACCESS);
        }
    }
    Ok(())
}

fn write_provider_name(
    emu: &mut Emu,
    encoding: Encoding,
    name: &str,
    output: u64,
    size: u64,
) -> Result<(), u64> {
    let name = name.encode_utf16().chain([0]).collect::<Vec<_>>();
    put_bytes(emu, output, size, &encoding.encode(&name))
}

fn enumerate_providers(emu: &mut Emu, api: &str, encoding: Encoding, entries: &[(u32, &str)]) {
    let call = WinApi(Stdcall);
    let index = api_try!(emu, call.arg_u32(emu, 0)) as usize;
    let reserved = api_try!(emu, call.arg(emu, 1));
    let flags = api_try!(emu, call.arg_u32(emu, 2));
    let kind_out = api_try!(emu, call.arg(emu, 3));
    let output = api_try!(emu, call.arg(emu, 4));
    let size = api_try!(emu, call.arg(emu, 5));
    trace::export(emu, call, "advapi32", api);

    let result = (|| {
        if reserved != 0 || flags != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let &(kind, name) = entries.get(index).ok_or(ERROR_NO_MORE_ITEMS)?;
        if kind_out == 0
            || !emu
                .maps
                .validate_write_range(kind_out, size_of::<u32>() as u64)
        {
            return Err(ERROR_INVALID_PARAMETER);
        }
        write_provider_name(emu, encoding, name, output, size)?;
        emu.maps.write_dword(kind_out, kind);
        Ok(())
    })();
    return_bool(emu, result, 6);
}

fn default_provider(emu: &mut Emu, api: &str, encoding: Encoding) {
    let call = WinApi(Stdcall);
    let [kind, reserved, flags, output, size] = api_try!(emu, call.args(emu));
    trace::export(emu, call, "advapi32", api);

    let result = if reserved != 0 {
        Err(ERROR_INVALID_PARAMETER)
    } else if kind as u32 != PROV_RSA_FULL {
        Err(NTE_PROV_TYPE_NOT_DEF)
    } else if !matches!(flags as u32, 0 | CRYPT_MACHINE_DEFAULT | CRYPT_USER_DEFAULT) {
        Err(NTE_BAD_FLAGS)
    } else {
        write_provider_name(emu, encoding, DEFAULT_CSP_NAME, output, size)
    };
    return_bool(emu, result, 5);
}

pub fn CryptGetProvParam(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let [provider, parameter, output, size, flags] = api_try!(emu, call.args(emu));
    trace::export(emu, call, "advapi32", "CryptGetProvParam");
    if !matches!(parameter as u32, PP_NAME | PP_PROVTYPE) || flags as u32 != 0 {
        policy::unsupported(emu, "advapi32", "CryptGetProvParam", emu.pc());
        return;
    }
    let result = if emu.crypto.provider(provider).is_none() {
        Err(ERROR_INVALID_HANDLE)
    } else if parameter as u32 == PP_PROVTYPE {
        put_bytes(emu, output, size, &PROV_RSA_FULL.to_le_bytes())
    } else {
        let mut bytes = emu.crypto.name(provider).as_bytes().to_vec();
        bytes.push(0);
        put_bytes(emu, output, size, &bytes)
    };
    return_bool(emu, result, 5);
}

fn copy_object(emu: &mut Emu, api: &str, is_hash: bool) {
    let call = WinApi(Stdcall);
    let [source, reserved, flags, output] = api_try!(emu, call.args(emu));
    trace::export(emu, call, "advapi32", api);
    let result = (|| {
        if reserved != 0 || flags as u32 != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !valid_object(emu, source, is_hash) {
            return Err(ERROR_INVALID_HANDLE);
        }
        if output == 0 || !memory::writable_pointer(emu, output) {
            return Err(ERROR_NOACCESS);
        }
        let copy = emu.crypto.open(emu.crypto.name(source).to_owned());
        if !emu.crypto.duplicate_object(source, copy, is_hash) {
            emu.crypto.close(copy);
            return Err(ERROR_INVALID_HANDLE);
        }
        memory::write_pointer(emu, output, copy);
        Ok(())
    })();
    return_bool(emu, result, 4);
}

pub fn CryptDuplicateHash(emu: &mut Emu) {
    copy_object(emu, "CryptDuplicateHash", true);
}

pub fn CryptDuplicateKey(emu: &mut Emu) {
    copy_object(emu, "CryptDuplicateKey", false);
}

const KEY_BLOB_VERSION: u8 = 2;
const PLAINTEXT_KEY_HEADER: usize = 12;

pub fn CryptImportKey(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let [provider, blob] = api_try!(emu, call.args(emu));
    let size = api_try!(emu, call.arg_u32(emu, 2)) as usize;
    let wrapping_key = api_try!(emu, call.arg(emu, 3));
    let flags = api_try!(emu, call.arg_u32(emu, 4));
    let output = api_try!(emu, call.arg(emu, 5));
    trace::export(emu, call, "advapi32", "CryptImportKey");
    let result = (|| {
        if emu.crypto.provider(provider).is_none() {
            return Err(ERROR_INVALID_HANDLE);
        }
        if output == 0 || !memory::writable_pointer(emu, output) {
            return Err(ERROR_NOACCESS);
        }
        if size < PLAINTEXT_KEY_HEADER {
            return Err(NTE_BAD_DATA);
        }
        let hdr = memory::read_array::<PLAINTEXT_KEY_HEADER>(emu, blob).ok_or(ERROR_NOACCESS)?;
        let algorithm = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if hdr[0] != PLAINTEXTKEYBLOB
            || algorithm != CALG_RC4
            || wrapping_key != 0
            || flags & !CRYPT_EXPORTABLE != 0
        {
            return Ok(None);
        }
        let key_size = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
        if hdr[1] != KEY_BLOB_VERSION
            || hdr[2..4] != [0, 0]
            || !(RC4_BASE_KEY_BYTES..=MAX_RC4_KEY_BYTES).contains(&key_size)
            || size - PLAINTEXT_KEY_HEADER != key_size
        {
            return Err(NTE_BAD_DATA);
        }
        let start = blob
            .checked_add(PLAINTEXT_KEY_HEADER as u64)
            .ok_or(ERROR_NOACCESS)?;
        let bytes = emu
            .maps
            .try_read_bytes(start, key_size)
            .ok_or(ERROR_NOACCESS)?
            .into_owned();
        let handle = emu.crypto.open("cryptkey:rc4");
        emu.crypto
            .create_key(handle, CALG_RC4, key_size as u32 * u8::BITS);
        emu.crypto.set_key_data(handle, &bytes);
        emu.crypto
            .set_exportable(handle, flags & CRYPT_EXPORTABLE != 0);
        memory::write_pointer(emu, output, handle);
        Ok(Some(()))
    })();
    match result {
        Ok(None) => {
            policy::unsupported(emu, "advapi32", "CryptImportKey", emu.pc());
        }
        other => return_bool(emu, other.map(|_| ()), 6),
    }
}

pub fn CryptExportKey(emu: &mut Emu) {
    let call = WinApi(Stdcall);
    let [source, wrapping_key, blob_type, flags, output, size] = api_try!(emu, call.args(emu));
    trace::export(emu, call, "advapi32", "CryptExportKey");
    if blob_type as u32 != u32::from(PLAINTEXTKEYBLOB) || wrapping_key != 0 || flags as u32 != 0 {
        policy::unsupported(emu, "advapi32", "CryptExportKey", emu.pc());
        return;
    }
    let result = (|| {
        if !is_csp_key(emu, source) {
            return Err(ERROR_INVALID_HANDLE);
        }
        if !emu.crypto.is_exportable(source) {
            return Err(NTE_BAD_KEY_STATE);
        }
        let material = emu.crypto.export_key(source).ok_or(NTE_BAD_KEY)?;
        let mut blob = Vec::with_capacity(PLAINTEXT_KEY_HEADER + material.len());
        blob.extend([PLAINTEXTKEYBLOB, KEY_BLOB_VERSION, 0, 0]);
        blob.extend(CALG_RC4.to_le_bytes());
        blob.extend((material.len() as u32).to_le_bytes());
        blob.extend(material);
        put_bytes(emu, output, size, &blob)
    })();
    return_bool(emu, result, 6);
}
