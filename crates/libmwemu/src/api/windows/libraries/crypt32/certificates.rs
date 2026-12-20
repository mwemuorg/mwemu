use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::memory::{pointer_size, read_array, read_guest_bytes, read_pointer};
use crate::winapi::common::strings;
use crate::windows::constants::crypto::{
    CERT_STORE_PROV_MEMORY, CERT_STORE_PROV_SYSTEM_A, CERT_STORE_PROV_SYSTEM_W,
};
use crate::windows::constants::errors::{
    CRYPT_E_NOT_FOUND, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER,
};
use crate::windows::time::guest_file_time;

struct Blob {
    address: u64,
    length: usize,
}

impl Blob {
    fn read(emu: &Emu, blob: u64) -> Option<Self> {
        let length = emu.maps.read_dword(blob)? as usize;
        let address = read_pointer(emu, blob.checked_add(pointer_size(emu))?)?;
        (length == 0
            || address != 0 && emu.maps.can_access_range(address, length, Permission::READ))
        .then_some(Self { address, length })
    }

    fn trim_sign(&mut self, emu: &Emu) -> Option<()> {
        while self.length > 1 {
            let end = self.address.checked_add(self.length as u64 - 2)?;
            let [next, high] = read_array(emu, end)?;
            let extension = if (next as i8) < 0 { u8::MAX } else { 0 };
            if extension != high {
                break;
            }
            self.length -= 1;
        }
        Some(())
    }
}

fn equal_blob(emu: &Emu, left: u64, right: u64, signed: bool) -> Option<bool> {
    let mut left = Blob::read(emu, left)?;
    let mut right = Blob::read(emu, right)?;
    if signed {
        left.trim_sign(emu)?;
        right.trim_sign(emu)?;
    }
    if left.length != right.length {
        return Some(false);
    }
    const CHUNK: usize = 4096;
    for pos in (0..left.length).step_by(CHUNK) {
        let size = (left.length - pos).min(CHUNK);
        if read_guest_bytes(emu, left.address + pos as u64, size)?
            != read_guest_bytes(emu, right.address + pos as u64, size)?
        {
            return Some(false);
        }
    }
    Some(true)
}

pub fn CertCompareIntegerBlob(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [left, right] = call.args(emu)?;
    let equal = equal_blob(emu, left, right, true).unwrap_or(false);
    log_api!(emu, "left={left:#x} right={right:#x} equal={equal}");
    Ok(ApiExit::Return(u64::from(equal)))
}

pub fn CertCompareCertificateName(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [encoding, left, right] = call.args(emu)?;
    let equal = equal_blob(emu, left, right, false).unwrap_or(false);
    log_api!(
        emu,
        "encoding={encoding:#x} left={left:#x} right={right:#x} equal={equal}"
    );
    Ok(ApiExit::Return(u64::from(equal)))
}

struct CertInfo {
    serial: u64,
    issuer: u64,
    not_before: u64,
}
impl CertInfo {
    fn at(emu: &Emu, address: u64) -> Option<Self> {
        let pointer = pointer_size(emu);
        let serial = address.checked_add(pointer)?;
        let algorithm = serial.checked_add(2 * pointer)?;
        let issuer = algorithm.checked_add(3 * pointer)?;
        Some(Self {
            serial,
            issuer,
            not_before: issuer.checked_add(2 * pointer)?,
        })
    }

    fn validity(&self, emu: &Emu) -> Option<(u64, u64)> {
        Some((
            u64::from_le_bytes(read_array(emu, self.not_before)?),
            u64::from_le_bytes(read_array(emu, self.not_before.checked_add(8)?)?),
        ))
    }
}

pub fn CertCompareCertificate(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [encoding, left, right] = call.args(emu)?;
    let equal = CertInfo::at(emu, left)
        .zip(CertInfo::at(emu, right))
        .is_some_and(|(a, b)| {
            equal_blob(emu, a.issuer, b.issuer, false) == Some(true)
                && equal_blob(emu, a.serial, b.serial, true) == Some(true)
        });
    log_api!(
        emu,
        "encoding={encoding:#x} left={left:#x} right={right:#x} equal={equal}"
    );
    Ok(ApiExit::Return(u64::from(equal)))
}

