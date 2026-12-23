//! Allocation ownership, zeroing and transactional reallocation for Windows heaps.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::HeapHandle;
use crate::exception::types::ExceptionType;
use crate::kernel::heap::Region;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{PAGE_SIZE, align_up, protection_for};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory;
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;

pub(crate) fn alloc_context(emu: &Emu, handle: u64) -> Option<(usize, u64)> {
    let context = if handle == 0 {
        (0, 0)
    } else {
        emu.handle_management.heap_alloc_context(handle)?
    };
    if context.0 != 0 && !emu.maps.is_mapped(emu.heap_arenas.get(context.0)?.base()) {
        return None;
    }
    Some(context)
}

fn guarded_size(emu: &Emu, arena: usize, address: u64) -> Option<usize> {
    let chunk = emu.kernel.as_ref()?.heap.chunk_at(address)?;
    (chunk.addr == address && !chunk.is_freed() && chunk.heap_owner.unwrap_or(0) == arena)
        .then_some(chunk.req_size as usize)
}

pub(crate) fn owned_size(emu: &Emu, handle: u64, address: u64) -> Option<usize> {
    let (arena, _) = alloc_context(emu, handle)?;
    if emu.cfg.memory_guard {
        return guarded_size(emu, arena, address);
    }
    let heap = emu.heap_arenas.get(arena)?;
    if !emu.maps.is_mapped(heap.base()) {
        return None;
    }
    let size = heap.requested_size(address)?;
    emu.maps
        .can_access_range(address, size, Permission::NONE)
        .then_some(size)
}

pub(crate) fn heap_allocation_size(emu: &Emu, address: u64) -> Option<usize> {
    if emu.cfg.memory_guard {
        return guarded_size(emu, 0, address);
    }
    emu.heap_arenas
        .iter()
        .filter(|h| emu.maps.is_mapped(h.base()))
        .find_map(|h| h.requested_size(address))
}

pub(crate) fn heap_allocate(emu: &mut Emu, handle: u64, size: u64) -> Option<u64> {
    allocate(emu, handle, size, 0)
}

pub(crate) fn allocate(emu: &mut Emu, handle: u64, size: u64, flags: u64) -> Option<u64> {
    let (arena, maximum) = alloc_context(emu, handle)?;
    let size = usize::try_from(size.max(1)).ok()?;
    if maximum != 0 && size as u64 > maximum {
        return None;
    }
    if size as u64 > emu.maps.max_alloc_size {
        return None;
    }
    if emu.cfg.memory_guard {
        let address = emu.kernel_alloc(
            Region::Slab,
            size as u64,
            "heap",
            "HeapAlloc",
            flags & HEAP_ZERO_MEMORY != 0,
        );
        if address == 0 {
            return None;
        }
        emu.kernel.as_mut()?.heap.set_heap_owner(address, arena);
        return Some(address);
    }
    let padded = size.max(usize::try_from(emu.cfg.heap_alloc_min_size).ok()?);
    if padded as u64 > emu.maps.max_alloc_size {
        return None;
    }
    let address = match emu.heap_arena_mut(arena)?.allocate(padded) {
        Some(address) => address,
        None if maximum == 0 => {
            // A growable heap can satisfy a request outside its initial arena.
            let span = align_up(padded as u64, PAGE_SIZE)?;
            let address = emu.maps.alloc(span)?;
            let permission = emu
                .maps
                .get_mem_by_addr(emu.heap_arenas[arena].base())?
                .permission();
            emu.maps
                .reserve_private(address, span, protection_for(permission), permission, true)
                .ok()?;
            emu.heap_arenas[arena].record_external(address, size);
            return Some(address);
        }
        None => return None,
    };
    emu.heap_arena_mut(arena)?.record_request(address, size);
    let valid = emu
        .maps
        .can_access_range(address, size, Permission::READ_WRITE);
    if !valid || (flags & HEAP_ZERO_MEMORY != 0 && !emu.maps.fill_range(address, 0, size)) {
        emu.heap_arena_mut(arena)?.free(address);
        return None;
    }
    Some(address)
}

pub(crate) fn heap_free(emu: &mut Emu, handle: u64, address: u64) -> bool {
    if !free_block(emu, handle, address) {
        return false;
    }
    emu.movable_locks.remove(&address);
    true
}

