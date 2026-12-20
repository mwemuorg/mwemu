//! Pool allocators and the small lock-free containers built on top of them.
//!
//! Every allocation spelling funnels into the shared ledger, so a stale
//! pointer into an `ExFreePoolWithTag`'d chunk reports as a use-after-free
//! with the pool tag, the allocation site and the free site attached.
//!
//! Lookaside lists are modelled as what they are on a real kernel: a header
//! whose `Allocate`/`Free` members point at the pool routines. The DDK's
//! `ExAllocateFromNPagedLookasideList` is inline and calls through those
//! members when the SList is empty, so pointing them at interceptable stubs is
//! what makes the inline code work unmodified.

use super::{memory_fault, memory_try};
use crate::api::abi::windows::ArgumentError;
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::api::dispatch_api;
use crate::api::windows::policy::api_try;
use crate::kernel::{HandlerRegistry, kernel_handlers};

use super::structs::*;
use super::tag_name;
use crate::emu::Emu;
use crate::kernel::heap::Region;

/// x64 `SLIST_HEADER` (16 bytes): `Depth:16 | Sequence:48` then
/// `HeaderType:1 | Reserved:3 | NextEntry:60` where the entry address is
/// `NextEntry << 4`. Drivers built with modern compilers manipulate this
/// inline with `cmpxchg16b`, so the imported helpers must keep the same layout.
const LINK_SIZE: u64 = size_of::<u64>() as u64;
const SLIST_HEADER_SIZE: u64 = LINK_SIZE * 2;
const SLIST_POINTER_MASK: u64 = !0xf;
const SLIST_SEQUENCE_SHIFT: u32 = u16::BITS;

fn slist_first(emu: &Emu, head: u64) -> Option<u64> {
    Some(emu.maps.read_qword(head.checked_add(LINK_SIZE)?)? & SLIST_POINTER_MASK)
}

fn slist_depth(emu: &Emu, head: u64) -> Option<u16> {
    emu.maps.read_word(head)
}

fn slist_set(emu: &mut Emu, head: u64, first: u64, depth: u16) -> Option<()> {
    let lo = emu.maps.read_qword(head)?;
    let seq = (lo >> SLIST_SEQUENCE_SHIFT).wrapping_add(1);
    emu.maps
        .validate_write_range(head, SLIST_HEADER_SIZE)
        .then_some(())?;
    emu.maps
        .write_qword(head, (seq << SLIST_SEQUENCE_SHIFT) | depth as u64);
    emu.maps
        .write_qword(head + LINK_SIZE, (first & SLIST_POINTER_MASK) | 1);
    Some(())
}

pub fn slist_push(emu: &mut Emu, head: u64, entry: u64) -> Option<u64> {
    let first = slist_first(emu, head)?;
    let depth = slist_depth(emu, head)?;
    emu.maps
        .validate_write_range(entry, LINK_SIZE)
        .then_some(())?;
    slist_set(emu, head, entry, depth.wrapping_add(1))?;
    emu.maps.write_qword(entry, first);
    Some(first)
}

pub fn slist_pop(emu: &mut Emu, head: u64) -> Option<u64> {
    let first = slist_first(emu, head)?;
    if first != 0 {
        let depth = slist_depth(emu, head)?;
        emu.kernel_guard_access(emu.pc(), first, LINK_SIZE as u32, false);
        let next = emu.maps.read_qword(first)?;
        slist_set(emu, head, next, depth.saturating_sub(1))?;
    }
    Some(first)
}

fn write_links(emu: &mut Emu, links: &[(u64, u64)]) -> Option<()> {
    for &(address, _) in links {
        emu.maps
            .validate_write_range(address, LINK_SIZE)
            .then_some(())?;
    }
    for &(address, link) in links {
        emu.maps.write_qword(address, link).then_some(())?;
    }
    Some(())
}

pub fn list_insert_tail(emu: &mut Emu, head: u64, entry: u64) -> Option<u64> {
    let tail = head.checked_add(LINK_SIZE)?;
    let blink = emu.maps.read_qword(tail)?;
    write_links(
        emu,
        &[
            (entry, head),
            (entry.checked_add(LINK_SIZE)?, blink),
            (blink, entry),
            (tail, entry),
        ],
    )?;
    Some(if blink == head { 0 } else { blink })
}