pub fn CertVerifyTimeValidity(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [time, certificate] = call.args(emu)?;
    let value = if time == 0 {
        Some(guest_file_time(emu))
    } else {
        read_array(emu, time).map(u64::from_le_bytes)
    };
    let period = CertInfo::at(emu, certificate).and_then(|info| info.validity(emu));
    let result = match value.zip(period) {
        Some((now, (start, _))) if now < start => -1_i32,
        Some((now, (_, end))) if now > end => 1,
        Some(_) => 0,
        None => 1,
    };
    log_api!(
        emu,
        "time={time:#x} certificate={certificate:#x} result={result}"
    );
    Ok(ApiExit::Return(u64::from(result as u32)))
}

pub fn CertVerifyValidityNesting(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [subject, issuer] = call.args(emu)?;
    let period = |address| CertInfo::at(emu, address).and_then(|info| info.validity(emu));
    let valid = period(subject).zip(period(issuer)).is_some_and(
        |((sub_begin, sub_end), (ca_begin, ca_end))| sub_begin >= ca_begin && sub_end <= ca_end,
    );
    log_api!(emu, "subject={subject:#x} issuer={issuer:#x} valid={valid}");
    Ok(ApiExit::Return(u64::from(valid)))
}

fn is_store(emu: &Emu, handle: u64) -> bool {
    let uri = emu.crypto.name(handle);
    uri == "cert_store" || uri == "CertOpenSystemStore" || uri.starts_with("cert_sys_store://")
}

pub fn CertCloseStore(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [store, flags] = call.args(emu)?;
    let ok = store == 0 || is_store(emu, store);
    if ok && store != 0 {
        emu.crypto.close(store);
    } else if !ok {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    }
    log_api!(emu, "store={store:#x} flags={flags:#x} closed={ok}");
    Ok(ApiExit::Return(u64::from(ok)))
}

pub fn CertEnumCertificatesInStore(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [store, previous] = call.args(emu)?;
    emu.set_last_error(if is_store(emu, store) {
        CRYPT_E_NOT_FOUND
    } else {
        ERROR_INVALID_HANDLE
    });
    log_api!(emu, "store={store:#x} previous={previous:#x}");
    Ok(ApiExit::Return(0))
}

fn system_store(emu: &mut Emu, name: u64, wide: bool) -> u64 {
    if let Some(name) = strings::read_text_checked(emu, name, wide).filter(|s| !s.is_empty()) {
        emu.crypto.open(format!("cert_sys_store://{name}"))
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    }
}

pub fn CertOpenStore(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [provider, encoding, crypt_provider, flags, parameter] = call.args(emu)?;
    log_api!(
        emu,
        "provider={provider:#x} encoding={encoding:#x} crypt_provider={crypt_provider:#x} flags={flags:#x} parameter={parameter:#x}"
    );
    let store = match provider {
        CERT_STORE_PROV_MEMORY if flags == 0 && crypt_provider == 0 => {
            emu.crypto.open("cert_store")
        }
        CERT_STORE_PROV_SYSTEM_A | CERT_STORE_PROV_SYSTEM_W if parameter == 0 => {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
        CERT_STORE_PROV_SYSTEM_A | CERT_STORE_PROV_SYSTEM_W
            if flags == CERT_SYSTEM_STORE_CURRENT_USER
                || flags == CERT_SYSTEM_STORE_LOCAL_MACHINE =>
        {
            system_store(emu, parameter, provider == CERT_STORE_PROV_SYSTEM_W)
        }
        _ => {
            return Ok(ApiExit::Unsupported);
        }
    };
    Ok(ApiExit::Return(store))
}
const CERT_SYSTEM_STORE_CURRENT_USER: u64 = 0x0001_0000;
const CERT_SYSTEM_STORE_LOCAL_MACHINE: u64 = 0x0002_0000;

pub(crate) fn open_system_store(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [provider, name] = call.args(emu)?;
    let store = system_store(emu, name, wide);
    log_api!(
        emu,
        "provider={provider:#x} system_store={name:#x} store={store:#x}"
    );
    Ok(ApiExit::Return(store))
}

pub fn CertFindCertificateInStore(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [store, encoding, flags, find_type, parameter, previous] = call.args(emu)?;
    log_api!(
        emu,
        "store={store:#x} encoding={encoding:#x} flags={flags:#x} find_type={find_type:#x} parameter={parameter:#x} previous={previous:#x}"
    );
    if previous != 0 {
        return Ok(ApiExit::Unsupported);
    }
    emu.set_last_error(if is_store(emu, store) {
        CRYPT_E_NOT_FOUND
    } else {
        ERROR_INVALID_HANDLE
    });
    Ok(ApiExit::Return(0))
}

pub fn CertFreeCertificateContext(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let context = call.arg(emu, 0)?;
    if context != 0 {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "context={context:#x}");
    Ok(ApiExit::Return(1))
}