fn free_block(emu: &mut Emu, handle: u64, address: u64) -> bool {
    let Some((arena, _)) = alloc_context(emu, handle) else {
        return false;
    };
    if emu.cfg.memory_guard {
        let valid = guarded_size(emu, arena, address).is_some();
        // Retain diagnostics for invalid/double frees without releasing another heap's block.
        let other_owner = emu
            .kernel
            .as_ref()
            .and_then(|k| k.heap.chunk_at(address))
            .is_some_and(|c| c.heap_owner.unwrap_or(0) != arena);
        if !other_owner {
            emu.kernel_free(address, "HeapFree");
        }
        return valid;
    }
    let Some(heap) = emu.heap_arena_mut(arena) else {
        return false;
    };
    if heap.is_external(address) && heap.requested_size(address).is_some() {
        if emu.maps.release_memory(address).is_err() {
            return false;
        }
        emu.heap_arenas[arena].forget_external(address);
        return true;
    }
    if !heap.check_fragment_exists(address) {
        return false;
    }
    heap.free(address);
    true
}

pub(crate) fn heap_reallocate(emu: &mut Emu, handle: u64, address: u64, size: u64) -> Option<u64> {
    reallocate(emu, handle, address, size, 0)
}

pub(crate) fn reallocate(
    emu: &mut Emu,
    handle: u64,
    address: u64,
    size: u64,
    flags: u64,
) -> Option<u64> {
    let locks = emu.movable_locks.get(&address).copied();
    let result = resize_allocation(emu, handle, address, size, flags)?;
    if result != address
        && let Some(count) = locks
    {
        emu.movable_locks.remove(&address);
        emu.movable_locks.insert(result, count);
    }
    Some(result)
}

fn resize_allocation(
    emu: &mut Emu,
    handle: u64,
    address: u64,
    size: u64,
    flags: u64,
) -> Option<u64> {
    let (arena, maximum) = alloc_context(emu, handle)?;
    let size = usize::try_from(size.max(1)).ok()?;
    if maximum != 0 && size as u64 > maximum {
        return None;
    }
    if size as u64 > emu.maps.max_alloc_size {
        return None;
    }
    let old_size = owned_size(emu, handle, address)?;
    let copied = old_size.min(size);
    if emu.cfg.memory_guard {
        return move_allocation(emu, handle, address, size, copied, flags);
    }
    let padded = size.max(usize::try_from(emu.cfg.heap_alloc_min_size).ok()?);
    if padded as u64 > emu.maps.max_alloc_size {
        return None;
    }
    if emu.heap_arenas.get(arena)?.is_external(address) {
        let block = emu.maps.allocation_at(address)?;
        if block.base == address && padded as u64 <= block.size {
            if !emu
                .maps
                .can_access_range(address, size, Permission::READ_WRITE)
            {
                return None;
            }
            if flags & HEAP_ZERO_MEMORY != 0
                && size > old_size
                && !emu
                    .maps
                    .fill_range(address.checked_add(old_size as u64)?, 0, size - old_size)
            {
                return None;
            }
            emu.heap_arenas[arena].record_external(address, size);
            return Some(address);
        }
        return move_allocation(emu, handle, address, size, copied, flags);
    }
    // Plan using independent metadata. Failure leaves the live arena and bytes intact.
    let mut candidate = emu.heap_arena_mut(arena)?.clone();
    let Some(result) = candidate.reallocate(address, padded) else {
        if maximum != 0 {
            return None;
        }
        return move_allocation(emu, handle, address, size, copied, flags);
    };
    candidate.record_request(result.new_addr, size);
    if flags & HEAP_REALLOC_IN_PLACE_ONLY != 0 && result.new_addr != address {
        return None;
    }
    if !emu
        .maps
        .can_access_range(result.new_addr, size, Permission::READ_WRITE)
    {
        return None;
    }
    if result.new_addr != address && !emu.maps.copy_range(result.new_addr, address, copied) {
        return None;
    }
    if flags & HEAP_ZERO_MEMORY != 0 && size > old_size {
        let tail = result.new_addr.checked_add(old_size as u64)?;
        if !emu.maps.fill_range(tail, 0, size - old_size) {
            return None;
        }
    }
    *emu.heap_arena_mut(arena)? = candidate;
    Some(result.new_addr)
}

fn move_allocation(
    emu: &mut Emu,
    handle: u64,
    address: u64,
    size: usize,
    copied: usize,
    flags: u64,
) -> Option<u64> {
    if flags & HEAP_REALLOC_IN_PLACE_ONLY != 0 {
        return None;
    }
    let new_address = allocate(emu, handle, size as u64, flags)?;
    if !emu.maps.copy_range(new_address, address, copied) || !heap_free(emu, handle, address) {
        heap_free(emu, handle, new_address);
        return None;
    }
    Some(new_address)
}

pub(crate) fn fail_allocation(emu: &mut Emu, flags: u64) {
    if flags & HEAP_GENERATE_EXCEPTIONS != 0 {
        emu.exception(ExceptionType::HeapNoMemory);
    }
}

