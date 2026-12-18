//! The regular x64 process heap and the smaller header used during guest loader startup.

use super::layout::check_header;
use crate::err::MwemuError;
use crate::maps::mem64::Mem64;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::windows::constants::memory::*;

pub const HEADER_SIZE: u64 = 0x800;

const SEGMENT_SIGNATURE: u64 = 0x010;
const SEGMENT_FLAGS: u64 = 0x014;
const HEAP: u64 = 0x028;
const BASE_ADDRESS: u64 = 0x030;
const NUMBER_OF_PAGES: u64 = 0x038;
const FIRST_ENTRY: u64 = 0x040;
const LAST_VALID_ENTRY: u64 = 0x048;

const FLAGS: u64 = 0x070;
const FORCE_FLAGS: u64 = 0x074;
const ENCODE_FLAG_MASK: u64 = 0x07c;
const ENCODING: u64 = 0x080;
const VIRTUAL_MEMORY_THRESHOLD: u64 = 0x094;
const SIGNATURE: u64 = 0x098;
const TOTAL_FREE_SIZE: u64 = 0x0c0;
const MAXIMUM_ALLOCATION_SIZE: u64 = 0x0c8;
const PROCESS_HEAPS_LIST_INDEX: u64 = 0x0d0;

const VIRTUAL_ALLOCATED_BLOCKS: u64 = 0x110;
const SEGMENT_LIST_WIN10: u64 = 0x120;
const SEGMENT_LIST_WIN11: u64 = 0x138;
const FREE_LISTS_WIN10: u64 = 0x158;
const LOCK_VARIABLE_WIN10: u64 = 0x168;
const FRONT_END_HEAP: u64 = 0x1a0;
const FRONT_END_HEAP_TYPE: u64 = 0x1ac;
const BLOCKS_INDEX: u64 = 0x2c0;
const VIRTUAL_MEMORY_THRESHOLD_WIN11: u64 = 0x384;
const FREE_LISTS_WIN11: u64 = 0x3d8;
const LOCK_VARIABLE_WIN11: u64 = 0x480;

fn write_segment(mem: &mut Mem64, signature: u32, header_size: u64) {
    let base = mem.get_base();
    let size = mem.size() as u64;
    mem.write_dword(base + SEGMENT_SIGNATURE, signature);
    mem.write_qword(base + HEAP, base);
    mem.write_qword(base + BASE_ADDRESS, base);
    mem.write_dword(base + NUMBER_OF_PAGES, (size / PAGE_SIZE) as u32);
    mem.write_qword(base + FIRST_ENTRY, base + header_size);
    mem.write_qword(base + LAST_VALID_ENTRY, base + size);
    mem.write_dword(base + SIGNATURE, HEAP_SIGNATURE);
}

fn write_empty_list(mem: &mut Mem64, offset: u64) {
    let head = mem.get_base() + offset;
    mem.write_qword(head, head);
    mem.write_qword(head + size_of::<u64>() as u64, head);
}

pub fn initialize(mem: &mut Mem64) -> Result<(), MwemuError> {
    const FREE_LIST_STORAGE: u64 = 0x400;
    const LOCK_STORAGE: u64 = 0x500;
    const LFH_STORAGE: u64 = 0x600;
    const MAX_ALLOCATION: u64 = 0x7fff_efff_fffe;

    check_header(mem, HEADER_SIZE)?;
    let base = mem.get_base();
    let size = mem.size() as u64;
    write_segment(mem, HEAP_SEGMENT_SIGNATURE, HEADER_SIZE);
    mem.write_dword(base + SEGMENT_FLAGS, 0);
    mem.write_dword(base + FLAGS, 0);
    mem.write_dword(base + FORCE_FLAGS, 0);
    mem.write_dword(base + ENCODE_FLAG_MASK, HEAP_ENTRY_ENCODED);
    mem.write_bytes(base + ENCODING, &HEAP_ENTRY_KEY);
    mem.write_dword(
        base + VIRTUAL_MEMORY_THRESHOLD,
        HEAP_VIRTUAL_MEMORY_THRESHOLD,
    );
    mem.write_word(
        base + VIRTUAL_MEMORY_THRESHOLD_WIN11,
        HEAP_VIRTUAL_MEMORY_THRESHOLD as u16,
    );
    mem.write_qword(base + TOTAL_FREE_SIZE, size - HEADER_SIZE);
    mem.write_qword(base + MAXIMUM_ALLOCATION_SIZE, MAX_ALLOCATION);
    mem.write_word(base + PROCESS_HEAPS_LIST_INDEX, 1);

    // Keep both layouts populated. The newer FreeLists field is a pointer.
    for offset in [
        VIRTUAL_ALLOCATED_BLOCKS,
        SEGMENT_LIST_WIN10,
        SEGMENT_LIST_WIN11,
        FREE_LISTS_WIN10,
    ] {
        write_empty_list(mem, offset);
    }
    mem.write_qword(base + FREE_LISTS_WIN11, base + FREE_LIST_STORAGE);
    mem.write_qword(base + LOCK_VARIABLE_WIN10, base + LOCK_STORAGE);
    mem.write_qword(base + LOCK_VARIABLE_WIN11, base + LOCK_STORAGE);
    mem.write_qword(base + FRONT_END_HEAP, base + LFH_STORAGE);
    mem.write_byte(base + FRONT_END_HEAP_TYPE, HEAP_LOW_FRAGMENTATION);
    let mut buckets = [0; 32];
    buckets[0] = HEAP_BUCKET_COUNT;
    mem.write_bytes(base + BLOCKS_INDEX, &buckets);
    Ok(())
}

/// Guest ntdll initializes the rest of the heap during LdrInitializeThunk.
pub fn initialize_bootstrap(mem: &mut Mem64) -> Result<(), MwemuError> {
    const SEGMENT_MARKER: u32 = 0xfeed_feed;
    const MAX_ALLOCATION: u64 = 0x7fff_efff_ffff;
    const EMPTY_LISTS: [u64; 6] = [0x018, 0x060, 0x0e8, 0x108, 0x118, 0x148];
    const UCR_LIST: u64 = 0x138;
    const LOCK_POINTERS: [u64; 2] = [0x158, 0x160];
    const HEADER_SIZE: u64 = 0x200;
    const UCR_STORAGE: u64 = 0x300;
    const LOCK_STORAGE: u64 = 0x400;
    const LOCK_COUNT: u64 = size_of::<u64>() as u64;

    // The bootstrap segment ends before its UCR and lock storage.
    check_header(mem, LOCK_STORAGE + LOCK_COUNT + size_of::<u32>() as u64)?;
    let base = mem.get_base();
    write_segment(mem, SEGMENT_MARKER, HEADER_SIZE);
    mem.write_dword(base + FLAGS, HEAP_GROWABLE);
    mem.write_qword(base + MAXIMUM_ALLOCATION_SIZE, MAX_ALLOCATION);
    for offset in EMPTY_LISTS {
        write_empty_list(mem, offset);
    }
    write_empty_list(mem, UCR_STORAGE);
    mem.write_qword(base + UCR_LIST, base + UCR_STORAGE);
    let lock = base + LOCK_STORAGE;
    mem.write_dword(lock + LOCK_COUNT, u32::MAX);
    for offset in LOCK_POINTERS {
        mem.write_qword(base + offset, lock);
    }
    Ok(())
}
