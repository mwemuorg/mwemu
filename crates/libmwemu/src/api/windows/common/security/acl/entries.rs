use std::mem::offset_of;

use super::{ACCESS_ACE_HEADER, ACL_HEADER, Acl, MAX_ACL_SIZE, access_ace};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::heap::{heap_allocate, heap_free};
use crate::winapi::common::memory::{read_array, read_pointer, writable_pointer, write_pointer};
use crate::winapi::common::security::read_sid;
use crate::windows::constants::errors::*;
use crate::windows::constants::security::*;

// Only used for layout. P is the guest pointer width, including TRUSTEE alignment.
#[repr(C)]
struct ExplicitAccess<P> {
    permissions: u32,
    mode: u32,
    inheritance: u32,
    multiple: P,
    operation: u32,
    form: u32,
    kind: u32,
    name: P,
}

struct Access {
    mode: u32,
    flags: u8,
    mask: u32,
    sid: Vec<u8>,
}

impl Access {
    fn read<P>(emu: &Emu, base: u64) -> Result<Self, u64> {
        let dword = |offset: usize| {
            read_array(emu, base + offset as u64)
                .map(u32::from_le_bytes)
                .ok_or(ERROR_INVALID_PARAMETER)
        };
        let pointer =
            |offset: usize| read_pointer(emu, base + offset as u64).ok_or(ERROR_INVALID_PARAMETER);
        if pointer(offset_of!(ExplicitAccess<P>, multiple))? != 0
            || dword(offset_of!(ExplicitAccess<P>, operation))? != 0
            || dword(offset_of!(ExplicitAccess<P>, form))? != TRUSTEE_IS_SID
        {
            return Err(ERROR_NOT_SUPPORTED);
        }
        let mode = dword(offset_of!(ExplicitAccess<P>, mode))?;
        if !matches!(
            mode,
            GRANT_ACCESS | SET_ACCESS | DENY_ACCESS | REVOKE_ACCESS
        ) {
            return Err(ERROR_NOT_SUPPORTED);
        }
        let flags = dword(offset_of!(ExplicitAccess<P>, inheritance))?;
        let sid = pointer(offset_of!(ExplicitAccess<P>, name))?;
        Ok(Self {
            mode,
            flags: u8::try_from(flags).map_err(|_| ERROR_INVALID_PARAMETER)?,
            mask: dword(offset_of!(ExplicitAccess<P>, permissions))?,
            sid: read_sid(emu, sid).ok_or(ERROR_INVALID_PARAMETER)?,
        })
    }

    fn from_ace(emu: &Emu, address: u64, remaining: usize) -> Result<Self, u64> {
        if remaining < ACCESS_ACE_HEADER {
            return Err(ERROR_INVALID_ACL);
        }
        let [ty, flags, lo, hi, a, b, c, d] = read_array(emu, address).ok_or(ERROR_INVALID_ACL)?;
        let size = u16::from_le_bytes([lo, hi]) as usize;
        if size <= ACCESS_ACE_HEADER || size > remaining {
            return Err(ERROR_INVALID_ACL);
        }
        let mode = match ty {
            ACCESS_ALLOWED_ACE_TYPE => GRANT_ACCESS,
            ACCESS_DENIED_ACE_TYPE => DENY_ACCESS,
            _ => return Err(ERROR_NOT_SUPPORTED),
        };
        let sid = read_sid(emu, address + ACCESS_ACE_HEADER as u64).ok_or(ERROR_INVALID_ACL)?;
        if sid.len() + ACCESS_ACE_HEADER != size {
            return Err(ERROR_INVALID_ACL);
        }
        Ok(Self {
            mode,
            flags,
            mask: u32::from_le_bytes([a, b, c, d]),
            sid,
        })
    }

