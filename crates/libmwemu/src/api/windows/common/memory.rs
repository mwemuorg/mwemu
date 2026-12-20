//! Shared Windows memory semantics. ABI adaptation is kept at the boundary.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::dispatch_api;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{
    ALLOCATION_GRANULARITY, MemoryError, MemoryKind, PAGE_SIZE, align_up, page_range,
};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::process::require_memory_access;
use crate::winapi::common::{sections, trace, virtual_protect};
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::*;
use crate::windows::structures::{MemoryBasicInformation32, MemoryBasicInformation64, Structure};

const PAGE_MASK: u32 = 0xff;
const PAGE_MODIFIERS: u32 = 0x4000_0700;

pub(crate) fn pointer_size(emu: &Emu) -> u64 {
    if emu.cfg.arch.is_64bits() { 8 } else { 4 }
}

/// Copy a guest buffer that may straddle adjacent readable mappings.
pub(crate) fn read_guest_bytes(emu: &Emu, address: u64, length: usize) -> Option<Vec<u8>> {
    if !emu.maps.can_access_range(address, length, Permission::READ) {
        return None;
    }
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        let cursor = address.checked_add(bytes.len() as u64)?;
        let map = emu.maps.get_mem_by_addr(cursor)?;
        let count = (map.get_bottom() - cursor).min((length - bytes.len()) as u64) as usize;
        let chunk = map.read_bytes(cursor, count);
        if chunk.len() != count || count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// Read a small fixed-size value across adjacent guest mappings.
pub(crate) fn read_array<const N: usize>(emu: &Emu, address: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = emu.maps.read_byte(address.checked_add(index as u64)?)?;
    }
    Some(bytes)
}

pub(crate) fn read_pointer(emu: &Emu, addr: u64) -> Option<u64> {
    if pointer_size(emu) == 8 {
        emu.maps.read_qword(addr)
    } else {
        emu.maps.read_dword(addr).map(u64::from)
    }
}

pub(crate) fn write_pointer(emu: &mut Emu, addr: u64, value: u64) -> bool {
    if pointer_size(emu) == 8 {
        emu.maps.write_qword(addr, value)
    } else {
        emu.maps.write_dword(addr, value as u32)
    }
}

pub(crate) fn writable_pointer(emu: &Emu, addr: u64) -> bool {
    emu.maps.validate_write_range(addr, pointer_size(emu))
}

pub(crate) fn permissions(protection: u32) -> Option<Permission> {
    let base = protection & PAGE_MASK;
    if !base.is_power_of_two() || protection & !(PAGE_MASK | PAGE_MODIFIERS) != 0 {
        return None;
    }
    let execute = base >= PAGE_EXECUTE;
    let read = base != PAGE_NOACCESS && base != PAGE_EXECUTE;
    let write = matches!(
        base,
        PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    );
    Some(Permission::from_flags(read, write, execute))
}

fn status(error: MemoryError) -> u64 {
    match error {
        MemoryError::InvalidParameter => STATUS_INVALID_PARAMETER,
        MemoryError::Conflict => STATUS_CONFLICTING_ADDRESSES,
        MemoryError::Unmapped => STATUS_INVALID_ADDRESS,
        MemoryError::NotCommitted => STATUS_NOT_COMMITTED,
        MemoryError::NoMemory => STATUS_NO_MEMORY,
    }
}

fn win32_error(error: MemoryError) -> u64 {
    match error {
        MemoryError::InvalidParameter => ERROR_INVALID_PARAMETER,
        MemoryError::NoMemory => ERROR_NOT_ENOUGH_MEMORY,
        _ => ERROR_INVALID_ADDRESS,
    }
}

fn address_limit(emu: &Emu) -> u64 {
    if emu.cfg.arch.is_64bits() {
        USER64_ADDRESS_LIMIT
    } else {
        USER32_ADDRESS_LIMIT
    }
}

#[derive(Default)]
struct AddressRequirements {
    lowest: u64,
    highest: u64,
    alignment: u64,
}

