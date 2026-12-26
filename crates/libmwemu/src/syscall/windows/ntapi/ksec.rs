//! Synchronous device requests from the x64 Windows CNG libraries.

use byteorder::{ByteOrder, LE};

use crate::api::windows::common::memory::pointer_size;
use crate::api::windows::common::wait;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::*;

const CONFIG_HEADER: u32 = 0x1a2b_3c4d;
const REGISTER: u32 = 0x10500;
const UNREGISTER: u32 = 0x10501;
const RESOLVE_PROVIDERS: u32 = 0x20000;
const IOSB_SIZE: usize = 2 * size_of::<u64>();
const NULL_OFFSET: u64 = u64::MAX;

pub(super) fn random(emu: &mut Emu, output: u64, length: u32, iosb: u64) -> u64 {
    if !emu.maps.validate_write_range(iosb, 2 * pointer_size(emu))
        || !emu.fill_random(output, length as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    complete(emu, iosb, length as u64)
}

fn complete(emu: &mut Emu, iosb: u64, bytes: u64) -> u64 {
    let mut completion = [0; IOSB_SIZE];
    let width = pointer_size(emu) as usize;
    completion[width..2 * width].copy_from_slice(&bytes.to_le_bytes()[..width]);
    if !emu.maps.write_bytes(iosb, &completion[..2 * width]) {
        return STATUS_ACCESS_VIOLATION;
    }
    STATUS_SUCCESS
}

pub(super) fn configure(
    emu: &mut Emu,
    input: u64,
    size: u32,
    output: u64,
    capacity: u32,
    iosb: u64,
) -> u64 {
    const EVENT_OFFSET: usize = 96;
    const REGISTRATION_SIZE: usize = EVENT_OFFSET + size_of::<u64>();
    let size = size as usize;
    if size < size_of::<u64>() {
        return STATUS_INVALID_PARAMETER;
    }
    if !emu
        .maps
        .can_access_range(input, size_of::<u64>(), Permission::READ)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(header) = emu.maps.read_qword(input) else {
        return STATUS_ACCESS_VIOLATION;
    };
    if header as u32 != CONFIG_HEADER {
        return STATUS_INVALID_PARAMETER;
    }
    let op = (header >> u32::BITS) as u32;
    if !matches!(op, REGISTER | UNREGISTER | RESOLVE_PROVIDERS) {
        return STATUS_NOT_IMPLEMENTED;
    }
    if !emu.maps.validate_write_range(iosb, 2 * pointer_size(emu)) {
        return STATUS_ACCESS_VIOLATION;
    }
    if op == RESOLVE_PROVIDERS {
        let reply = match resolve_providers(emu, input, size) {
            Ok(reply) => reply,
            Err(status) => return status,
        };
        if (capacity as usize) < reply.len() {
            return STATUS_BUFFER_TOO_SMALL;
        }
        if !emu.maps.validate_write_range(output, reply.len() as u64)
            || !emu.maps.write_bytes(output, &reply)
        {
            return STATUS_ACCESS_VIOLATION;
        }
        complete(emu, iosb, reply.len() as u64)
    } else {
        // The last field is the event handle. Registration has no output payload.
        if size != REGISTRATION_SIZE {
            return STATUS_INVALID_PARAMETER;
        }
        if !emu.maps.can_access_range(input, size, Permission::READ) {
            return STATUS_ACCESS_VIOLATION;
        }
        let Some(event) = emu.maps.read_qword(input + EVENT_OFFSET as u64) else {
            return STATUS_ACCESS_VIOLATION;
        };
        let status = wait::configure_cng_notification(emu, event, op == REGISTER);
        if status != STATUS_SUCCESS {
            return status;
        }
        complete(emu, iosb, 0)
    }
}

fn resolve_providers(emu: &Emu, input: u64, size: usize) -> Result<Vec<u8>, u64> {
    const CONTEXT: usize = 8;
    const INTERFACE: usize = 16;
    const FUNCTION: usize = 24;
    const PROVIDER: usize = 32;
    const MODE: usize = 40;
    const FLAGS: usize = 44;
    const REQUEST_SIZE: usize = 48;
    const MAX_REQUEST: usize = 128;
    if size < REQUEST_SIZE {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if size > MAX_REQUEST {
        return Err(STATUS_NOT_IMPLEMENTED);
    }
    if !emu.maps.can_access_range(input, size, Permission::READ) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let data = emu
        .maps
        .try_read_bytes(input, size)
        .ok_or(STATUS_ACCESS_VIOLATION)?;
    if LE::read_u64(&data[CONTEXT..]) != NULL_OFFSET
        || LE::read_u64(&data[PROVIDER..]) != NULL_OFFSET
        || LE::read_u32(&data[MODE..]) != CRYPT_UM
        || LE::read_u32(&data[FLAGS..]) != CRYPT_ALL_PROVIDERS
    {
        return Err(STATUS_NOT_IMPLEMENTED);
    }
    let start =
        usize::try_from(LE::read_u64(&data[FUNCTION..])).map_err(|_| STATUS_INVALID_PARAMETER)?;
    if start < REQUEST_SIZE || !start.is_multiple_of(2) {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let (units, _) = data
        .get(start..)
        .ok_or(STATUS_INVALID_PARAMETER)?
        .as_chunks::<2>();
    let end = units
        .iter()
        .position(|u| *u == [0, 0])
        .ok_or(STATUS_INVALID_PARAMETER)?;
    let name = String::from_utf16(
        &units[..end]
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>(),
    )
    .map_err(|_| STATUS_INVALID_PARAMETER)?;
    let requested = LE::read_u32(&data[INTERFACE..]);
    let (algorithm, interface) = [
        ("MD5", BCRYPT_HASH_INTERFACE),
        ("SHA1", BCRYPT_HASH_INTERFACE),
        ("SHA256", BCRYPT_HASH_INTERFACE),
        ("AES", BCRYPT_CIPHER_INTERFACE),
    ]
    .into_iter()
    .find(|(id, interface)| {
        name.eq_ignore_ascii_case(id) && (requested == 0 || requested == *interface)
    })
    .ok_or(STATUS_NOT_IMPLEMENTED)?;
    Ok(provider_refs(algorithm, interface))
}

fn append_wide(output: &mut Vec<u8>, value: &str) -> u64 {
    let offset = output.len() as u64;
    output.extend(value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    output.resize(output.len().next_multiple_of(size_of::<u64>()), 0);
    offset
}

// The system AES registration includes a single CRYPT_PROPERTY_REF.
fn append_key_length_property(data: &mut Vec<u8>) -> u64 {
    const SLOT: usize = size_of::<u64>();
    const AES_DEFAULT_BITS: u32 = 128;
    let list = data.len();
    let property = list + SLOT;
    let size = property + SLOT;
    let value = size + SLOT;
    data.resize(value + SLOT, 0);
    let name = append_wide(data, "KeyLength");
    let payload = data.len();
    data.resize(payload + SLOT, 0);
    LE::write_u64(&mut data[list..], property as u64);
    LE::write_u64(&mut data[property..], name);
    LE::write_u32(&mut data[size..], size_of::<u32>() as u32);
    LE::write_u64(&mut data[value..], payload as u64);
    LE::write_u32(&mut data[payload..], AES_DEFAULT_BITS);
    list as u64
}

// CRYPT_PROVIDER_REFS, its pointer array and one CRYPT_PROVIDER_REF.
// bcrypt resolves offsets relative to the beginning of the response.
fn provider_refs(algorithm: &str, interface: u32) -> Vec<u8> {
    const LIST: usize = 16;
    const RECORD: usize = LIST + size_of::<u64>();
    const FUNCTION: usize = RECORD + 8;
    const PROVIDER: usize = RECORD + 16;
    const PROPERTY_COUNT: usize = RECORD + 24;
    const PROPERTIES: usize = RECORD + 32;
    const USER_IMAGE: usize = RECORD + 40;
    const KERNEL_IMAGE: usize = RECORD + 48;
    const IMAGE_REF_SIZE: usize = 16;
    const CRYPT_MIN_DEPENDENCIES: u32 = 1;
    let mut data = vec![0; RECORD + 56];
    let function = append_wide(&mut data, algorithm);
    let provider = append_wide(&mut data, MS_PRIMITIVE_PROVIDER);
    if interface == BCRYPT_CIPHER_INTERFACE {
        LE::write_u32(&mut data[PROPERTY_COUNT..], 1);
        let properties = append_key_length_property(&mut data);
        LE::write_u64(&mut data[PROPERTIES..], properties);
    } else {
        LE::write_u64(&mut data[PROPERTIES..], NULL_OFFSET);
    }
    let image = data.len();
    data.resize(image + IMAGE_REF_SIZE, 0);
    let path = append_wide(&mut data, "bcryptprimitives.dll");
    LE::write_u32(&mut data, 1);
    LE::write_u64(&mut data[8..], LIST as u64);
    LE::write_u64(&mut data[LIST..], RECORD as u64);
    LE::write_u32(&mut data[RECORD..], interface);
    LE::write_u64(&mut data[FUNCTION..], function);
    LE::write_u64(&mut data[PROVIDER..], provider);
    LE::write_u64(&mut data[USER_IMAGE..], image as u64);
    LE::write_u64(&mut data[KERNEL_IMAGE..], NULL_OFFSET);
    LE::write_u64(&mut data[image..], path);
    LE::write_u32(&mut data[image + 8..], CRYPT_MIN_DEPENDENCIES);
    data
}