    // Merge an explicit change into the old ACL without modifying the guest's copy.
    fn keep_previous(&mut self, old: &mut Self) -> bool {
        if old.sid != self.sid || old.flags & INHERITED_ACE != 0 {
            return true;
        }
        match self.mode {
            SET_ACCESS => false,
            REVOKE_ACCESS => old.mode == DENY_ACCESS,
            _ if self.flags != old.flags => true,
            _ if self.mode == old.mode => {
                self.mask |= old.mask;
                false
            }
            GRANT_ACCESS => {
                old.mask &= !self.mask;
                old.mask != 0
            }
            _ => true,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let ty = if self.mode == DENY_ACCESS {
            ACCESS_DENIED_ACE_TYPE
        } else {
            ACCESS_ALLOWED_ACE_TYPE
        };
        access_ace(ty, self.flags, self.mask, &self.sid)
    }
}

fn read_entries(emu: &Emu, base: u64) -> Result<(u8, Vec<Access>), u64> {
    let acl = Acl::read(emu, base).map_err(|_| ERROR_INVALID_ACL)?;
    if acl.size > MAX_ACL_SIZE || !acl.size.is_multiple_of(size_of::<u32>() as u32) {
        return Err(ERROR_INVALID_ACL);
    }
    let mut offset = ACL_HEADER;
    let mut entries = Vec::new();
    for _ in 0..acl.count {
        let address = base.checked_add(offset as u64).ok_or(ERROR_INVALID_ACL)?;
        let entry = Access::from_ace(emu, address, acl.size as usize - offset)?;
        offset += ACCESS_ACE_HEADER + entry.sid.len();
        entries.push(entry);
    }
    Ok((acl.revision, entries))
}

pub(super) fn copy_dacl(emu: &Emu, base: u64) -> Result<Vec<u8>, u64> {
    let (revision, entries) = read_entries(emu, base)?;
    encode_acl(revision, entries.iter(), entries.len())
}

fn build_acl<P>(emu: &Emu, count: usize, list: u64, old: u64) -> Result<Vec<u8>, u64> {
    let stride = size_of::<ExplicitAccess<P>>();
    if count > (MAX_ACL_SIZE as usize - ACL_HEADER) / ACCESS_ACE_HEADER {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if count != 0
        && (list == 0
            || !emu
                .maps
                .can_access_range(list, count * stride, Permission::READ))
    {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let mut changes = (0..count)
        .map(|index| Access::read::<P>(emu, list + (index * stride) as u64))
        .collect::<Result<Vec<_>, _>>()?;
    let (revision, mut previous) = if old == 0 {
        (ACL_REVISION as u8, Vec::new())
    } else {
        read_entries(emu, old)?
    };
    if !previous.is_empty() && changes.len() > 1 {
        return Err(ERROR_NOT_SUPPORTED);
    }
    if let Some(change) = changes.first_mut() {
        previous.retain_mut(|entry| change.keep_previous(entry));
    }
    changes.retain(|entry| entry.mode != REVOKE_ACCESS);
    changes.sort_by_key(|entry| entry.mode != DENY_ACCESS);
    let insert = previous
        .iter()
        .position(|entry| entry.mode != DENY_ACCESS || entry.flags & INHERITED_ACE != 0)
        .unwrap_or(previous.len());
    let denies = changes.partition_point(|entry| entry.mode == DENY_ACCESS);
    let entries = changes[..denies]
        .iter()
        .chain(&previous[..insert])
        .chain(&changes[denies..])
        .chain(&previous[insert..]);
    encode_acl(revision, entries, previous.len() + changes.len())
}

fn encode_acl<'a>(
    revision: u8,
    entries: impl Iterator<Item = &'a Access>,
    count: usize,
) -> Result<Vec<u8>, u64> {
    let mut bytes = vec![revision, 0, 0, 0, 0, 0, 0, 0];
    for entry in entries {
        bytes.extend(entry.encode());
        if bytes.len() > MAX_ACL_SIZE as usize {
            return Err(ERROR_ALLOTTED_SPACE_EXCEEDED);
        }
    }
    let size = bytes.len() as u16;
    let count = count as u16;
    bytes[2..4].copy_from_slice(&size.to_le_bytes());
    bytes[4..6].copy_from_slice(&count.to_le_bytes());
    Ok(bytes)
}

pub(crate) fn set_entries(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let count = call.arg_u32(emu, 0)? as usize;
    let list = call.arg(emu, 1)?;
    let old = call.arg(emu, 2)?;
    let output = call.arg(emu, 3)?;
    log_api!(
        emu,
        "count={count} entries={list:#x} old_acl={old:#x} new_acl={output:#x}"
    );
    if output == 0 || !writable_pointer(emu, output) {
        return Ok(ApiExit::Return(ERROR_INVALID_PARAMETER));
    }
    let result = if emu.cfg.arch.is_64bits() {
        build_acl::<u64>(emu, count, list, old)
    } else {
        build_acl::<u32>(emu, count, list, old)
    };
    if result == Err(ERROR_NOT_SUPPORTED) {
        return Ok(ApiExit::Unsupported);
    }
    if !write_pointer(emu, output, 0) {
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    let bytes = match result {
        Err(code) => return Ok(ApiExit::Return(code)),
        Ok(_) if count == 0 && old == 0 => return Ok(ApiExit::Return(ERROR_SUCCESS)),
        Ok(bytes) => bytes,
    };
    let Some(address) = heap_allocate(emu, 0, bytes.len() as u64) else {
        return Ok(ApiExit::Return(ERROR_NOT_ENOUGH_MEMORY));
    };
    if !emu.maps.write_bytes(address, &bytes) || !write_pointer(emu, output, address) {
        heap_free(emu, 0, address);
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    Ok(ApiExit::Return(ERROR_SUCCESS))
}
