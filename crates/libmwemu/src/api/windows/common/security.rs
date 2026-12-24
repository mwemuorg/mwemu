use std::fmt::Write;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::dispatch_api;
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::security_descriptor::{
    DescriptorAction, Field, membership_sid, security_descriptor_operation,
};
use crate::winapi::common::{buffers, heap, memory, process, trace};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::process::{
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
};
use crate::windows::constants::security::*;
use crate::windows::structures::{Peb, Peb64};

pub(crate) mod access_mask;
pub(crate) mod acl;

const SID_REVISION: u8 = 1;
const SID_MAX_SUB_AUTHORITIES: u8 = 15;
pub(super) const SID_HEADER_SIZE: usize = 8;
const PROCESS_USER_SUBAUTHORITIES: [u32; 5] = [21, 1234567890, 1234567890, 1234567890, 1001];
const NT_AUTHORITY: u8 = 5;

pub(crate) fn process_user_sid() -> Vec<u8> {
    let mut sid = vec![
        SID_REVISION,
        PROCESS_USER_SUBAUTHORITIES.len() as u8,
        0,
        0,
        0,
        0,
        0,
        NT_AUTHORITY,
    ];
    sid.extend(
        PROCESS_USER_SUBAUTHORITIES
            .iter()
            .flat_map(|value| value.to_le_bytes()),
    );
    sid
}

pub(crate) fn read_sid(emu: &Emu, address: u64) -> Option<Vec<u8>> {
    let header: [u8; SID_HEADER_SIZE] = memory::read_array(emu, address)?;
    if header[0] != SID_REVISION || header[1] > SID_MAX_SUB_AUTHORITIES {
        return None;
    }
    let length = sid_size(header[1]);
    (0..length)
        .map(|offset| emu.maps.read_byte(address.checked_add(offset as u64)?))
        .collect()
}

pub(crate) fn sid_string(sid: &[u8]) -> String {
    let authority = sid[2..SID_HEADER_SIZE]
        .iter()
        .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
    let mut text = if authority > u32::MAX as u64 {
        format!("S-1-0x{authority:012x}")
    } else {
        format!("S-1-{authority}")
    };
    for sub in sid[SID_HEADER_SIZE..].as_chunks::<4>().0 {
        let _ = write!(
            text,
            "-{}",
            u32::from_le_bytes([sub[0], sub[1], sub[2], sub[3]])
        );
    }
    text
}