pub fn list_insert_head(emu: &mut Emu, head: u64, entry: u64) -> Option<u64> {
    let flink = emu.maps.read_qword(head)?;
    write_links(
        emu,
        &[
            (entry, flink),
            (entry.checked_add(LINK_SIZE)?, head),
            (flink.checked_add(LINK_SIZE)?, entry),
            (head, entry),
        ],
    )?;
    Some(if flink == head { 0 } else { flink })
}

pub fn list_remove_head(emu: &mut Emu, head: u64) -> Option<u64> {
    let first = emu.maps.read_qword(head)?;
    if first == head || first == 0 {
        return Some(0);
    }
    emu.kernel_guard_access(emu.pc(), first, (2 * LINK_SIZE) as u32, false);
    let next = emu.maps.read_qword(first)?;
    write_links(emu, &[(head, next), (next.checked_add(LINK_SIZE)?, head)])?;
    Some(first)
}

pub fn list_remove_tail(emu: &mut Emu, head: u64) -> Option<u64> {
    let tail = head.checked_add(LINK_SIZE)?;
    let last = emu.maps.read_qword(tail)?;
    if last == head || last == 0 {
        return Some(0);
    }
    emu.kernel_guard_access(emu.pc(), last, (2 * LINK_SIZE) as u32, false);
    let prev = emu.maps.read_qword(last.checked_add(LINK_SIZE)?)?;
    write_links(emu, &[(tail, prev), (prev, head)])?;
    Some(last)
}

fn init_lookaside(emu: &mut Emu, symbol: &str, paged: bool) -> Result<(), ArgumentError> {
    let call = WinApi(Stdcall);
    // (Lookaside, Allocate, Free, Flags, Size, Tag, Depth)
    let l = call.arg(emu, 0)?;
    let allocate = call.arg(emu, 1)?;
    let free = call.arg(emu, 2)?;
    let flags = call.arg(emu, 3)?;
    let size = call.arg_u32(emu, 4)? as u64;
    let tag = call.arg_u32(emu, 5)? as u64;
    let depth = call.arg_u16(emu, 6)? as u64;
    emu.maps.write_bytes(l, &[0u8; LOOKASIDE_SIZE as usize]);
    emu.maps.write_qword(l + 8, 1); // HeaderType = 1 (16-byte SLIST_HEADER)
    emu.maps
        .write_word(l + LOOKASIDE_DEPTH, depth.max(4) as u16);
    emu.maps.write_word(l + LOOKASIDE_MAX_DEPTH, 256);
    let pool_type = if paged { 1 } else { 0 } | (flags as u32 & 0xff);
    emu.maps.write_dword(l + LOOKASIDE_TYPE, pool_type);
    emu.maps.write_dword(l + LOOKASIDE_TAG, tag as u32);
    emu.maps.write_dword(l + LOOKASIDE_SIZE_FIELD, size as u32);
    let alloc_stub = if allocate != 0 {
        allocate
    } else {
        emu.kernel_stub_for("ExAllocatePoolWithTag").unwrap_or(0)
    };
    let free_stub = if free != 0 {
        free
    } else {
        emu.kernel_stub_for("ExFreePool").unwrap_or(0)
    };
    emu.maps.write_qword(l + LOOKASIDE_ALLOCATE, alloc_stub);
    emu.maps.write_qword(l + LOOKASIDE_FREE, free_stub);
    log::debug!(
        "{}: list 0x{:x} size {} tag {}",
        symbol,
        l,
        size,
        tag_name(tag)
    );
    Ok(())
}

pub fn dispatch(symbol: &str, emu: &mut Emu) -> bool {
    dispatch_api!(symbol, emu, registry handlers(),
        handled(()) => true,
        fallback => false,
    )
}