impl AddressRequirements {
    fn read(emu: &Emu, parameters: u64, count: u32) -> Result<Self, u64> {
        if count == 0 {
            return Ok(Self::default());
        }
        if count != 1 {
            return Err(STATUS_NOT_IMPLEMENTED);
        }
        let kind = emu
            .maps
            .read_qword(parameters)
            .ok_or(STATUS_ACCESS_VIOLATION)?;
        if kind != MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS {
            return Err(STATUS_NOT_IMPLEMENTED);
        }
        let value_slot = parameters
            .checked_add(size_of::<u64>() as u64)
            .ok_or(STATUS_ACCESS_VIOLATION)?;
        let ptr = read_pointer(emu, value_slot).ok_or(STATUS_ACCESS_VIOLATION)?;
        let width = pointer_size(emu);
        let field = |index| {
            let address = ptr
                .checked_add(index * width)
                .ok_or(STATUS_ACCESS_VIOLATION)?;
            read_pointer(emu, address).ok_or(STATUS_ACCESS_VIOLATION)
        };
        Ok(Self {
            lowest: field(0)?,
            highest: field(1)?,
            alignment: field(2)?,
        })
    }

    fn search_range(&self, emu: &Emu) -> Result<(u64, u64, u64), MemoryError> {
        let limit = address_limit(emu);
        let granularity = ALLOCATION_GRANULARITY;
        let alignment = if self.alignment == 0 {
            granularity
        } else {
            self.alignment
        };
        if !self.lowest.is_multiple_of(granularity)
            || self.highest >= limit
            || self.lowest >= limit
            || !alignment.is_power_of_two()
            || alignment < granularity
        {
            return Err(MemoryError::InvalidParameter);
        }
        if self.lowest == 0 && self.highest == 0 {
            let (low, high) = if emu.cfg.arch.is_64bits() {
                (ALLOC64_MIN, ALLOC64_MAX)
            } else {
                (ALLOC32_MIN, ALLOC32_MAX)
            };
            return Ok((low, high, alignment));
        }
        let low = self.lowest.max(granularity);
        let high = if self.highest == 0 {
            limit
        } else {
            self.highest + 1
        };
        if !high.is_multiple_of(granularity) || high <= low {
            return Err(MemoryError::InvalidParameter);
        }
        Ok((low, high, alignment))
    }
}

pub(crate) fn allocate(
    emu: &mut Emu,
    address: u64,
    size: u64,
    flags: u32,
    protection: u32,
) -> Result<(u64, u64), MemoryError> {
    allocate_with_requirements(
        emu,
        address,
        size,
        flags,
        protection,
        &AddressRequirements::default(),
    )
}

fn allocate_with_requirements(
    emu: &mut Emu,
    address: u64,
    size: u64,
    flags: u32,
    protection: u32,
    requirements: &AddressRequirements,
) -> Result<(u64, u64), MemoryError> {
    if address != 0
        && (requirements.lowest != 0 || requirements.highest != 0 || requirements.alignment != 0)
    {
        return Err(MemoryError::InvalidParameter);
    }
    let permission = permissions(protection).ok_or(MemoryError::InvalidParameter)?;
    if size == 0
        || flags & !(MEM_RESERVE | MEM_COMMIT | MEM_TOP_DOWN) != 0
        || flags & (MEM_RESERVE | MEM_COMMIT) == 0
    {
        return Err(MemoryError::InvalidParameter);
    }
    let reserve = flags & MEM_RESERVE != 0 || address == 0;
    let start = if reserve {
        address & !(ALLOCATION_GRANULARITY - 1)
    } else {
        address & !(PAGE_SIZE - 1)
    };
    let end = address
        .checked_add(size)
        .and_then(|n| align_up(n, PAGE_SIZE))
        .ok_or(MemoryError::InvalidParameter)?;
    let length = end
        .checked_sub(start)
        .ok_or(MemoryError::InvalidParameter)?;
    if end > address_limit(emu) {
        return Err(MemoryError::InvalidParameter);
    }
    if !reserve {
        emu.maps
            .commit_memory(start, length, protection, permission)
            .map_err(|e| match e {
                MemoryError::Unmapped => MemoryError::InvalidParameter,
                other => other,
            })?;
        return Ok((start, length));
    }
    if flags & MEM_COMMIT != 0 && length > emu.maps.max_alloc_size {
        return Err(MemoryError::NoMemory);
    }
    let base = if address == 0 {
        let (bottom, top, alignment) = requirements.search_range(emu)?;
        let address = if flags & MEM_TOP_DOWN != 0 {
            emu.maps
                .find_free_range_top_down(length, alignment, bottom, top)
        } else {
            emu.maps.find_free_range(length, alignment, bottom, top)
        };
        address.ok_or(MemoryError::NoMemory)?
    } else {
        start
    };
    emu.maps.reserve_private(
        base,
        length,
        protection,
        permission,
        flags & MEM_COMMIT != 0,
    )?;
    Ok((base, length))
}