fn api_handle(emu: &Emu, handle: u64) -> bool {
    handle != 0 && emu.handle_management.heap_alloc_context(handle).is_some()
}

pub(crate) fn allocate_block(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let flags = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    let value = if api_handle(emu, handle) {
        allocate(emu, handle, size, flags).unwrap_or(0)
    } else {
        0
    };
    if value == 0 {
        fail_allocation(emu, flags);
    }
    Ok(ApiExit::Return(value))
}

pub(crate) fn release_block(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let address = call.arg(emu, 2)?;
    let success = api_handle(emu, handle) && heap_free(emu, handle, address);
    Ok(ApiExit::Return(u64::from(success)))
}

pub(crate) fn resize_block(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let flags = call.arg(emu, 1)?;
    let address = call.arg(emu, 2)?;
    let size = call.arg(emu, 3)?;
    let value = if api_handle(emu, handle) {
        reallocate(emu, handle, address, size, flags).unwrap_or(0)
    } else {
        0
    };
    if value == 0 {
        fail_allocation(emu, flags);
    }
    Ok(ApiExit::Return(value))
}

pub(crate) fn block_size(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let address = call.arg(emu, 2)?;
    let size = if api_handle(emu, handle) {
        owned_size(emu, handle, address).map(|s| s as u64)
    } else {
        None
    };
    Ok(ApiExit::Return(size.unwrap_or(u64::MAX)))
}