pub const fn handlers() -> HandlerRegistry {
    kernel_handlers! {
        // --- pool allocator ---------------------------------------------------
        // ExAllocatePool2(Flags, NumberOfBytes, Tag) — zeroes unless
        // POOL_FLAG_UNINITIALIZED. ExAllocatePool3 adds (ExtendedParameters, Count).
        "ExAllocatePool2" | "ExAllocatePool3" => ExAllocatePool2,
        // ExAllocatePoolWithTag(PoolType, NumberOfBytes, Tag) — no zeroing.
        "ExAllocatePoolWithTag" | "ExAllocatePoolWithTagPriority" | "ExAllocatePoolWithQuotaTag" => ExAllocatePoolWithTag(false),
        "ExAllocatePoolZero" => ExAllocatePoolWithTag(true),
        "ExAllocatePoolUninitialized" => ExAllocatePoolWithTag(false),
        "ExAllocatePoolQuotaZero" => ExAllocatePoolWithTag(true),
        "ExAllocatePoolQuotaUninitialized" => ExAllocatePoolWithTag(false),
        "ExAllocatePoolPriorityZero" => ExAllocatePoolWithTag(true),
        "ExAllocatePoolPriorityUninitialized" => ExAllocatePoolWithTag(false),
        // ExAllocatePool(PoolType, NumberOfBytes) / ExAllocatePoolWithQuota.
        "ExAllocatePool" | "ExAllocatePoolWithQuota" => ExAllocatePool,
        "ExFreePool" | "ExFreePoolWithTag" | "ExFreePool2" => ExFreePool,
        "MmAllocateNonCachedMemory"
        | "MmAllocateContiguousMemory"
        | "MmAllocateContiguousMemorySpecifyCache"
        | "MmAllocateContiguousMemorySpecifyCacheNode"
        | "MmAllocateContiguousNodeMemory"
        | "MmAllocateContiguousMemoryEx" => MmAllocateNonCachedMemory,
        "MmFreeNonCachedMemory"
        | "MmFreeContiguousMemory"
        | "MmFreeContiguousMemorySpecifyCache" => MmFreeNonCachedMemory,
        "MmAllocateMappingAddress" => MmAllocateMappingAddress,
        "MmFreeMappingAddress" => MmFreeNonCachedMemory,
        // HalAllocateCommonBuffer(Adapter, Length, &LogicalAddress, CacheEnabled)
        "HalAllocateCommonBuffer" => HalAllocateCommonBuffer,
        "HalFreeCommonBuffer" => HalFreeCommonBuffer,

        // --- lookaside lists --------------------------------------------------
        "ExInitializeNPagedLookasideList" => ExInitializeNPagedLookasideList,
        "ExInitializePagedLookasideList" => ExInitializePagedLookasideList,
        "ExInitializeLookasideListEx" => ExInitializeLookasideListEx,
        "ExDeleteNPagedLookasideList"
        | "ExDeletePagedLookasideList"
        | "ExDeleteLookasideListEx" => ExDeleteNPagedLookasideList,
        // Out-of-line forms of the inline allocate/free helpers.
        "ExAllocateFromNPagedLookasideList"
        | "ExAllocateFromPagedLookasideList"
        | "ExAllocateFromLookasideListEx" => ExAllocateFromNPagedLookasideList,
        "ExFreeToNPagedLookasideList"
        | "ExFreeToPagedLookasideList"
        | "ExFreeToLookasideListEx" => ExFreeToNPagedLookasideList,

        // --- SList ----------------------------------------------------------------
        "ExpInterlockedPushEntrySList"
        | "ExInterlockedPushEntrySList"
        | "InterlockedPushEntrySList" => ExpInterlockedPushEntrySList,
        "ExpInterlockedPopEntrySList"
        | "ExInterlockedPopEntrySList"
        | "InterlockedPopEntrySList" => ExpInterlockedPopEntrySList,
        "ExpInterlockedFlushSList" | "ExInterlockedFlushSList" | "InterlockedFlushSList" => ExpInterlockedFlushSList,
        "ExQueryDepthSList" => ExQueryDepthSList,
        "InitializeSListHead" | "ExInitializeSListHead" | "RtlInitializeSListHead" => InitializeSListHead,

        // --- interlocked doubly-linked lists ----------------------------------
        "ExInterlockedInsertTailList" | "ExfInterlockedInsertTailList" => ExInterlockedInsertTailList,
        "ExInterlockedInsertHeadList" | "ExfInterlockedInsertHeadList" => ExInterlockedInsertHeadList,
        "ExInterlockedRemoveHeadList" | "ExfInterlockedRemoveHeadList" => ExInterlockedRemoveHeadList,
        "ExInterlockedRemoveTailList" | "ExfInterlockedRemoveTailList" => ExInterlockedRemoveTailList,
        // Singly-linked (SINGLE_LIST_ENTRY) variants.
        "ExInterlockedPushEntryList" | "ExfInterlockedPushEntryList" => ExInterlockedPushEntryList,
        "ExInterlockedPopEntryList" | "ExfInterlockedPopEntryList" => ExInterlockedPopEntryList,
        "ExInterlockedAddLargeInteger" | "ExInterlockedAddLargeStatistic" => ExInterlockedAddLargeInteger,
        "ExInterlockedAddUlong" => ExInterlockedAddUlong,
        // x86-only exports that an x64 driver never imports, kept for the
        // surface listing and for hand-written test drivers.
        "InterlockedIncrement" => InterlockedIncrement,
        "InterlockedDecrement" => InterlockedDecrement,
        "InterlockedExchange" => InterlockedExchange,
        "InterlockedCompareExchange" => InterlockedCompareExchange,
    }
}