pub(crate) fn free(
    emu: &mut Emu,
    address: u64,
    size: u64,
    flags: u32,
) -> Result<(u64, u64), MemoryError> {
    match flags {
        MEM_RELEASE if size == 0 => {
            emu.maps.release_memory(address)?;
            Ok((address, 0))
        }
        MEM_DECOMMIT => {
            let (base, length) = if size == 0 {
                let info = emu.maps.query_memory(address);
                if info.allocation_base != address || info.state.is_none() {
                    return Err(MemoryError::InvalidParameter);
                }
                let size = emu
                    .maps
                    .allocation_at(address)
                    .map_or(info.size, |a| a.size);
                (address, size)
            } else {
                page_range(address, size)?
            };
            emu.maps.decommit_memory(base, length)?;
            Ok((base, length))
        }
        _ => Err(MemoryError::InvalidParameter),
    }
}

fn allocate_virtual_memory(emu: &mut Emu, call: WindowsAbi, remote: bool) -> ApiResult {
    let offset = usize::from(remote);
    if remote
        && let Err(status) = require_memory_access(emu, call.arg(emu, 0)?, PROCESS_VM_OPERATION)
    {
        emu.set_last_error(if status == STATUS_ACCESS_DENIED {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_INVALID_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    let args = (
        call.arg(emu, offset)?,
        call.arg(emu, offset + 1)?,
        call.arg_u32(emu, offset + 2)?,
        call.arg_u32(emu, offset + 3)?,
    );
    let result = allocate(emu, args.0, args.1, args.2, args.3);
    let value = match result {
        Ok((base, _)) => base,
        Err(e) => {
            emu.set_last_error(win32_error(e));
            0
        }
    };
    Ok(ApiExit::Return(value))
}

fn free_virtual_memory(emu: &mut Emu, call: WindowsAbi, remote: bool) -> ApiResult {
    let offset = usize::from(remote);
    if remote
        && let Err(status) = require_memory_access(emu, call.arg(emu, 0)?, PROCESS_VM_OPERATION)
    {
        emu.set_last_error(if status == STATUS_ACCESS_DENIED {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_INVALID_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    let result = free(
        emu,
        call.arg(emu, offset)?,
        call.arg(emu, offset + 1)?,
        call.arg_u32(emu, offset + 2)?,
    );
    let value = match result {
        Ok(_) => 1,
        Err(e) => {
            emu.set_last_error(win32_error(e));
            0
        }
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn nt_allocate(emu: &mut Emu, call: WindowsAbi, extended: bool) {
    let signature = if extended {
        NtApi::NtAllocateVirtualMemoryEx
    } else {
        NtApi::NtAllocateVirtualMemory
    };
    dispatch_api!(emu, signature.layout(call) => allocate_native_memory(extended));
}

fn allocate_native_memory(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let (parameters, extra_count) = if extended {
        (call.arg(emu, 5)?, call.arg_u32(emu, 6)?)
    } else {
        (0, 0)
    };
    let zero_bits = if extended { 0 } else { call.arg(emu, 2)? };
    let base_ptr = call.arg(emu, 1)?;
    let size_ptr = call.arg(emu, if extended { 2 } else { 3 })?;
    let flags = call.arg_u32(emu, if extended { 3 } else { 4 })?;
    let protection = call.arg_u32(emu, if extended { 4 } else { 5 })?;

    let result = (|| {
        require_memory_access(emu, process, PROCESS_VM_OPERATION)?;
        if !writable_pointer(emu, base_ptr) || !writable_pointer(emu, size_ptr) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        if zero_bits != 0 {
            return Err(STATUS_NOT_IMPLEMENTED);
        }
        if permissions(protection).is_none() {
            return Err(STATUS_INVALID_PAGE_PROTECTION);
        }
        let address = read_pointer(emu, base_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let size = read_pointer(emu, size_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let requirements = AddressRequirements::read(emu, parameters, extra_count)?;
        let (base, length) =
            allocate_with_requirements(emu, address, size, flags, protection, &requirements)
                .map_err(status)?;
        write_pointer(emu, base_ptr, base);
        write_pointer(emu, size_ptr, length);
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(0)))
}

pub(crate) fn nt_free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let base_ptr = call.arg(emu, 1)?;
    let size_ptr = call.arg(emu, 2)?;
    let flags = call.arg_u32(emu, 3)?;
    let result = (|| {
        require_memory_access(emu, process, PROCESS_VM_OPERATION)?;
        if !writable_pointer(emu, base_ptr) || !writable_pointer(emu, size_ptr) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let address = read_pointer(emu, base_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let size = read_pointer(emu, size_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let (base, length) = free(emu, address, size, flags).map_err(status)?;
        write_pointer(emu, base_ptr, base);
        write_pointer(emu, size_ptr, length);
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(0)))
}

pub(crate) fn query_size(emu: &Emu) -> u64 {
    if emu.cfg.arch.is_64bits() {
        size_of::<MemoryBasicInformation64>() as u64
    } else {
        size_of::<MemoryBasicInformation32>() as u64
    }
}

pub(crate) fn query(emu: &mut Emu, address: u64, output: u64, length: u64) -> Result<u64, u64> {
    let size = query_size(emu);
    if length < size {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }
    if address >= address_limit(emu) {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if !emu.maps.validate_write_range(output, size) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let info = emu.maps.query_memory(address);
    let (state, protection) = info.state.map_or((MEM_FREE, 0), |s| {
        if s.committed {
            (MEM_COMMIT, s.protection)
        } else {
            (MEM_RESERVE, 0)
        }
    });
    let kind = if info.state.is_none() {
        0
    } else {
        match info.kind {
            MemoryKind::Private => MEM_PRIVATE,
            MemoryKind::Mapped => MEM_MAPPED,
            MemoryKind::Image => MEM_IMAGE,
        }
    };
    let saved = if emu.cfg.arch.is_64bits() {
        MemoryBasicInformation64 {
            base_address: info.base,
            allocation_base: info.allocation_base,
            allocation_protect: info.allocation_protection,
            partition_id: 0,
            reserved: 0,
            region_size: info.size,
            state,
            protect: protection,
            typ: kind,
            reserved_tail: 0,
        }
        .save(output, &mut emu.maps)
    } else {
        let narrow = |value| u32::try_from(value).map_err(|_| STATUS_INVALID_PARAMETER);
        MemoryBasicInformation32 {
            base_address: narrow(info.base)?,
            allocation_base: narrow(info.allocation_base)?,
            allocation_protect: info.allocation_protection,
            region_size: narrow(info.size)?,
            state,
            protect: protection,
            typ: kind,
        }
        .save(output, &mut emu.maps)
    };
    saved.map_err(|_| STATUS_ACCESS_VIOLATION)?;
    Ok(size)
}

fn query_virtual_memory(emu: &mut Emu, call: WindowsAbi, remote: bool) -> ApiResult {
    let offset = usize::from(remote);
    if remote
        && let Err(status) =
            require_memory_access(emu, call.arg(emu, 0)?, PROCESS_QUERY_INFORMATION)
    {
        emu.set_last_error(if status == STATUS_ACCESS_DENIED {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_INVALID_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    let result = query(
        emu,
        call.arg(emu, offset)?,
        call.arg(emu, offset + 1)?,
        call.arg(emu, offset + 2)?,
    );
    let value = match result {
        Ok(size) => size,
        Err(_) => {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn nt_query(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let address = call.arg(emu, 1)?;
    let information_class = call.arg(emu, 2)?;
    let output = call.arg(emu, 3)?;
    let length = call.arg(emu, 4)?;
    let returned = call.arg(emu, 5)?;
    let result = (|| {
        require_memory_access(emu, process, PROCESS_QUERY_INFORMATION)?;
        if information_class != MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION {
            return Err(STATUS_NOT_IMPLEMENTED);
        }
        if returned != 0 && !writable_pointer(emu, returned) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let size = query(emu, address, output, length)?;
        if returned != 0 {
            write_pointer(emu, returned, size);
        }
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(0)))
}

// Win32 accepts debugger writes to executable image pages in the guest.
// Keep the original page protections. Ordinary stores and NT writes still
// go through the regular guest write checks.
fn write_image_code(emu: &mut Emu, to: u64, from: u64, size: usize) -> bool {
    let Some(image) = emu.maps.allocation_at(to) else {
        return false;
    };
    if image.kind != MemoryKind::Image
        || !image.contains(to, size as u64)
        || emu
            .maps
            .get_mem_by_addr(to)
            .is_none_or(|page| size as u64 > page.get_bottom() - to)
        || !emu
            .maps
            .can_access_range(to, size, Permission::READ_EXECUTE)
    {
        return false;
    }
    let Some(data) = read_guest_bytes(emu, from, size) else {
        return false;
    };
    let Some(page) = emu.maps.get_mem_by_addr_mut(to) else {
        return false;
    };
    page.force_write_bytes(to, &data);
    emu.maps.note_code_write(to, size as u64);
    true
}

#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Read,
    Write,
    NtWrite,
}

fn transfer_memory(
    emu: &mut Emu,
    operation: Transfer,
    [process, remote, buffer, size, count]: [u64; 5],
) -> Result<(), u64> {
    let write = operation != Transfer::Read;
    require_memory_access(
        emu,
        process,
        if write {
            PROCESS_VM_WRITE
        } else {
            PROCESS_VM_READ
        },
    )?;
    if count != 0 && !writable_pointer(emu, count) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let (to, from) = if write {
        (remote, buffer)
    } else {
        (buffer, remote)
    };
    let size = usize::try_from(size).map_err(|_| STATUS_INVALID_PARAMETER)?;
    let copied = emu.maps.copy_range(to, from, size)
        || (operation == Transfer::Write && write_image_code(emu, to, from, size));
    if count != 0 {
        write_pointer(emu, count, if copied { size as u64 } else { 0 });
    }
    if copied {
        Ok(())
    } else {
        Err(STATUS_PARTIAL_COPY)
    }
}

pub(crate) fn process_memory(emu: &mut Emu, call: WindowsAbi, write: bool) -> ApiResult {
    let arguments = call.args(emu)?;
    let result = if write {
        require_memory_access(emu, arguments[0], PROCESS_VM_OPERATION)
            .and_then(|()| transfer_memory(emu, Transfer::Write, arguments))
    } else {
        transfer_memory(emu, Transfer::Read, arguments)
    };
    if let Err(status) = result {
        let error = match status {
            STATUS_ACCESS_DENIED => ERROR_ACCESS_DENIED,
            STATUS_INVALID_HANDLE => ERROR_INVALID_HANDLE,
            STATUS_ACCESS_VIOLATION => ERROR_NOACCESS,
            STATUS_INVALID_PARAMETER => ERROR_INVALID_PARAMETER,
            _ => ERROR_PARTIAL_COPY,
        };
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

pub(crate) fn nt_process_memory(emu: &mut Emu, call: WindowsAbi, write: bool) -> ApiResult {
    let arguments = call.args(emu)?;
    let op = if write {
        Transfer::NtWrite
    } else {
        Transfer::Read
    };
    let result = transfer_memory(emu, op, arguments);
    Ok(ApiExit::Return(result.err().unwrap_or(0)))
}

fn protect_virtual_memory(emu: &mut Emu, call: WindowsAbi, remote: bool) -> ApiResult {
    let offset = usize::from(remote);
    if remote
        && let Err(status) = require_memory_access(emu, call.arg(emu, 0)?, PROCESS_VM_OPERATION)
    {
        emu.set_last_error(if status == STATUS_ACCESS_DENIED {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_INVALID_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    let address = call.arg(emu, offset)?;
    let size = call.arg(emu, offset + 1)?;
    let protection = call.arg_u32(emu, offset + 2)?;
    let old = call.arg(emu, offset + 3)?;
    let ok = virtual_protect::protect_winapi(emu, address, size, protection, old);
    Ok(ApiExit::Return(ok as u64))
}

pub(crate) fn nt_protect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let base_ptr = call.arg(emu, 1)?;
    let size_ptr = call.arg(emu, 2)?;
    let protection = call.arg_u32(emu, 3)?;
    let old = call.arg(emu, 4)?;
    let result = (|| {
        require_memory_access(emu, process, PROCESS_VM_OPERATION)?;
        if !writable_pointer(emu, base_ptr)
            || !writable_pointer(emu, size_ptr)
            || !emu.maps.validate_write_range(old, 4)
        {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let address = read_pointer(emu, base_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let size = read_pointer(emu, size_ptr).ok_or(STATUS_ACCESS_VIOLATION)?;
        let previous = virtual_protect::validate(&emu.maps, address, size, protection)
            .map_err(|e| e.nt_status())?;
        let (base, length) = page_range(address, size).map_err(status)?;
        write_pointer(emu, base_ptr, base);
        write_pointer(emu, size_ptr, length);
        emu.maps.write_dword(old, previous);
        virtual_protect::protect(&mut emu.maps, base, length, protection)
            .map_err(|e| e.nt_status())?;
        Ok(())
    })();
    Ok(ApiExit::Return(result.err().unwrap_or(0)))
}

pub(crate) fn dispatch_nt(service: NtApi, emu: &mut Emu, call: WindowsAbi) -> bool {
    let (handler, parameters): (fn(&mut Emu, WindowsAbi), &str) = match service {
        NtApi::NtAllocateVirtualMemory => (
            |emu, call| nt_allocate(emu, call, false),
            "process base_ptr zero_bits size_ptr flags protection",
        ),
        NtApi::NtAllocateVirtualMemoryEx => (
            |emu, call| nt_allocate(emu, call, true),
            "process base_ptr size_ptr flags protection parameters parameter_count",
        ),
        NtApi::NtFreeVirtualMemory => (
            |emu, call| dispatch_api!(emu, NtApi::NtFreeVirtualMemory.layout(call) => nt_free()),
            "process base_ptr size_ptr flags",
        ),
        NtApi::NtProtectVirtualMemory => (
            |emu, call| dispatch_api!(emu, NtApi::NtProtectVirtualMemory.layout(call) => nt_protect()),
            "process base_ptr size_ptr protection old_protection",
        ),
        NtApi::NtQueryVirtualMemory => (
            |emu, call| dispatch_api!(emu, NtApi::NtQueryVirtualMemory.layout(call) => nt_query()),
            "process address class output length returned_length",
        ),
        NtApi::NtReadVirtualMemory => (
            |emu, call| dispatch_api!(emu, NtApi::NtReadVirtualMemory.layout(call) => nt_process_memory(false)),
            "process address buffer size bytes_read",
        ),
        NtApi::NtWriteVirtualMemory => (
            |emu, call| dispatch_api!(emu, NtApi::NtWriteVirtualMemory.layout(call) => nt_process_memory(true)),
            "process address buffer size bytes_written",
        ),
        NtApi::NtCreateSection => (
            |emu, call| dispatch_api!(emu, NtApi::NtCreateSection.layout(call) => sections::nt_create()),
            "handle_ptr access attributes maximum_size protection flags file",
        ),
        NtApi::NtMapViewOfSection => (
            |emu, call| dispatch_api!(emu, NtApi::NtMapViewOfSection.layout(call) => sections::nt_map()),
            "section process base_ptr zero_bits commit_size offset_ptr view_size_ptr inherit flags protection",
        ),
        NtApi::NtUnmapViewOfSection => (
            |emu, call| dispatch_api!(emu, NtApi::NtUnmapViewOfSection.layout(call) => sections::nt_unmap()),
            "process address",
        ),
        _ => return false,
    };
    trace::invoke(emu, call, Some(service), parameters, true, |emu| {
        handler(emu, call)
    });
    true
}

pub(crate) fn flush_instruction_cache(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let base = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    log_api!(
        emu,
        "process=0x{:x} base=0x{:x} size=0x{:x}",
        process,
        base,
        size
    );
    if let Err(error) = flush_cache(emu, process, base, size) {
        emu.set_last_error(if error == STATUS_ACCESS_DENIED {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_INVALID_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

fn flush_cache(emu: &mut Emu, handle: u64, base: u64, size: u64) -> Result<(), u64> {
    require_memory_access(emu, handle, 0)?;
    if base == 0 {
        emu.instruction_cache().invalidate_all();
    } else {
        emu.instruction_cache()
            .invalidate_range(base, size, BLOCK_LEN as u64);
    }
    Ok(())
}

pub(crate) fn nt_flush_cache(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, base, size] = call.args(emu)?;
    log_api!(
        emu,
        "process=0x{:x} base=0x{:x} size={}",
        handle,
        base,
        size
    );
    let status = flush_cache(emu, handle, base, size)
        .err()
        .unwrap_or(STATUS_SUCCESS);
    Ok(ApiExit::Return(status))
}

const GUEST_PHYSICAL_BYTES: u64 = 4 << 30;

pub(crate) fn memory_status(emu: &mut Emu, call: WindowsAbi, physical_only: bool) -> ApiResult {
    let out = call.arg(emu, 0)?;
    let result = if physical_only {
        out != 0
            && emu.maps.validate_write_range(out, 8)
            && emu.maps.write_qword(out, GUEST_PHYSICAL_BYTES / 1024)
    } else if out != 0
        && emu.maps.read_dword(out) == Some(64)
        && emu.maps.validate_write_range(out, 64)
    {
        let space = if emu.cfg.arch.is_64bits() {
            1u64 << 47
        } else {
            1u64 << 31
        };
        let mut bytes = Vec::with_capacity(64);
        bytes.extend(64u32.to_le_bytes());
        bytes.extend(50u32.to_le_bytes());
        for value in [
            GUEST_PHYSICAL_BYTES,
            GUEST_PHYSICAL_BYTES / 2,
            2 * GUEST_PHYSICAL_BYTES,
            GUEST_PHYSICAL_BYTES,
            space,
            space / 2,
            0,
        ] {
            bytes.extend(value.to_le_bytes());
        }
        emu.maps.write_bytes(out, &bytes)
    } else {
        false
    };
    log_api!(emu, "output={out:#x}");
    if !result {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
    }
    Ok(ApiExit::Return(u64::from(result)))
}

windows_exports! {
    Kernel32, EXPORTS, {
        VirtualAlloc => allocate_virtual_memory(false) trace("address size flags protection", true),
        VirtualAllocFromApp => allocate_virtual_memory(false) trace("address size flags protection", true),
        VirtualAllocEx => allocate_virtual_memory(true) trace("process address size flags protection", true),
        VirtualAllocExNuma => allocate_virtual_memory(true) trace("process address size flags protection node", true),
        VirtualFree => free_virtual_memory(false) trace("address size flags", true),
        VirtualFreeEx => free_virtual_memory(true) trace("process address size flags", true),
        VirtualProtect => protect_virtual_memory(false) trace("address size protection old_protection", true),
        VirtualProtectFromApp => protect_virtual_memory(false) trace("address size protection old_protection", true),
        VirtualProtectEx => protect_virtual_memory(true) trace("process address size protection old_protection", true),
        VirtualQuery => query_virtual_memory(false) trace("address output length", true),
        VirtualQueryEx => query_virtual_memory(true) trace("process address output length", true),
        ReadProcessMemory => process_memory(false) trace("process address buffer size bytes_read", true),
        WriteProcessMemory => process_memory(true) trace("process address buffer size bytes_written", true),
    }
}