pub(crate) fn create_heap(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let options = call.arg_u32(emu, 0)?;
    let initial = call.arg(emu, 1)?;
    let maximum = call.arg(emu, 2)?;
    let value = (|| {
        let initial = usize::try_from(initial).ok()?;
        let maximum = usize::try_from(maximum).ok()?;
        if maximum != 0 && initial > maximum {
            return None;
        }
        let arena = emu.create_heap_arena(initial, maximum, options)?;
        let base = emu.heap_arenas[arena].base();
        let key = emu
            .handle_management
            .insert_heap_handle(HeapHandle::new(options, initial, maximum, arena));
        emu.handle_management.set_heap_base_addr(key, base);
        Some(base)
    })()
    .unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn destroy_heap(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let success = emu
        .handle_management
        .resolve_heap_key(handle)
        .is_some_and(|key| {
            if emu.handle_management.is_process_heap(key) {
                return false;
            }
            let Some(heap) = emu.handle_management.remove_heap_handle(key) else {
                return false;
            };
            emu.destroy_heap_arena(heap.arena);
            true
        });
    let value = if native {
        if success { 0 } else { handle }
    } else {
        u64::from(success)
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn local_size(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let size = owned_size(emu, 0, address);
    if size.is_none() {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    }
    Ok(ApiExit::Return(size.unwrap_or(0) as u64))
}

pub(crate) fn local_alloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let flags = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let movable = flags & GMEM_MOVEABLE as u64 != 0;
    let flags = if flags & GMEM_ZEROINIT as u64 != 0 {
        HEAP_ZERO_MEMORY
    } else {
        0
    };
    let value = allocate(emu, 0, size, flags).unwrap_or(0);
    if movable && value != 0 {
        emu.movable_locks.insert(value, 0);
    }
    Ok(ApiExit::Return(value))
}

pub(crate) fn local_free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let value = if address == 0 || heap_free(emu, 0, address) {
        0
    } else {
        address
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn local_realloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let flags = call.arg(emu, 2)?;
    let flags = if flags & GMEM_ZEROINIT as u64 != 0 {
        HEAP_ZERO_MEMORY
    } else {
        0
    };
    let value = reallocate(emu, 0, address, size, flags).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

fn process_heap(emu: &mut Emu) -> Option<u64> {
    let base = emu.heap_mut()?.base();
    let key = emu.handle_management.get_or_insert_process_heap();
    emu.handle_management.set_heap_base_addr(key, base);
    Some(base)
}

pub(crate) fn GetProcessHeap(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let base = process_heap(emu).unwrap_or_else(|| {
        emu.set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        0
    });
    log_api!(emu, "base={base:#x}");
    Ok(ApiExit::Return(base))
}

pub(crate) fn process_heaps(emu: &mut Emu, call: WindowsAbi, native: bool) -> ApiResult {
    let count = call.arg_u32(emu, 0)? as usize;
    let out = call.arg(emu, 1)?;
    if process_heap(emu).is_none() {
        if !native {
            emu.set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        }
        return Ok(ApiExit::Return(0));
    }
    let keys = emu.handle_management.heap_handle_keys();
    let total = keys.len();
    let width = pointer_size(emu);
    let value = if count < total {
        total
    } else if out != 0 && emu.maps.validate_write_range(out, total as u64 * width) {
        for (i, key) in keys.into_iter().enumerate() {
            let address = emu
                .handle_management
                .heap_base_addr(key)
                .unwrap_or(u64::from(key));
            write_pointer(emu, out + i as u64 * width, address);
        }
        total
    } else {
        if !native {
            emu.set_last_error(ERROR_NOACCESS);
        }
        0
    };
    log_api!(emu, "count={count} output={out:#x} total={total}");
    Ok(ApiExit::Return(value as u64))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockAction {
    Lock,
    GlobalUnlock,
    LocalUnlock,
    Flags,
}

pub(crate) fn local_lock(emu: &mut Emu, call: WindowsAbi, operation: LockAction) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let valid = owned_size(emu, 0, address).is_some();
    let result = if !valid {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        if operation == LockAction::Flags {
            GMEM_INVALID_HANDLE
        } else {
            0
        }
    } else if let Some(count) = emu.movable_locks.get_mut(&address) {
        match operation {
            LockAction::Lock => {
                *count = count.saturating_add(1);
                address
            }
            LockAction::Flags => *count as u64,
            LockAction::GlobalUnlock | LockAction::LocalUnlock => match *count {
                0 => {
                    emu.set_last_error(ERROR_NOT_LOCKED);
                    0
                }
                1 => {
                    *count = 0;
                    emu.set_last_error(ERROR_SUCCESS);
                    0
                }
                _ => {
                    *count -= 1;
                    1
                }
            },
        }
    } else {
        match operation {
            LockAction::Lock => address,
            LockAction::Flags => 0,
            LockAction::GlobalUnlock => 1,
            LockAction::LocalUnlock => {
                emu.set_last_error(ERROR_NOT_LOCKED);
                0
            }
        }
    };
    log_api!(emu, "address={address:#x}");
    Ok(ApiExit::Return(result))
}

pub(crate) fn set_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [heap, class, info, size] = call.args(emu)?;
    log_api!(
        emu,
        "heap={heap:#x} class={class:#x} info={info:#x} size={size}"
    );
    if class as u32 != HEAP_ENABLE_TERMINATION_ON_CORRUPTION {
        return Ok(ApiExit::Unsupported);
    }
    if heap != 0 || info != 0 || size != 0 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    // Process-wide and irreversible. Invalid API arguments are not heap corruption.
    emu.heap_terminate_on_corruption = true;
    Ok(ApiExit::Return(1))
}

pub(crate) fn query_compatibility(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, class, info, size, returned] = call.args(emu)?;
    if class as u32 != HEAP_COMPATIBILITY_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if handle == 0 || alloc_context(emu, handle).is_none() {
            return Err(ERROR_INVALID_HANDLE);
        }
        if returned != 0 && !memory::writable_pointer(emu, returned) {
            return Err(ERROR_NOACCESS);
        }
        if size < 4 {
            if returned != 0 {
                memory::write_pointer(emu, returned, 4);
            }
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if info == 0 || !emu.maps.validate_write_range(info, 4) {
            return Err(ERROR_NOACCESS);
        }
        emu.maps.write_dword(info, 0);
        if returned != 0 {
            memory::write_pointer(emu, returned, 4);
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    log_api!(emu, "heap={handle:#x}");
    Ok(ApiExit::Return(u64::from(result.is_ok())))
}

windows_exports! {
    Kernel32, EXPORTS, {
        GetProcessHeap => GetProcessHeap() trace("", true),
        GetProcessHeaps => process_heaps(false) trace("count heaps", true),
        HeapAlloc => allocate_block() trace("heap flags size", true),
        RtlAllocateHeap => allocate_block() trace("heap flags size", true),
        HeapFree => release_block() trace("heap flags address", true),
        RtlFreeHeap => release_block() trace("heap flags address", true),
        HeapReAlloc => resize_block() trace("heap flags address size", true),
        RtlReAllocateHeap => resize_block() trace("heap flags address size", true),
        HeapSize => block_size() trace("heap flags address", true),
        RtlSizeHeap => block_size() trace("heap flags address", true),
        HeapCreate => create_heap() trace("options initial maximum", true),
        HeapDestroy => destroy_heap(false) trace("heap", true),
        RtlDestroyHeap => destroy_heap(true) trace("heap", true),
        GlobalSize => local_size() trace("address", true),
        LocalSize => local_size() trace("address", true),
        GlobalAlloc => local_alloc() trace("flags size", true),
        LocalAlloc => local_alloc() trace("flags size", true),
        GlobalFree => local_free() trace("address", true),
        LocalFree => local_free() trace("address", true),
        GlobalReAlloc => local_realloc() trace("address size flags", true),
        LocalReAlloc => local_realloc() trace("address size flags", true),
    }
}