pub const SURFACE: &[&str] = handlers().names;

pub fn has_handler(symbol: &str) -> bool {
    handlers().find(symbol).is_some()
}

fn ExAllocatePool2(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let flags = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    let tag = api_try!(emu, call.arg(emu, 2));
    const POOL_FLAG_UNINITIALIZED: u64 = 0x2;
    let ptr = emu.kernel_alloc(
        Region::Slab,
        size,
        &tag_name(tag),
        symbol,
        flags & POOL_FLAG_UNINITIALIZED == 0,
    );
    call.set_return(emu, ptr);
}

fn ExAllocatePoolWithTag(emu: &mut Emu, symbol: &str, zero: bool) {
    let call = WinApi(Stdcall);
    let size = api_try!(emu, call.arg(emu, 1));
    let tag = api_try!(emu, call.arg(emu, 2));
    let ptr = emu.kernel_alloc(Region::Slab, size, &tag_name(tag), symbol, zero);
    call.set_return(emu, ptr);
}

fn ExAllocatePool(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let size = api_try!(emu, call.arg(emu, 1));
    let ptr = emu.kernel_alloc(Region::Slab, size, "pool-none", symbol, false);
    call.set_return(emu, ptr);
}

fn ExFreePool(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let ptr = api_try!(emu, call.arg(emu, 0));
    emu.kernel_free(ptr, symbol);
    call.set_return(emu, 0);
}

fn MmAllocateNonCachedMemory(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let size = api_try!(emu, call.arg(emu, 0));
    let ptr = emu.kernel_alloc(Region::Pages, size, "contiguous", symbol, true);
    call.set_return(emu, ptr);
}

fn MmFreeNonCachedMemory(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let ptr = api_try!(emu, call.arg(emu, 0));
    emu.kernel_free(ptr, symbol);
}

fn MmAllocateMappingAddress(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let size = api_try!(emu, call.arg(emu, 0));
    let ptr = emu.kernel_alloc(Region::Pages, size, "mapping-address", symbol, true);
    call.set_return(emu, ptr);
}

fn HalAllocateCommonBuffer(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let size = api_try!(emu, call.arg(emu, 1));
    let logical = api_try!(emu, call.arg(emu, 2));
    let ptr = emu.kernel_alloc(Region::Pages, size, "common-buffer", symbol, true);
    if logical != 0 {
        emu.maps.write_qword(logical, ptr & 0xffff_ffff);
    }
    call.set_return(emu, ptr);
}

fn HalFreeCommonBuffer(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let ptr = api_try!(emu, call.arg(emu, 2));
    emu.kernel_free(ptr, symbol);
}

