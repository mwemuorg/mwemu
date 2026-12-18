//! Header for the x86 process heap. Both FreeLists layouts contain empty lists.

use super::layout::check_header;
use crate::err::MwemuError;
use crate::maps::mem64::Mem64;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::windows::constants::memory::*;

pub const HEADER_SIZE: u64 = 0x400;

const SEGMENT_SIGNATURE: u64 = 0x008;
const SEGMENT_FLAGS: u64 = 0x00c;
const HEAP: u64 = 0x018;
const BASE_ADDRESS: u64 = 0x01c;
const NUMBER_OF_PAGES: u64 = 0x020;
const FIRST_ENTRY: u64 = 0x024;
const LAST_VALID_ENTRY: u64 = 0x028;

const FLAGS: u64 = 0x040;
const FORCE_FLAGS: u64 = 0x044;
const ENCODE_FLAG_MASK: u64 = 0x04c;
const ENCODING: u64 = 0x050;
const VIRTUAL_MEMORY_THRESHOLD: u64 = 0x05c;
const SIGNATURE: u64 = 0x060;
const TOTAL_FREE_SIZE: u64 = 0x074;
const MAXIMUM_ALLOCATION_SIZE: u64 = 0x078;
const PROCESS_HEAPS_LIST_INDEX: u64 = 0x07c;

const SEGMENT_LIST: u64 = 0x0a4;
const FREE_LISTS_WIN10: u64 = 0x0c0;
const LOCK_VARIABLE_WIN10: u64 = 0x0c8;
const FRONT_END_HEAP: u64 = 0x0f0;
const FRONT_END_HEAP_TYPE: u64 = 0x0f8;
const BLOCKS_INDEX: u64 = 0x150;
const FREE_LISTS_WIN11: u64 = 0x1ac;
const LOCK_VARIABLE_WIN11: u64 = 0x24c;

const LFH_STORAGE: u64 = 0x200;
const LOCK_STORAGE: u64 = 0x300;
const LOCK_COUNT: u64 = size_of::<u32>() as u64;
const MAX_ALLOCATION: u32 = 0x7fff_effe;

pub fn initialize(mem: &mut Mem64) -> Result<(), MwemuError> {
    check_header(mem, HEADER_SIZE)?;
    let base = mem.get_base();
    let size = mem.size() as u64;
    let end = base
        .checked_add(size)
        .and_then(|end| u32::try_from(end).ok())
        .ok_or_else(|| MwemuError::new("heap exceeds x86 address space"))?;
    mem.write_dword(base + SEGMENT_SIGNATURE, HEAP_SEGMENT_SIGNATURE);
    mem.write_dword(base + SEGMENT_FLAGS, 0);
    mem.write_dword(base + HEAP, base as u32);
    mem.write_dword(base + BASE_ADDRESS, base as u32);
    mem.write_dword(base + NUMBER_OF_PAGES, (size / PAGE_SIZE) as u32);
    mem.write_dword(base + FIRST_ENTRY, (base + HEADER_SIZE) as u32);
    mem.write_dword(base + LAST_VALID_ENTRY, end);

    mem.write_dword(base + FLAGS, 0);
    mem.write_dword(base + FORCE_FLAGS, 0);
    mem.write_dword(base + ENCODE_FLAG_MASK, HEAP_ENTRY_ENCODED);
    mem.write_bytes(base + ENCODING, &HEAP_ENTRY_KEY[..size_of::<u64>()]);
    mem.write_dword(
        base + VIRTUAL_MEMORY_THRESHOLD,
        HEAP_VIRTUAL_MEMORY_THRESHOLD,
    );
    mem.write_dword(base + SIGNATURE, HEAP_SIGNATURE);
    mem.write_dword(base + TOTAL_FREE_SIZE, (size - HEADER_SIZE) as u32);
    mem.write_dword(base + MAXIMUM_ALLOCATION_SIZE, MAX_ALLOCATION);
    mem.write_word(base + PROCESS_HEAPS_LIST_INDEX, 1);

    for offset in [SEGMENT_LIST, FREE_LISTS_WIN10, FREE_LISTS_WIN11] {
        let head = base + offset;
        mem.write_dword(head, head as u32);
        mem.write_dword(head + size_of::<u32>() as u64, head as u32);
    }
    let lock = base + LOCK_STORAGE;
    mem.write_dword(base + LOCK_VARIABLE_WIN10, lock as u32);
    mem.write_dword(base + LOCK_VARIABLE_WIN11, lock as u32);
    mem.write_dword(lock + LOCK_COUNT, u32::MAX);
    mem.write_dword(base + FRONT_END_HEAP, (base + LFH_STORAGE) as u32);
    mem.write_byte(base + FRONT_END_HEAP_TYPE, HEAP_LOW_FRAGMENTATION);
    mem.write_byte(base + BLOCKS_INDEX, HEAP_BUCKET_COUNT);
    Ok(())
}