pub(crate) fn convert_sid_to_string(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let result = (|| {
        if output == 0 || !memory::writable_pointer(emu, output) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let text = sid_string(&read_sid(emu, address).ok_or(ERROR_INVALID_SID)?);
        let bytes: Vec<u8> = if wide {
            text.encode_utf16()
                .chain(Some(0))
                .flat_map(u16::to_le_bytes)
                .collect()
        } else {
            text.bytes().chain(Some(0)).collect()
        };
        let buffer =
            heap::allocate(emu, 0, bytes.len() as u64, 0).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        if !emu.maps.write_bytes(buffer, &bytes) || !memory::write_pointer(emu, output, buffer) {
            heap::heap_free(emu, 0, buffer);
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(emu, "sid=0x{:x}", address);
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

pub(crate) fn native_open_process_token(emu: &mut Emu, call: WindowsAbi) {
    dispatch_api!(emu, NtApi::NtOpenProcessToken.layout(call) => open_process_token(true));
}

pub(crate) fn open_process_token(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let [process_handle, rights, output] = call.args(emu)?;
    log_api!(
        emu,
        "process={process_handle:#x} desired_access={rights:#x} token_handle={output:#x}"
    );
    let status = if !memory::writable_pointer(emu, output) {
        STATUS_ACCESS_VIOLATION
    } else if !process::query_current_process(emu, process_handle) {
        if emu.handle_management.contains_handle(process_handle) {
            STATUS_OBJECT_TYPE_MISMATCH
        } else {
            STATUS_INVALID_HANDLE
        }
    } else if emu
        .handle_management
        .process_access(process_handle)
        .is_some_and(|a| {
            a & (PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_QUERY_INFORMATION
                | GENERIC_READ
                | GENERIC_ALL
                | MAXIMUM_ALLOWED)
                == 0
        })
    {
        STATUS_ACCESS_DENIED
    } else {
        let token = emu.handle_management.open_process_token(rights as u32);
        memory::write_pointer(emu, output, u64::from(token));
        STATUS_SUCCESS
    };
    if native {
        Ok(ApiExit::Return(status))
    } else {
        if status != STATUS_SUCCESS {
            emu.set_last_error(match status {
                STATUS_ACCESS_DENIED => ERROR_ACCESS_DENIED,
                STATUS_ACCESS_VIOLATION => ERROR_NOACCESS,
                _ => ERROR_INVALID_HANDLE,
            });
        }
        Ok(ApiExit::Return(u64::from(status == STATUS_SUCCESS)))
    }
}

fn token_rights(emu: &Emu, handle: u64) -> Option<u32> {
    let pseudo = if memory::pointer_size(emu) == 8 {
        handle as i64
    } else {
        handle as u32 as i32 as i64
    };
    if pseudo == CURRENT_PROCESS_TOKEN as i64 || pseudo == CURRENT_THREAD_EFFECTIVE_TOKEN as i64 {
        Some(TOKEN_QUERY)
    } else {
        emu.handle_management.process_token_rights(handle)
    }
}

pub(crate) fn desktop_policy(emu: &mut Emu, call: WindowsAbi, value: u32) -> ApiResult {
    let [token, output] = call.args(emu)?;
    let status = match token_rights(emu, token) {
        None => ERROR_INVALID_HANDLE,
        Some(mask) if mask & (TOKEN_QUERY | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 => {
            ERROR_ACCESS_DENIED
        }
        Some(_) if output == 0 => ERROR_INVALID_PARAMETER,
        Some(_) if !emu.maps.write_dword(output, value) => ERROR_NOACCESS,
        Some(_) => ERROR_SUCCESS,
    };
    log_api!(emu, "token={token:#x} policy={output:#x} => {status}");
    Ok(ApiExit::Return(status))
}

pub fn AdjustTokenPrivileges(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [token, disable_all, new_state, length, previous, returned] = call.args(emu)?;
    let error = match token_rights(emu, token) {
        None => ERROR_INVALID_HANDLE,
        Some(rights)
            if rights
                & (TOKEN_ADJUST_PRIVILEGES | GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED)
                == 0
                || (previous != 0
                    && rights & (TOKEN_QUERY | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED)
                        == 0) =>
        {
            ERROR_ACCESS_DENIED
        }
        Some(_) if disable_all as u32 != 0 => {
            return Ok(ApiExit::Unsupported);
        }
        Some(_) => match emu.maps.read_dword(new_state) {
            None if new_state == 0 => ERROR_INVALID_PARAMETER,
            None => ERROR_NOACCESS,
            Some(0) => empty_previous_privileges(emu, previous, length as u32, returned),
            Some(_) => {
                return Ok(ApiExit::Unsupported);
            }
        },
    };
    trace::export(emu, call);
    emu.set_last_error(error);
    Ok(ApiExit::Return(u64::from(error == ERROR_SUCCESS)))
}

fn empty_previous_privileges(emu: &mut Emu, previous: u64, length: u32, returned: u64) -> u64 {
    // Windows uses sizeof(TOKEN_PRIVILEGES), including one LUID_AND_ATTRIBUTES slot, for an empty result.
    const TOKEN_PRIVILEGES_SIZE: usize = size_of::<[u32; 4]>();
    if previous == 0 {
        return ERROR_SUCCESS;
    }
    if returned == 0
        || !emu
            .maps
            .validate_write_range(returned, size_of::<u32>() as u64)
    {
        return ERROR_NOACCESS;
    }
    if length < TOKEN_PRIVILEGES_SIZE as u32 {
        emu.maps.write_dword(returned, TOKEN_PRIVILEGES_SIZE as u32);
        return ERROR_INSUFFICIENT_BUFFER;
    }
    if !emu
        .maps
        .validate_write_range(previous, TOKEN_PRIVILEGES_SIZE as u64)
        || !emu.maps.write_bytes(previous, &[0; TOKEN_PRIVILEGES_SIZE])
    {
        return ERROR_NOACCESS;
    }
    emu.maps.write_dword(returned, TOKEN_PRIVILEGES_SIZE as u32);
    ERROR_SUCCESS
}

fn supported_token_information(class: u32) -> bool {
    matches!(
        class,
        TOKEN_USER
            | TOKEN_STATISTICS
            | TOKEN_SESSION_ID
            | TOKEN_ELEVATION
            | TOKEN_UI_ACCESS
            | TOKEN_IS_APP_CONTAINER
            | TOKEN_PRIVATE_NAME_SPACE
    )
}

pub(crate) fn GetTokenInformation(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let class = call.arg_u32(emu, 1)?;
    let output = call.arg(emu, 2)?;
    let size = call.arg_u32(emu, 3)?;
    let returned = call.arg(emu, 4)?;
    if !supported_token_information(class) {
        return Ok(ApiExit::Unsupported);
    }
    let status = query_token(emu, handle, class, output, size, returned);
    log_api!(emu, "token={handle:#x} class={class}");
    if status != STATUS_SUCCESS {
        let error = match status {
            STATUS_INVALID_HANDLE => ERROR_INVALID_HANDLE,
            STATUS_ACCESS_DENIED => ERROR_ACCESS_DENIED,
            STATUS_INFO_LENGTH_MISMATCH => ERROR_BAD_LENGTH,
            STATUS_BUFFER_TOO_SMALL => ERROR_INSUFFICIENT_BUFFER,
            _ => ERROR_NOACCESS,
        };
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(status == STATUS_SUCCESS)))
}

pub(crate) fn native_query_token(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, class, output, size, returned] = call.args(emu)?;
    if !supported_token_information(class as u32) {
        return Ok(ApiExit::Unsupported);
    }
    let status = query_token(emu, handle, class as u32, output, size as u32, returned);
    log_api!(
        emu,
        "token={handle:#x} class={} => {status:#x}",
        class as u32
    );
    Ok(ApiExit::Return(status))
}

fn query_token(
    emu: &mut Emu,
    handle: u64,
    class: u32,
    output: u64,
    size: u32,
    returned: u64,
) -> u64 {
    if size != 0 && !output.is_multiple_of(align_of::<u32>() as u64) {
        return STATUS_DATATYPE_MISALIGNMENT;
    }
    if !emu.maps.validate_write_range(output, size as u64)
        || !emu
            .maps
            .validate_write_range(returned, size_of::<u32>() as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(mask) = token_rights(emu, handle) else {
        return STATUS_INVALID_HANDLE;
    };
    if mask & (TOKEN_QUERY | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
        return STATUS_ACCESS_DENIED;
    }
    let width = memory::pointer_size(emu) as usize;
    // All handles refer to the same primary token in this model.
    const MODEL_TOKEN_ID: u64 = 0x1000;
    const MODEL_LOGON_ID: u64 = 0x1001;
    const PRIMARY_TOKEN: u32 = 1;
    let mut bytes = if class == TOKEN_SESSION_ID {
        let offset = if width == 8 {
            Peb64::SESSION_ID_OFFSET
        } else {
            Peb::SESSION_ID_OFFSET
        };
        let Some(session) = emu
            .maps
            .get_map_by_name("peb")
            .and_then(|peb| emu.maps.read_dword(peb.get_base() + offset))
        else {
            return STATUS_ACCESS_VIOLATION;
        };
        session.to_le_bytes().to_vec()
    } else if matches!(
        class,
        TOKEN_ELEVATION | TOKEN_UI_ACCESS | TOKEN_IS_APP_CONTAINER | TOKEN_PRIVATE_NAME_SPACE
    ) {
        // A standard desktop user's token has none of these flags.
        0u32.to_le_bytes().to_vec()
    } else if class == TOKEN_STATISTICS {
        let mut stats = vec![0; 56];
        stats[..8].copy_from_slice(&MODEL_TOKEN_ID.to_le_bytes());
        stats[8..16].copy_from_slice(&MODEL_LOGON_ID.to_le_bytes());
        stats[16..24].copy_from_slice(&i64::MAX.to_le_bytes());
        stats[24..28].copy_from_slice(&PRIMARY_TOKEN.to_le_bytes());
        stats[48..56].copy_from_slice(&MODEL_TOKEN_ID.to_le_bytes());
        stats
    } else {
        let mut user = vec![0; 2 * width];
        user.extend(process_user_sid());
        user
    };
    let required = bytes.len() as u32;
    if !emu.maps.write_dword(returned, required) {
        return STATUS_ACCESS_VIOLATION;
    }
    if class == TOKEN_ELEVATION && size != required {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if size < required {
        return STATUS_BUFFER_TOO_SMALL;
    }
    if class == TOKEN_USER {
        bytes[..width].copy_from_slice(&(output + 2 * width as u64).to_le_bytes()[..width]);
    }
    if emu.maps.write_bytes(output, &bytes) {
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    }
}

fn desktop_token_membership(sid: &[u8]) -> Option<bool> {
    if sid == process_user_sid()
        || [WIN_WORLD_SID, WIN_LOCAL_SID]
            .into_iter()
            .filter_map(well_known_sid)
            .any(|group| group == sid)
    {
        return Some(true);
    }
    // The modeled desktop user belongs to BUILTIN\Users. Other domains may require token groups we do not model.
    let builtin = well_known_sid(WIN_BUILTIN_DOMAIN_SID)?;
    // The subauthority count differs between a domain SID and a member SID.
    let authority_and_domain = &builtin[2..];
    sid.get(2..)
        .is_some_and(|suffix| suffix.starts_with(authority_and_domain))
        .then(|| well_known_sid(WIN_BUILTIN_USERS_SID).is_some_and(|group| group == sid))
}

pub(crate) fn desktop_admin() -> Option<bool> {
    well_known_sid(WIN_BUILTIN_ADMINISTRATORS_SID).and_then(|sid| desktop_token_membership(&sid))
}

pub(crate) fn is_user_an_admin(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let Some(member) = desktop_admin() else {
        return Ok(ApiExit::Unsupported);
    };
    log_api!(emu, "member={member}");
    Ok(ApiExit::Return(member.into()))
}

pub(crate) fn check_token_membership(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [token, address, output] = call.args(emu)?;
    log_api!(
        emu,
        "token={token:#x} sid={address:#x} is_member={output:#x}"
    );
    // Only the effective desktop token has a modeled group list.
    if token != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let Some(sid) = read_sid(emu, address) else {
        emu.set_last_error(ERROR_INVALID_SID);
        return Ok(ApiExit::Return(0));
    };
    let Some(member) = desktop_token_membership(&sid) else {
        return Ok(ApiExit::Unsupported);
    };
    if !emu.maps.write_dword(output, member.into()) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn native_access_check(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const MEMBERSHIP_ACCESS: u32 = 1;
    const PRIVILEGE_SET_SIZE: u32 = 20; // sizeof(PRIVILEGE_SET), including one LUID_AND_ATTRIBUTES.
    let [sd, token, desired, mapping] = call.args(emu)?;
    let pseudo = if memory::pointer_size(emu) == 8 {
        token as i64
    } else {
        token as u32 as i32 as i64
    };
    if ![
        CURRENT_PROCESS_TOKEN as i64,
        CURRENT_THREAD_EFFECTIVE_TOKEN as i64,
    ]
    .contains(&pseudo)
        || desired as u32 != MEMBERSHIP_ACCESS
    {
        return Ok(ApiExit::Unsupported);
    }
    let [_, _, _, _, privileges, length, granted, access_status] = call.args(emu)?;
    let status = match membership_sid(emu, sd, MEMBERSHIP_ACCESS)
        .map(|sid| sid.and_then(|sid| desktop_token_membership(&sid)))
    {
        Ok(Some(member)) => {
            let Some(capacity) = emu.maps.read_dword(length) else {
                return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
            };
            if memory::read_array::<16>(emu, mapping).is_none()
                || !emu.maps.validate_write_range(length, 4)
                || !emu.maps.validate_write_range(granted, 4)
                || !emu.maps.validate_write_range(access_status, 4)
            {
                STATUS_ACCESS_VIOLATION
            } else if capacity < PRIVILEGE_SET_SIZE {
                emu.maps.write_dword(length, PRIVILEGE_SET_SIZE);
                STATUS_BUFFER_TOO_SMALL
            } else if !emu
                .maps
                .validate_write_range(privileges, PRIVILEGE_SET_SIZE as u64)
            {
                STATUS_ACCESS_VIOLATION
            } else {
                emu.maps.write_qword(privileges, 0); // No privileges were used.
                emu.maps
                    .write_dword(granted, if member { MEMBERSHIP_ACCESS } else { 0 });
                emu.maps.write_dword(
                    access_status,
                    if member {
                        STATUS_SUCCESS
                    } else {
                        STATUS_ACCESS_DENIED
                    } as u32,
                );
                STATUS_SUCCESS
            }
        }
        Ok(None) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(status) => status,
    };
    log_api!(
        emu,
        "token={token:#x} descriptor={sd:#x} desired_access={desired:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

fn sid_size(count: u8) -> usize {
    SID_HEADER_SIZE + usize::from(count) * size_of::<u32>()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidOperation {
    Validate,
    Length,
    RequiredLength,
    Authority,
    Count,
    SubAuthority,
    Equal,
    EqualPrefix,
    Copy,
    Initialize,
}

fn sid_operation(emu: &mut Emu, call: WindowsAbi, operation: SidOperation) -> ApiResult {
    let first = call.arg(emu, 0)?;
    let result = match operation {
        SidOperation::Validate => Ok(u64::from(read_sid(emu, first).is_some())),
        SidOperation::Length => Ok(read_sid(emu, first).map_or(0, |v| v.len() as u64)),
        SidOperation::RequiredLength => Ok(sid_size(first as u8) as u64),
        SidOperation::Authority => Ok(first.wrapping_add(2)),
        SidOperation::Count => Ok(first.wrapping_add(1)),
        SidOperation::SubAuthority => {
            let index = call.arg_u32(emu, 1)?;
            Ok(first
                .wrapping_add(SID_HEADER_SIZE as u64)
                .wrapping_add(u64::from(index) * size_of::<u32>() as u64))
        }
        SidOperation::Equal | SidOperation::EqualPrefix => {
            let second = call.arg(emu, 1)?;
            let equal =
                read_sid(emu, first)
                    .zip(read_sid(emu, second))
                    .is_some_and(|(left, right)| {
                        if operation == SidOperation::Equal {
                            left == right
                        } else {
                            left.len() == right.len()
                                && left.len() > SID_HEADER_SIZE
                                && left[..left.len() - 4] == right[..right.len() - 4]
                        }
                    });
            Ok(u64::from(equal))
        }
        SidOperation::Copy => {
            let dest = call.arg(emu, 1)?;
            let src = call.arg(emu, 2)?;

            read_sid(emu, src).ok_or(ERROR_INVALID_SID).and_then(|sid| {
                if u64::from(first as u32) < sid.len() as u64 {
                    return Err(ERROR_INSUFFICIENT_BUFFER);
                }
                if dest == 0
                    || !emu.maps.validate_write_range(dest, sid.len() as u64)
                    || !emu.maps.write_bytes(dest, &sid)
                {
                    return Err(ERROR_NOACCESS);
                }
                Ok(1)
            })
        }
        SidOperation::Initialize => {
            let authority = call.arg(emu, 1)?;
            let count = call.arg_u8(emu, 2)?;

            (|| {
                if count > SID_MAX_SUB_AUTHORITIES {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                let auth = memory::read_array::<6>(emu, authority).ok_or(ERROR_NOACCESS)?;
                let mut sid = vec![0; sid_size(count)];
                sid[0] = SID_REVISION;
                sid[1] = count;
                sid[2..SID_HEADER_SIZE].copy_from_slice(&auth);
                if first == 0
                    || !emu.maps.validate_write_range(first, sid.len() as u64)
                    || !emu.maps.write_bytes(first, &sid)
                {
                    return Err(ERROR_NOACCESS);
                }
                Ok(1)
            })()
        }
    };
    let value = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    log_api!(emu, "=> {value:#x}");
    Ok(ApiExit::Return(value))
}

pub(crate) fn sid_storage(emu: &mut Emu, call: WindowsAbi, free: bool) -> ApiResult {
    if free {
        let sid = call.arg(emu, 0)?;
        let freed = buffers::free(emu, sid, BufferKind::Sid);
        if !freed {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
        }
        log_api!(emu, "sid={sid:#x}");
        return Ok(ApiExit::Return(if freed { 0 } else { sid }));
    }
    let authority = call.arg(emu, 0)?;
    let count = call.arg_u8(emu, 1)?;
    let mut subs = [0u32; 8];
    for (i, sub) in subs.iter_mut().enumerate().take(usize::from(count)) {
        *sub = call.arg_u32(emu, i + 2)?;
    }
    let output = call.arg(emu, 10)?;
    let result = (|| {
        if usize::from(count) > subs.len() {
            return Err(ERROR_INVALID_SID);
        }
        let authority = memory::read_array::<6>(emu, authority).ok_or(ERROR_NOACCESS)?;
        if !memory::writable_pointer(emu, output) {
            return Err(ERROR_NOACCESS);
        }
        let mut bytes = vec![SID_REVISION, count];
        bytes.extend(authority);
        for sub in &subs[..usize::from(count)] {
            bytes.extend(sub.to_le_bytes());
        }
        let ptr = buffers::allocate(emu, bytes.len() as u64, 4, 0, BufferKind::Sid)
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        if !emu.maps.write_bytes(ptr, &bytes) || !memory::write_pointer(emu, output, ptr) {
            buffers::free(emu, ptr, BufferKind::Sid);
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(emu, "subauthorities={count}");
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

fn well_known_sid(kind: u32) -> Option<Vec<u8>> {
    let (authority, subs): (u8, &[u32]) = match kind {
        WIN_NULL_SID => (0, &[0]),
        WIN_WORLD_SID => (1, &[0]),
        WIN_LOCAL_SID => (2, &[0]),
        WIN_LOCAL_SYSTEM_SID => (NT_AUTHORITY, &[18]),
        WIN_LOCAL_SERVICE_SID => (NT_AUTHORITY, &[19]),
        WIN_NETWORK_SERVICE_SID => (NT_AUTHORITY, &[20]),
        WIN_BUILTIN_DOMAIN_SID => (NT_AUTHORITY, &[SECURITY_BUILTIN_DOMAIN_RID]),
        WIN_BUILTIN_ADMINISTRATORS_SID => (
            NT_AUTHORITY,
            &[SECURITY_BUILTIN_DOMAIN_RID, DOMAIN_ALIAS_RID_ADMINS],
        ),
        WIN_BUILTIN_USERS_SID => (
            NT_AUTHORITY,
            &[SECURITY_BUILTIN_DOMAIN_RID, DOMAIN_ALIAS_RID_USERS],
        ),
        WIN_BUILTIN_GUESTS_SID => (
            NT_AUTHORITY,
            &[SECURITY_BUILTIN_DOMAIN_RID, DOMAIN_ALIAS_RID_GUESTS],
        ),
        _ => return None,
    };
    let mut bytes = vec![SID_REVISION, subs.len() as u8, 0, 0, 0, 0, 0, authority];
    for sub in subs {
        bytes.extend(sub.to_le_bytes());
    }
    Some(bytes)
}

fn well_known_sid_operation(emu: &mut Emu, call: WindowsAbi, create: bool) -> ApiResult {
    let kind = call.arg_u32(emu, usize::from(!create))?;
    let Some(sid) = well_known_sid(kind) else {
        return Ok(ApiExit::Unsupported);
    };
    let result = if create {
        let dest = call.arg(emu, 2)?;
        let size = call.arg(emu, 3)?;
        (|| {
            let capacity = emu.maps.read_dword(size).ok_or(ERROR_NOACCESS)?;
            if !emu.maps.validate_write_range(size, 4) {
                return Err(ERROR_NOACCESS);
            }
            emu.maps.write_dword(size, sid.len() as u32);
            if dest == 0 || (capacity as usize) < sid.len() {
                return Err(ERROR_INSUFFICIENT_BUFFER);
            }
            if !emu.maps.validate_write_range(dest, sid.len() as u64)
                || !emu.maps.write_bytes(dest, &sid)
            {
                return Err(ERROR_NOACCESS);
            }
            Ok(1)
        })()
    } else {
        let address = call.arg(emu, 0)?;
        Ok(u64::from(read_sid(emu, address).as_ref() == Some(&sid)))
    };
    let value = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    log_api!(emu, "kind={kind}");
    Ok(ApiExit::Return(value))
}

pub(crate) fn allocate_luid(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let next = emu.last_luid.checked_add(1);
    let ok = next.is_some_and(|id| {
        ptr != 0 && emu.maps.validate_write_range(ptr, 8) && emu.maps.write_qword(ptr, id)
    });
    if ok {
        emu.last_luid += 1;
    } else {
        emu.set_last_error(if next.is_none() {
            ERROR_NOT_ENOUGH_MEMORY
        } else {
            ERROR_NOACCESS
        });
    }
    log_api!(emu, "output={ptr:#x}");
    Ok(ApiExit::Return(u64::from(ok)))
}

fn parse_sid(text: &str) -> Option<Vec<u8>> {
    let mut pieces = text.split('-');
    if !pieces.next()?.eq_ignore_ascii_case("S") || pieces.next()? != "1" {
        return None;
    }
    let authority = pieces.next()?;
    let authority = if let Some(hex) = authority
        .strip_prefix("0x")
        .or_else(|| authority.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        authority.parse::<u64>().ok()?
    };
    let authority = authority.to_be_bytes();
    if authority[..2] != [0, 0] {
        return None;
    }
    let mut bytes = vec![SID_REVISION, 0];
    bytes.extend_from_slice(&authority[2..]);
    for part in pieces {
        if bytes[1] == SID_MAX_SUB_AUTHORITIES {
            return None;
        }
        let sub = part.parse::<u32>().ok()?;
        bytes.extend_from_slice(&sub.to_le_bytes());
        bytes[1] += 1;
    }
    Some(bytes)
}

pub(crate) fn convert_string_to_sid(
    emu: &mut Emu,
    call: WindowsAbi,
    encoding: Encoding,
) -> ApiResult {
    let [input, output] = call.args(emu)?;
    trace::export(emu, call);
    let result = (|| {
        if input == 0 || output == 0 || !memory::writable_pointer(emu, output) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let text = String::from_utf16_lossy(&encoding.read(emu, input)?);
        let sid = match text.as_str() {
            "WD" => well_known_sid(WIN_WORLD_SID),
            "SY" => well_known_sid(WIN_LOCAL_SYSTEM_SID),
            "LS" => well_known_sid(WIN_LOCAL_SERVICE_SID),
            "NS" => well_known_sid(WIN_NETWORK_SERVICE_SID),
            "BA" => well_known_sid(WIN_BUILTIN_ADMINISTRATORS_SID),
            "BU" => well_known_sid(WIN_BUILTIN_USERS_SID),
            "BG" => well_known_sid(WIN_BUILTIN_GUESTS_SID),
            _ => parse_sid(&text),
        }
        .ok_or(ERROR_INVALID_SID)?;
        let buffer = heap::allocate(emu, 0, sid.len() as u64, 0).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        if !emu.maps.write_bytes(buffer, &sid) || !memory::write_pointer(emu, output, buffer) {
            heap::heap_free(emu, 0, buffer);
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

windows_exports! {
    Advapi32, EXPORTS, {
        AllocateLocallyUniqueId => allocate_luid(),
        IsValidSid => sid_operation(SidOperation::Validate),
        GetLengthSid => sid_operation(SidOperation::Length),
        GetSidLengthRequired => sid_operation(SidOperation::RequiredLength),
        GetSidIdentifierAuthority => sid_operation(SidOperation::Authority),
        GetSidSubAuthorityCount => sid_operation(SidOperation::Count),
        GetSidSubAuthority => sid_operation(SidOperation::SubAuthority),
        EqualSid => sid_operation(SidOperation::Equal),
        EqualPrefixSid => sid_operation(SidOperation::EqualPrefix),
        CopySid => sid_operation(SidOperation::Copy),
        InitializeSid => sid_operation(SidOperation::Initialize),
        AllocateAndInitializeSid => sid_storage(false),
        FreeSid => sid_storage(true),
        CreateWellKnownSid => well_known_sid_operation(true),
        IsWellKnownSid => well_known_sid_operation(false),
        AddAccessAllowedAce => acl::append_access_ace(false, false),
        AddAccessDeniedAce => acl::append_access_ace(true, false),
        GetSecurityDescriptorLength => security_descriptor_operation(DescriptorAction::Length),
        InitializeSecurityDescriptor => security_descriptor_operation(DescriptorAction::Initialize),
        GetSecurityDescriptorControl => security_descriptor_operation(DescriptorAction::Control),
        GetSecurityDescriptorGroup => security_descriptor_operation(DescriptorAction::Get(Field::Group)),
        GetSecurityDescriptorOwner => security_descriptor_operation(DescriptorAction::Get(Field::Owner)),
        GetSecurityDescriptorSacl => security_descriptor_operation(DescriptorAction::Get(Field::Sacl)),
        GetSecurityDescriptorDacl => security_descriptor_operation(DescriptorAction::Get(Field::Dacl)),
        SetSecurityDescriptorGroup => security_descriptor_operation(DescriptorAction::Set(Field::Group)),
        SetSecurityDescriptorOwner => security_descriptor_operation(DescriptorAction::Set(Field::Owner)),
        SetSecurityDescriptorSacl => security_descriptor_operation(DescriptorAction::Set(Field::Sacl)),
        SetSecurityDescriptorDacl => security_descriptor_operation(DescriptorAction::Set(Field::Dacl)),
    }
}