fn ExInitializeNPagedLookasideList(emu: &mut Emu, symbol: &str) {
    api_try!(emu, init_lookaside(emu, symbol, false));
}

fn ExInitializePagedLookasideList(emu: &mut Emu, symbol: &str) {
    api_try!(emu, init_lookaside(emu, symbol, true));
}

fn ExInitializeLookasideListEx(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    // (Lookaside, Allocate, Free, PoolType, Flags, Size, Tag, Depth)
    let l = api_try!(emu, call.arg(emu, 0));
    let allocate = api_try!(emu, call.arg(emu, 1));
    let free = api_try!(emu, call.arg(emu, 2));
    let pool_type = api_try!(emu, call.arg(emu, 3));
    let size = api_try!(emu, call.arg(emu, 5));
    let tag = api_try!(emu, call.arg(emu, 6));
    emu.maps.write_bytes(l, &[0u8; LOOKASIDE_SIZE as usize]);
    emu.maps.write_qword(l + 8, 1);
    emu.maps.write_word(l + LOOKASIDE_DEPTH, 4);
    emu.maps.write_word(l + LOOKASIDE_MAX_DEPTH, 256);
    emu.maps.write_dword(l + LOOKASIDE_TYPE, pool_type as u32);
    emu.maps.write_dword(l + LOOKASIDE_TAG, tag as u32);
    emu.maps.write_dword(l + LOOKASIDE_SIZE_FIELD, size as u32);
    let a = if allocate != 0 {
        allocate
    } else {
        emu.kernel_stub_for("ExAllocatePoolWithTag").unwrap_or(0)
    };
    let f = if free != 0 {
        free
    } else {
        emu.kernel_stub_for("ExFreePool").unwrap_or(0)
    };
    emu.maps.write_qword(l + LOOKASIDE_ALLOCATE, a);
    emu.maps.write_qword(l + LOOKASIDE_FREE, f);
    call.set_return(emu, 0);
}

fn ExDeleteNPagedLookasideList(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    // Entries parked on the SList are returned to the pool.
    let l = api_try!(emu, call.arg(emu, 0));
    loop {
        let e = memory_try!(emu, slist_pop(emu, l + LOOKASIDE_LIST_HEAD));
        if e == 0 {
            break;
        }
        emu.kernel_free(e, symbol);
    }
    call.set_return(emu, 0);
}

fn ExAllocateFromNPagedLookasideList(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let l = api_try!(emu, call.arg(emu, 0));
    let mut e = memory_try!(emu, slist_pop(emu, l + LOOKASIDE_LIST_HEAD));
    if e == 0 {
        let size = memory_try!(emu, read_dword, l, LOOKASIDE_SIZE_FIELD) as u64;
        let tag = memory_try!(emu, read_dword, l, LOOKASIDE_TAG) as u64;
        e = emu.kernel_alloc(Region::Slab, size, &tag_name(tag), symbol, false);
    }
    call.set_return(emu, e);
}

fn ExFreeToNPagedLookasideList(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let l = api_try!(emu, call.arg(emu, 0));
    let e = api_try!(emu, call.arg(emu, 1));
    let depth = memory_try!(emu, slist_depth(emu, l + LOOKASIDE_LIST_HEAD));
    let max = memory_try!(emu, read_word, l, LOOKASIDE_DEPTH);
    if depth < max {
        memory_try!(emu, slist_push(emu, l + LOOKASIDE_LIST_HEAD, e));
    } else {
        emu.kernel_free(e, symbol);
    }
    call.set_return(emu, 0);
}

fn ExpInterlockedPushEntrySList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let entry = api_try!(emu, call.arg(emu, 1));
    let old = memory_try!(emu, slist_push(emu, head, entry));
    call.set_return(emu, old);
}

fn ExpInterlockedPopEntrySList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let e = memory_try!(emu, slist_pop(emu, head));
    call.set_return(emu, e);
}

fn ExpInterlockedFlushSList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let first = memory_try!(emu, slist_first(emu, head));
    memory_try!(emu, slist_set(emu, head, 0, 0));
    call.set_return(emu, first);
}

fn ExQueryDepthSList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let d = memory_try!(emu, slist_depth(emu, head));
    call.set_return(emu, d as u64);
}

fn InitializeSListHead(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    emu.maps.write_qword(head, 0);
    emu.maps.write_qword(head + 8, 1);
    call.set_return(emu, 0);
}

fn ExInterlockedInsertTailList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let entry = api_try!(emu, call.arg(emu, 1));
    let old = memory_try!(emu, list_insert_tail(emu, head, entry));
    call.set_return(emu, old);
}

fn ExInterlockedInsertHeadList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let entry = api_try!(emu, call.arg(emu, 1));
    let old = memory_try!(emu, list_insert_head(emu, head, entry));
    call.set_return(emu, old);
}

fn ExInterlockedRemoveHeadList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let e = memory_try!(emu, list_remove_head(emu, head));
    call.set_return(emu, e);
}

fn ExInterlockedRemoveTailList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let e = memory_try!(emu, list_remove_tail(emu, head));
    call.set_return(emu, e);
}

fn ExInterlockedPushEntryList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let entry = api_try!(emu, call.arg(emu, 1));
    let old = memory_try!(emu, emu.maps.read_qword(head));
    memory_try!(emu, write_links(emu, &[(entry, old), (head, entry)]));
    call.set_return(emu, old);
}

fn ExInterlockedPopEntryList(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let head = api_try!(emu, call.arg(emu, 0));
    let first = memory_try!(emu, emu.maps.read_qword(head));
    if first != 0 {
        let rip = emu.pc();
        emu.kernel_guard_access(rip, first, 8, false);
        let next = memory_try!(emu, emu.maps.read_qword(first));
        if !emu.maps.write_qword(head, next) {
            return memory_fault(emu);
        }
    }
    call.set_return(emu, first);
}

fn ExInterlockedAddLargeInteger(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let addend = api_try!(emu, call.arg(emu, 0));
    let inc = api_try!(emu, call.arg(emu, 1));
    let old = memory_try!(emu, emu.maps.read_qword(addend));
    if !emu.maps.write_qword(addend, old.wrapping_add(inc)) {
        return memory_fault(emu);
    }
    call.set_return(emu, old);
}

fn ExInterlockedAddUlong(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let addend = api_try!(emu, call.arg(emu, 0));
    let inc = api_try!(emu, call.arg_u32(emu, 1));
    let old = memory_try!(emu, emu.maps.read_dword(addend));
    if !emu.maps.write_dword(addend, old.wrapping_add(inc)) {
        return memory_fault(emu);
    }
    call.set_return(emu, old as u64);
}

fn InterlockedIncrement(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let p = api_try!(emu, call.arg(emu, 0));
    let v = memory_try!(emu, emu.maps.read_dword(p)).wrapping_add(1);
    if !emu.maps.write_dword(p, v) {
        return memory_fault(emu);
    }
    call.set_return(emu, v as u64);
}

fn InterlockedDecrement(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let p = api_try!(emu, call.arg(emu, 0));
    let v = memory_try!(emu, emu.maps.read_dword(p)).wrapping_sub(1);
    if !emu.maps.write_dword(p, v) {
        return memory_fault(emu);
    }
    call.set_return(emu, v as u64);
}

fn InterlockedExchange(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let p = api_try!(emu, call.arg(emu, 0));
    let v = api_try!(emu, call.arg_u32(emu, 1));
    let old = memory_try!(emu, emu.maps.read_dword(p));
    if !emu.maps.write_dword(p, v) {
        return memory_fault(emu);
    }
    call.set_return(emu, old as u64);
}

fn InterlockedCompareExchange(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let p = api_try!(emu, call.arg(emu, 0));
    let v = api_try!(emu, call.arg_u32(emu, 1));
    let cmp = api_try!(emu, call.arg_u32(emu, 2));
    let old = memory_try!(emu, emu.maps.read_dword(p));
    if old == cmp && !emu.maps.write_dword(p, v) {
        return memory_fault(emu);
    }
    call.set_return(emu, old as u64);
}
