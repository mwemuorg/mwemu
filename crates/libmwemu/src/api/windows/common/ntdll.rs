use std::mem::offset_of;

use crc32fast::Hasher;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu;
use crate::emu::object_handle::NativeObject;
use crate::kernel::windows::structs::NT_BUILD_NUMBER;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{pointer_size, read_array, read_guest_bytes, read_pointer};
use crate::winapi::common::process::query_current_process;
use crate::winapi::common::shell_strings::map_unit_case;
use crate::winapi::common::{heap, memory, security};
use crate::winapi::registry;
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::system::*;
use crate::windows::structures::{Peb, Peb64, PebLdrData, PebLdrData64};

// Counted strings reserve one code unit for the terminator in a USHORT capacity.
const ANSI_STRING_MAX_BYTES: u16 = u16::MAX;
const UNICODE_STRING_MAX_BYTES: u16 = u16::MAX - 1;
const STRING_LENGTH_OFFSET: usize = 0;
const STRING_CAPACITY_OFFSET: usize = 2;
const STRING_BUFFER_OFFSET_32: usize = 4;
const STRING_BUFFER_OFFSET_64: usize = 8;
const STRING_HEADER_SIZE_32: usize = 8;
const STRING_HEADER_SIZE_64: usize = 16;

pub(crate) fn protect_to_rwx(protect_value: u32) -> (bool, bool, bool) {
    let can_read = (protect_value
        & (PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY))
        != 0;

    let can_write = (protect_value
        & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY))
        != 0;

    let can_execute = (protect_value
        & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY))
        != 0;

    (can_read, can_write, can_execute)
}

pub(crate) fn memset(emu: &mut emu::Emu, ptr: u64, byte: u64, count: u64) {
    log_api!(emu, "ptr=0x{:x} byte={} count={}", ptr, byte, count);
    emu.maps.memset(ptr, byte as u8, count as usize);
}

pub(crate) fn memcpy(emu: &mut emu::Emu, dst: u64, src: u64, sz: usize) -> bool {
    log_api!(emu, "destination=0x{:x} <- 0x{:x} {}", dst, src, sz);
    emu.maps.memcpy(dst, src, sz)
}

const COMPRESSION_ENGINE_MASK: u16 = 0xFF00;

pub(crate) fn lznt1_decompress(input: &[u8], max_output: usize) -> Option<Vec<u8>> {
    if input.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(max_output.min(65536));
    let mut pos = 0;

    while pos + 2 <= input.len() {
        let header = u16::from_le_bytes([input[pos], input[pos + 1]]);
        pos += 2;

        if header == 0 {
            break;
        }

        let chunk_len = (header & 0x0FFF) as usize + 1;
        let is_compressed = (header & 0x8000) != 0;

        if pos + chunk_len > input.len() {
            return None;
        }

        if !is_compressed {
            if out.len() + chunk_len > max_output {
                return None;
            }
            out.extend_from_slice(&input[pos..pos + chunk_len]);
            pos += chunk_len;
            continue;
        }

        let chunk_end = pos + chunk_len;
        let chunk_start_out = out.len();

        while pos < chunk_end && out.len() < max_output {
            if pos >= input.len() {
                return None;
            }
            let flags = input[pos];
            pos += 1;

            for bit in 0..8u8 {
                if pos >= chunk_end || out.len() >= max_output {
                    break;
                }

                if (flags >> bit) & 1 == 0 {
                    out.push(input[pos]);
                    pos += 1;
                } else {
                    if pos + 2 > input.len() {
                        return None;
                    }
                    let tag = u16::from_le_bytes([input[pos], input[pos + 1]]);
                    pos += 2;

                    let cur_pos = out.len() - chunk_start_out;
                    let shift = if cur_pos <= 0x10 {
                        12
                    } else if cur_pos <= 0x20 {
                        11
                    } else if cur_pos <= 0x40 {
                        10
                    } else if cur_pos <= 0x80 {
                        9
                    } else if cur_pos <= 0x100 {
                        8
                    } else if cur_pos <= 0x200 {
                        7
                    } else if cur_pos <= 0x400 {
                        6
                    } else if cur_pos <= 0x800 {
                        5
                    } else {
                        4
                    };

                    let len_mask = (1u16 << shift) - 1;
                    let length = ((tag & len_mask) + 3) as usize;
                    let offset = ((tag >> shift) + 1) as usize;

                    if offset > out.len() - chunk_start_out {
                        return None;
                    }

                    for _ in 0..length {
                        if out.len() >= max_output {
                            break;
                        }
                        let src_idx = out.len() - offset;
                        let b = out[src_idx];
                        out.push(b);
                    }
                }
            }
        }

        pos = chunk_end;
    }

    Some(out)
}

pub(crate) fn xpress_decompress(input: &[u8], max_output: usize) -> Option<Vec<u8>> {
    if input.len() < 4 {
        return None;
    }
    let mut out = Vec::with_capacity(max_output.min(65536));
    let mut pos = 0;

    while pos < input.len() && out.len() < max_output {
        if pos + 4 > input.len() {
            break;
        }
        let indicator =
            u32::from_le_bytes([input[pos], input[pos + 1], input[pos + 2], input[pos + 3]]);
        pos += 4;

        for bit_idx in 0..32 {
            if pos >= input.len() || out.len() >= max_output {
                break;
            }
            if (indicator >> bit_idx) & 1 == 0 {
                out.push(input[pos]);
                pos += 1;
            } else {
                if pos + 2 > input.len() {
                    return Some(out);
                }
                let hint = u16::from_le_bytes([input[pos], input[pos + 1]]);
                pos += 2;

                let offset = ((hint >> 3) as usize) + 1;
                let mut length = (hint & 7) as usize;

                if length == 7 {
                    if pos >= input.len() {
                        return Some(out);
                    }
                    let extra = input[pos] as usize;
                    pos += 1;
                    if extra == 255 {
                        if pos + 2 > input.len() {
                            return Some(out);
                        }
                        let len16 = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
                        pos += 2;
                        if len16 == 0 {
                            if pos + 4 > input.len() {
                                return Some(out);
                            }
                            length = u32::from_le_bytes([
                                input[pos],
                                input[pos + 1],
                                input[pos + 2],
                                input[pos + 3],
                            ]) as usize;
                            pos += 4;
                        } else {
                            length = len16;
                        }
                    } else {
                        length = extra + 7;
                    }
                }
                length += 3;

                if offset > out.len() {
                    return None;
                }
                for i in 0..length {
                    if out.len() >= max_output {
                        break;
                    }
                    let src = out.len() - offset;
                    let b = out[src + (i % offset)];
                    out.push(b);
                }
            }
        }
    }
    Some(out)
}

// MS-XCA 2.2.4. The stream is MSB-first within little-endian words.
// Length extensions live at the input cursor, beyond the prefetched bits.
const XPRESS_CODE_BITS: u32 = 15;
const XPRESS_TABLE_BYTES: usize = 256;
const XPRESS_BLOCK: usize = 64 * 1024;

struct XpressBits<'a> {
    rest: &'a [u8],
    bits: u32,
    available: u32,
}

impl<'a> XpressBits<'a> {
    fn new(input: &'a [u8]) -> Option<Self> {
        let (words, rest) = input.split_first_chunk::<4>()?;
        Some(Self {
            rest,
            bits: u32::from_le_bytes(*words).rotate_left(16),
            available: u32::BITS,
        })
    }

    fn take(&mut self, count: u32) -> Option<usize> {
        if count == 0 {
            return Some(0);
        }
        let value = self.bits >> (u32::BITS - count);
        self.bits <<= count;
        self.available -= count;
        if self.available < u16::BITS {
            let (word, rest) = self.rest.split_first_chunk::<2>()?;
            self.rest = rest;
            self.bits |= (u16::from_le_bytes(*word) as u32) << (u16::BITS - self.available);
            self.available += u16::BITS;
        }
        Some(value as usize)
    }

    fn match_length(&mut self, short: usize) -> Option<usize> {
        const ESCAPE: usize = 15;
        let length = if short != ESCAPE {
            short
        } else {
            let (&byte, rest) = self.rest.split_first()?;
            self.rest = rest;
            if byte != u8::MAX {
                ESCAPE + byte as usize
            } else {
                let (word, rest) = self.rest.split_first_chunk::<2>()?;
                self.rest = rest;
                let mut length = u16::from_le_bytes(*word) as usize;
                if length == 0 {
                    let (long, rest) = self.rest.split_first_chunk::<4>()?;
                    self.rest = rest;
                    length = u32::from_le_bytes(*long) as usize;
                }
                if length < ESCAPE {
                    return None;
                }
                length
            }
        };
        length.checked_add(3)
    }
}

pub(crate) fn xpress_huff_decompress(mut input: &[u8], max_output: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(max_output.min(XPRESS_BLOCK));
    let mut table = vec![0u16; 1 << XPRESS_CODE_BITS];
    while out.len() < max_output {
        let (lengths, data) = input.split_first_chunk::<XPRESS_TABLE_BYTES>()?;
        let mut bits = XpressBits::new(data)?;
        let mut next = 0;
        for width in 1..=XPRESS_CODE_BITS {
            for symbol in 0..2 * XPRESS_TABLE_BYTES {
                let length = (lengths[symbol / 2] >> (4 * (symbol % 2))) & 0xf;
                if length as u32 == width {
                    let end = next + (1 << (XPRESS_CODE_BITS - width));
                    table
                        .get_mut(next..end)?
                        .fill(((length as u16) << 9) | symbol as u16);
                    next = end;
                }
            }
        }
        if next == 0 {
            return None;
        }
        let end = out.len().saturating_add(XPRESS_BLOCK).min(max_output);
        while out.len() < end {
            let prefix = (bits.bits >> (u32::BITS - XPRESS_CODE_BITS)) as usize;
            if prefix >= next {
                return None;
            }
            let entry = table[prefix];
            bits.take((entry >> 9) as u32)?;
            let symbol = (entry & 0x1ff) as usize;
            if symbol < 256 {
                out.push(symbol as u8);
                continue;
            }
            let token = symbol - 256;
            let length = bits.match_length(token & 0xf)?;
            let width = (token >> 4) as u32;
            let distance = (1 << width) + bits.take(width)?;
            if distance > out.len() || length > max_output - out.len() {
                return None;
            }
            for _ in 0..length {
                out.push(out[out.len() - distance]);
            }
        }
        input = bits.rest;
    }
    Some(out)
}

pub(crate) fn rtl_decompress_buffer(
    emu: &mut emu::Emu,
    compression_format: u16,
    uncompressed_buffer: u64,
    uncompressed_buffer_size: u64,
    compressed_buffer: u64,
    compressed_buffer_size: u64,
    final_uncompressed_size_ptr: u64,
) -> u64 {
    let fmt = compression_format & !COMPRESSION_ENGINE_MASK;

    if compressed_buffer_size > emu.maps.max_alloc_size
        || uncompressed_buffer_size > emu.maps.max_alloc_size
    {
        return STATUS_NO_MEMORY;
    }
    if final_uncompressed_size_ptr == 0
        || !emu
            .maps
            .validate_write_range(final_uncompressed_size_ptr, 4)
        || !emu
            .maps
            .validate_write_range(uncompressed_buffer, uncompressed_buffer_size)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(compressed_data) =
        read_guest_bytes(emu, compressed_buffer, compressed_buffer_size as usize)
    else {
        return STATUS_ACCESS_VIOLATION;
    };

    let result = match fmt {
        COMPRESSION_FORMAT_LZNT1 => {
            log_api!(
                emu,
                "LZNT1 src=0x{:x}({}) dst=0x{:x}({})",
                compressed_buffer,
                compressed_buffer_size,
                uncompressed_buffer,
                uncompressed_buffer_size
            );
            lznt1_decompress(&compressed_data, uncompressed_buffer_size as usize)
        }
        COMPRESSION_FORMAT_XPRESS => {
            log_api!(
                emu,
                "Xpress src=0x{:x}({}) dst=0x{:x}({})",
                compressed_buffer,
                compressed_buffer_size,
                uncompressed_buffer,
                uncompressed_buffer_size
            );
            xpress_decompress(&compressed_data, uncompressed_buffer_size as usize)
        }
        COMPRESSION_FORMAT_XPRESS_HUFF => {
            log_api!(
                emu,
                "XpressHuff src=0x{:x}({}) dst=0x{:x}({})",
                compressed_buffer,
                compressed_buffer_size,
                uncompressed_buffer,
                uncompressed_buffer_size
            );
            xpress_huff_decompress(&compressed_data, uncompressed_buffer_size as usize)
        }
        _ => {
            log_api!(emu, "unknown format 0x{:x}", compression_format);
            None
        }
    };

    match result {
        Some(decompressed) => {
            let written = decompressed.len().min(uncompressed_buffer_size as usize);
            if written != 0
                && !emu
                    .maps
                    .write_bytes(uncompressed_buffer, &decompressed[..written])
            {
                return STATUS_ACCESS_VIOLATION;
            }
            emu.maps
                .write_dword(final_uncompressed_size_ptr, written as u32);
            log_api!(
                emu,
                "decompressed {} -> {} bytes",
                compressed_buffer_size,
                written
            );
            STATUS_SUCCESS
        }
        None => {
            if final_uncompressed_size_ptr != 0 {
                emu.maps.write_dword(final_uncompressed_size_ptr, 0);
            }
            STATUS_BAD_COMPRESSION_BUFFER
        }
    }
}

const VER_CONDITION_MASK: u64 = 7;
const VER_NUM_BITS_PER_CONDITION: u32 = 3;

pub(crate) fn version_condition_mask(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let mut mask = call.arg_u64(emu, 0)?;
    let type_index = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let type_mask = call.arg_u32(emu, type_index)?;
    let condition = call.arg(emu, type_index + 1)? & VER_CONDITION_MASK;
    // The documented contract selects one OSVERSIONINFOEX member per call.
    if type_mask != 0 && condition != 0 {
        let member = type_mask.trailing_zeros();
        if member < u8::BITS {
            mask |= condition << (member * VER_NUM_BITS_PER_CONDITION);
        }
    }
    log_api!(
        emu,
        "type=0x{:x} condition={} => 0x{:x}",
        type_mask,
        condition,
        mask
    );
    Ok(ApiExit::Return64(mask))
}

fn counted_string_length(emu: &emu::Emu, source: u64, wide: bool) -> Option<(u16, bool)> {
    let unit_size = if wide {
        size_of::<u16>()
    } else {
        size_of::<u8>()
    };
    let capacity = if wide {
        UNICODE_STRING_MAX_BYTES
    } else {
        ANSI_STRING_MAX_BYTES
    };
    let limit = capacity as usize - unit_size;
    let mut length = 0;
    loop {
        let address = source.checked_add(length as u64)?;
        let unit = if wide {
            u16::from_le_bytes(read_array(emu, address)?)
        } else {
            emu.maps.read_byte(address)? as u16
        };
        if unit == 0 {
            return Some((length as u16, false));
        }
        if length == limit {
            return Some((limit as u16, true));
        }
        length += unit_size;
    }
}

fn initialize_counted_string(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    wide: bool,
    extended: bool,
) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let source = call.arg(emu, 1)?;
    let (length, too_long) = if source == 0 {
        (0, false)
    } else if let Some(length) = counted_string_length(emu, source, wide) {
        length
    } else {
        return Ok(ApiExit::bad_address(emu));
    };
    let status = if extended && too_long {
        STATUS_NAME_TOO_LONG
    } else {
        STATUS_SUCCESS
    };
    let mut header = [0; STRING_HEADER_SIZE_64];
    let (header_size, buffer_offset) = if emu.cfg.arch.is_64bits() {
        (STRING_HEADER_SIZE_64, STRING_BUFFER_OFFSET_64)
    } else {
        (STRING_HEADER_SIZE_32, STRING_BUFFER_OFFSET_32)
    };
    // Ex leaves a zero-length descriptor pointing at the source when it is too long.
    if source != 0 && status == STATUS_SUCCESS {
        let capacity = length + if wide { 2 } else { 1 };
        header[STRING_LENGTH_OFFSET..STRING_LENGTH_OFFSET + size_of::<u16>()]
            .copy_from_slice(&length.to_le_bytes());
        header[STRING_CAPACITY_OFFSET..STRING_CAPACITY_OFFSET + size_of::<u16>()]
            .copy_from_slice(&capacity.to_le_bytes());
    }
    let pointer_size = header_size - buffer_offset;
    header[buffer_offset..header_size].copy_from_slice(&source.to_le_bytes()[..pointer_size]);
    if destination == 0 || !emu.maps.write_bytes(destination, &header[..header_size]) {
        return Ok(ApiExit::bad_address(emu));
    }
    log_api!(
        emu,
        "destination=0x{:x} source=0x{:x} length={} status=0x{:x}",
        destination,
        source,
        length,
        status
    );
    if extended {
        return Ok(ApiExit::Return(status));
    }
    Ok(ApiExit::Void)
}

fn format_current_user_key_path(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let width = memory::pointer_size(emu);
    let text = format!(
        r"\REGISTRY\USER\{}",
        security::sid_string(&security::process_user_sid())
    );
    let bytes: Vec<_> = text
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let capacity = bytes.len() as u16;
    let status = if output == 0 || !emu.maps.validate_write_range(output, 2 * width) {
        STATUS_ACCESS_VIOLATION
    } else if let Some(buffer) = heap::allocate(emu, 0, capacity as u64, 0) {
        let mut descriptor = [0; STRING_HEADER_SIZE_64];
        descriptor[0..2].copy_from_slice(&(capacity - 2).to_le_bytes());
        descriptor[2..4].copy_from_slice(&capacity.to_le_bytes());
        descriptor[width as usize..2 * width as usize]
            .copy_from_slice(&buffer.to_le_bytes()[..width as usize]);
        if emu.maps.write_bytes(buffer, &bytes)
            && emu
                .maps
                .write_bytes(output, &descriptor[..2 * width as usize])
        {
            STATUS_SUCCESS
        } else {
            heap::heap_free(emu, 0, buffer);
            STATUS_ACCESS_VIOLATION
        }
    } else {
        STATUS_NO_MEMORY
    };
    log_api!(emu, "output=0x{:x}", output);
    Ok(ApiExit::Return(status))
}

pub(crate) fn free_counted_string(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let descriptor = call.arg(emu, 0)?;
    let width = memory::pointer_size(emu);
    if descriptor != 0 {
        let buffer = descriptor
            .checked_add(width)
            .and_then(|p| memory::read_pointer(emu, p));
        if let Some(buffer) = buffer
            && emu.maps.validate_write_range(descriptor, 2 * width)
        {
            if buffer != 0 {
                heap::heap_free(emu, 0, buffer);
            }
            emu.maps.write_bytes(
                descriptor,
                &[0; STRING_HEADER_SIZE_64][..2 * width as usize],
            );
        } else {
            return Ok(ApiExit::bad_address(emu));
        }
    }
    log_api!(emu, "descriptor=0x{:x}", descriptor);
    Ok(ApiExit::Void)
}

#[repr(C)]
pub(crate) struct ObjectAttributes<P> {
    pub length: u32,
    pub root: P,
    pub name: P,
    pub attributes: u32,
    pub descriptor: P,
    pub qos: P,
}

pub(crate) fn read_unicode_string(emu: &emu::Emu, descriptor: u64) -> Result<String, u64> {
    let words = read_counted_units(emu, descriptor)?;
    String::from_utf16(&words).map_err(|_| STATUS_OBJECT_NAME_INVALID)
}

fn read_counted_units(emu: &emu::Emu, descriptor: u64) -> Result<Vec<u16>, u64> {
    let width = pointer_size(emu);
    if descriptor == 0
        || !emu
            .maps
            .can_access_range(descriptor, (width * 2) as usize, Permission::READ)
    {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let len = emu
        .maps
        .read_word(descriptor)
        .ok_or(STATUS_ACCESS_VIOLATION)?;
    let max = emu
        .maps
        .read_word(descriptor + 2)
        .ok_or(STATUS_ACCESS_VIOLATION)?;
    if !len.is_multiple_of(2) || len > max {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if len == 0 {
        return Ok(Vec::new());
    }
    let buf = read_pointer(emu, descriptor + width).ok_or(STATUS_ACCESS_VIOLATION)?;
    if buf == 0 {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let bytes = read_guest_bytes(emu, buf, len as usize).ok_or(STATUS_ACCESS_VIOLATION)?;
    let words = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    Ok(words)
}

fn build_number(emu: &emu::Emu) -> u32 {
    emu.cfg
        .winver
        .as_deref()
        .and_then(|resolved| resolved.split('.').next()?.parse::<u32>().ok())
        .unwrap_or(u32::from(NT_BUILD_NUMBER))
}

const VERSION_HEADER: usize = 5 * size_of::<u32>();
const SERVICE_PACK_UNITS: usize = 128;
const EXTENDED_FIELDS: usize = 3 * size_of::<u16>() + 2;
const PRODUCT_TYPE: usize = 3 * size_of::<u16>();
const VER_PLATFORM_WIN32_NT: u32 = 2;
const VER_NT_WORKSTATION: u8 = 1;

const MAJOR_VERSION: u32 = 10;
const MINOR_VERSION: u32 = 0;

fn basic_version_size(wide: bool) -> usize {
    VERSION_HEADER
        + SERVICE_PACK_UNITS
            * if wide {
                size_of::<u16>()
            } else {
                size_of::<u8>()
            }
}

fn version_matches(info: &[u8], mask: u32, conditions: u64, build: u32) -> Result<bool, u64> {
    let basic = info.len() - EXTENDED_FIELDS;
    let field = |offset: usize| {
        u32::from_le_bytes([
            info[offset],
            info[offset + 1],
            info[offset + 2],
            info[offset + 3],
        ])
    };
    let word =
        |offset: usize| u16::from_le_bytes([info[basic + offset], info[basic + offset + 1]]) as u32;
    let op = |member: u32| {
        ((conditions >> (member.trailing_zeros() * VER_NUM_BITS_PER_CONDITION))
            & VER_CONDITION_MASK) as u32
    };
    let compare = |value: u32, expected: u32, operation: u32| match operation {
        VER_EQUAL => Ok(value == expected),
        VER_GREATER => Ok(value > expected),
        VER_GREATER_EQUAL => Ok(value >= expected),
        VER_LESS => Ok(value < expected),
        VER_LESS_EQUAL => Ok(value <= expected),
        _ => Err(ERROR_INVALID_PARAMETER),
    };
    if mask == 0 || mask & !0xff != 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    for (member, value, expected) in [
        (VER_BUILDNUMBER, build, field(12)),
        (VER_PLATFORMID, VER_PLATFORM_WIN32_NT, field(16)),
        (
            VER_PRODUCT_TYPE,
            VER_NT_WORKSTATION as u32,
            info[basic + PRODUCT_TYPE] as u32,
        ),
    ] {
        if mask & member != 0 && !compare(value, expected, op(member))? {
            return Ok(false);
        }
    }
    if mask & VER_SUITENAME != 0 {
        // The modeled workstation has no suite flags.
        match op(VER_SUITENAME) {
            VER_OR => return Ok(false),
            VER_AND if word(4) != 0 => return Ok(false),
            VER_AND => (),
            _ => return Err(ERROR_INVALID_PARAMETER),
        }
    }
    // A newer major version wins even when the requested minor version is higher.
    let mut equal = true;
    for (member, value, expected) in [
        (VER_MAJORVERSION, MAJOR_VERSION, field(4)),
        (VER_MINORVERSION, MINOR_VERSION, field(8)),
        (VER_SERVICEPACKMAJOR, 0, word(0)),
        (VER_SERVICEPACKMINOR, 0, word(2)),
    ] {
        if mask & member == 0 {
            continue;
        }
        equal = compare(value, expected, op(member))?;
        if value != expected {
            break;
        }
    }
    Ok(equal)
}

pub(crate) fn verify_version(emu: &mut emu::Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let out = call.arg(emu, 0)?;
    let fields = call.arg_u32(emu, 1)?;
    let conditions = call.arg_u64(emu, 2)?;
    let size = basic_version_size(wide) + EXTENDED_FIELDS;
    let result = (|| {
        if out == 0 {
            return Err(ERROR_NOACCESS);
        }
        if emu.maps.read_dword(out).ok_or(ERROR_NOACCESS)? as usize != size {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        let data = emu.maps.try_read_bytes(out, size).ok_or(ERROR_NOACCESS)?;
        if version_matches(&data, fields, conditions, build_number(emu))? {
            Ok(())
        } else {
            Err(ERROR_OLD_WIN_VERSION)
        }
    })();
    log_api!(
        emu,
        "version={out:#x} fields={fields:#x} conditions={conditions:#x} result={result:?}"
    );
    if let Err(code) = result {
        emu.set_last_error(code);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

pub(crate) fn packed_version(emu: &mut emu::Emu, _call: WindowsAbi) -> ApiResult {
    let build = build_number(emu) as u16;
    let version = ((build as u32) << u16::BITS) | (MINOR_VERSION << 8) | MAJOR_VERSION;
    log_api!(emu, "=> {version:#x}");
    Ok(ApiExit::Return(u64::from(version)))
}

pub(crate) fn version_info(
    emu: &mut emu::Emu,
    call: WindowsAbi,
    wide: bool,
    native: bool,
) -> ApiResult {
    let out = call.arg(emu, 0)?;
    let basic = basic_version_size(wide);
    let extended = basic + EXTENDED_FIELDS;
    let result = (|| {
        let size = emu.maps.read_dword(out).ok_or(STATUS_ACCESS_VIOLATION)? as usize;
        if size != basic && size != extended {
            return Err(STATUS_INVALID_PARAMETER);
        }
        if !emu.maps.validate_write_range(out, size as u64) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let build = build_number(emu);
        let mut info =
            [0; VERSION_HEADER + size_of::<u16>() * SERVICE_PACK_UNITS + EXTENDED_FIELDS];
        for (field, value) in info
            .as_chunks_mut::<{ size_of::<u32>() }>()
            .0
            .iter_mut()
            .zip([
                size as u32,
                MAJOR_VERSION,
                MINOR_VERSION,
                build,
                VER_PLATFORM_WIN32_NT,
            ])
        {
            field.copy_from_slice(&value.to_le_bytes());
        }
        if size > basic {
            info[basic + PRODUCT_TYPE] = VER_NT_WORKSTATION;
        }
        emu.maps
            .write_bytes(out, &info[..size])
            .then_some(())
            .ok_or(STATUS_ACCESS_VIOLATION)
    })();
    log_api!(emu, "output={out:#x} result={result:?}");
    let value = if native {
        result.err().unwrap_or(STATUS_SUCCESS)
    } else {
        if let Err(status) = result {
            emu.set_last_error(if status == STATUS_ACCESS_VIOLATION {
                ERROR_NOACCESS
            } else {
                ERROR_INSUFFICIENT_BUFFER
            });
        }
        u64::from(result.is_ok())
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn event_register(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let [provider, callback, context, output] = call.args(emu)?;
    log_api!(
        emu,
        "provider_id={provider:#x} enable_callback={callback:#x} callback_context={context:#x} reg_handle={output:#x}"
    );
    if provider == 0 || output == 0 {
        return Ok(ApiExit::Return(ERROR_INVALID_PARAMETER));
    }
    // REGHANDLE is 64 bits even when the caller uses x86 pointers.
    if !emu
        .maps
        .can_access_range(provider, size_of::<u128>(), Permission::READ)
        || !emu
            .maps
            .validate_write_range(output, size_of::<u64>() as u64)
    {
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    let registration = emu
        .handle_management
        .insert_native_object(NativeObject::EtwRegistration);
    if !emu.maps.write_qword(output, registration) {
        emu.handle_management.close_handle(registration);
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    Ok(ApiExit::Return(ERROR_SUCCESS))
}

pub(crate) fn event_unregister(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let registration = call.arg_u64(emu, 0)?;
    log_api!(emu, "reg_handle={registration:#x}");
    if emu.handle_management.native_object(registration) != Some(NativeObject::EtwRegistration) {
        return Ok(ApiExit::Return(ERROR_INVALID_HANDLE));
    }
    emu.handle_management.close_handle(registration);
    Ok(ApiExit::Return(ERROR_SUCCESS))
}

pub(crate) fn event_set_information(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    const EVENT_PROVIDER_SET_TRAITS: u32 = 2;
    let registration = call.arg_u64(emu, 0)?;
    let index = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let class = call.arg_u32(emu, index)?;
    let info = call.arg(emu, index + 1)?;
    let length = call.arg_u32(emu, index + 2)?;
    log_api!(
        emu,
        "reg_handle={registration:#x} information_class={class} event_information={info:#x} information_length={length}"
    );
    if emu.handle_management.native_object(registration) != Some(NativeObject::EtwRegistration) {
        return Ok(ApiExit::Return(ERROR_INVALID_HANDLE));
    }
    if class != EVENT_PROVIDER_SET_TRAITS {
        return Ok(ApiExit::Unsupported);
    }
    if info == 0 || length < size_of::<u16>() as u32 {
        return Ok(ApiExit::Return(ERROR_INVALID_PARAMETER));
    }
    if !emu
        .maps
        .can_access_range(info, length as usize, Permission::READ)
    {
        return Ok(ApiExit::Return(ERROR_NOACCESS));
    }
    // With no enabled trace sessions, no consumer can observe the provider metadata.
    Ok(ApiExit::Return(ERROR_SUCCESS))
}

pub(crate) fn event_enabled(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let registration = call.arg_u64(emu, 0)?;
    let descriptor_index = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let descriptor = call.arg(emu, descriptor_index)?;
    log_api!(
        emu,
        "registration={registration:#x} descriptor={descriptor:#x}"
    );
    // The guest has no enabled trace sessions.
    Ok(ApiExit::Return(0))
}

pub(crate) fn byte_string(emu: &mut emu::Emu, call: WindowsAbi, append: bool) -> ApiResult {
    let dst = call.arg(emu, 0)?;
    let src = if append {
        Some(call.arg(emu, 1)?)
    } else {
        None
    };
    let result = (|| {
        let count = |at: u64| -> Option<u64> {
            if at == 0 {
                return None;
            }
            let mut end = at;
            while emu.maps.read_byte(end)? != 0 {
                end = end.checked_add(1)?;
            }
            Some(end - at)
        };
        let length = count(dst)?;
        if let Some(src) = src {
            let bytes =
                read_guest_bytes(emu, src, usize::try_from(count(src)?.checked_add(1)?).ok()?)?;
            let end = dst.checked_add(length)?;
            if !emu.maps.validate_write_range(end, bytes.len() as u64)
                || !emu.maps.write_bytes(end, &bytes)
            {
                return None;
            }
            Some(dst)
        } else {
            Some(length)
        }
    })();
    log_api!(emu, "buffer={dst:#x}");
    if let Some(value) = result {
        return Ok(ApiExit::Return(value));
    }
    Ok(ApiExit::bad_address(emu))
}

pub(crate) fn RtlDecompressBuffer(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let format = call.arg_u16(emu, 0)?;
    let out = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)?;
    let source = call.arg(emu, 3)?;
    let length = call.arg_u32(emu, 4)?;
    let final_size = call.arg(emu, 5)?;
    let status = rtl_decompress_buffer(
        emu,
        format,
        out,
        u64::from(capacity),
        source,
        u64::from(length),
        final_size,
    );
    Ok(ApiExit::Return(status))
}

pub(crate) fn pointer_round_trip(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    // The guest model preserves opaque pointer round trips without a process cookie.
    log_api!(emu, "pointer={ptr:#x}");
    Ok(ApiExit::Return(ptr))
}

pub(crate) fn restore_last_error(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let error = call.arg_u32(emu, 0)?;
    log_api!(emu, "error={error}");
    emu.set_last_error(u64::from(error));
    Ok(ApiExit::Void)
}

pub(crate) fn dll_shutdown_in_progress(emu: &mut emu::Emu, _call: WindowsAbi) -> ApiResult {
    let (ldr, flag) = if emu.cfg.arch.is_64bits() {
        (Peb64::LDR_OFFSET, PebLdrData64::SHUTDOWN_IN_PROGRESS_OFFSET)
    } else {
        (Peb::LDR_OFFSET, PebLdrData::SHUTDOWN_IN_PROGRESS_OFFSET)
    };
    let Some(value) = emu
        .maps
        .get_map_by_name("peb")
        .and_then(|peb| peb.get_base().checked_add(ldr))
        .and_then(|field| read_pointer(emu, field))
        .filter(|&address| address != 0)
        .and_then(|address| address.checked_add(flag))
        .and_then(|address| emu.maps.read_byte(address))
    else {
        return Ok(ApiExit::bad_address(emu));
    };
    log_api!(emu, "shutdown={value}");
    Ok(ApiExit::Return(u64::from(value != 0)))
}

pub(crate) fn rtl_sample(emu: &mut emu::Emu, address: u64, uniform: bool) -> Option<u32> {
    const MODULUS: u64 = i32::MAX as u64;
    const MULTIPLIER: u64 = 0x7fff_ffed;
    const INCREMENT: u64 = 0x7fff_ffc3;

    let seed = emu.maps.read_dword(address)? as u64;
    let next = (seed * MULTIPLIER + INCREMENT) % MODULUS;
    if !emu.maps.write_dword(address, next as u32) {
        return None;
    }
    // Windows updates the caller's seed separately from the random value.
    // Use the guest RNG for the latter so a seeded run can be replayed.
    let sample = if uniform {
        next
    } else {
        (emu.random_u64() % MODULUS + next) % MODULUS
    };
    Some(sample as u32)
}

pub(crate) fn random(emu: &mut emu::Emu, call: WindowsAbi, uniform: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "seed={address:#x}");
    Ok(match rtl_sample(emu, address, uniform) {
        Some(result) => ApiExit::Return(result as u64),
        None => ApiExit::bad_address(emu),
    })
}

pub(crate) fn native_tick(emu: &mut emu::Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "tick={}", emu.tick);
    Ok(ApiExit::Return(u64::from(emu.tick as u32)))
}

pub(crate) fn set_exception_filter(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let filter = call.arg(emu, 0)?;
    log_api!(emu, "filter={filter:#x}");
    emu.set_uef(filter);
    Ok(ApiExit::Void)
}

pub(crate) fn manage_hot_patch(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let class = call.arg_u32(emu, 0)?;
    if !matches!(
        class,
        MANAGE_HOT_PATCH_CHECK_ENABLED | MANAGE_HOT_PATCH_QUERY_SINGLE_PATCH
    ) {
        return Ok(ApiExit::Unsupported);
    }
    let buffer = call.arg(emu, 1)?;
    let length = call.arg_u32(emu, 2)?;
    let return_length = call.arg(emu, 3)?;
    let status = hot_patch_query(emu, class, buffer, length, return_length);
    log_api!(
        emu,
        "class={class} buffer={buffer:#x} length={length} return_length={return_length:#x} => {status:#x}"
    );

    Ok(ApiExit::Return(status))
}

#[repr(C)]
struct HotPatchQuerySingle<P> {
    version: u32,
    process: P,
    base_address: P,
    flags: u32,
    path: HotPatchPath<P>,
}

// The native UNICODE_STRING is pointer-aligned, including its Length field.
#[repr(C)]
struct HotPatchPath<P> {
    lengths: u32,
    buffer: P,
}

fn hot_patch_query(
    emu: &mut emu::Emu,
    class: u32,
    buffer: u64,
    length: u32,
    return_length: u64,
) -> u64 {
    let wow64 = !emu.cfg.arch.is_64bits();
    let single = class == MANAGE_HOT_PATCH_QUERY_SINGLE_PATCH;
    if wow64 && single && length < size_of::<HotPatchQuerySingle<u32>>() as u32 {
        return STATUS_INVALID_PARAMETER;
    }
    let result = if single {
        query_single_hot_patch(emu, buffer, length, wow64)
    } else {
        check_hot_patch_enabled(emu, buffer, length)
    };
    let returned = result.unwrap_or(0);
    if !emu.maps.write_bytes(return_length, &returned.to_le_bytes()) {
        return STATUS_ACCESS_VIOLATION;
    }
    result.err().unwrap_or(STATUS_SUCCESS)
}

fn check_hot_patch_enabled(emu: &emu::Emu, buffer: u64, length: u32) -> Result<u32, u64> {
    const FIELD_SIZE: usize = size_of::<u32>();
    const QUERY_SIZE: usize = 2 * FIELD_SIZE;
    if length < QUERY_SIZE as u32 {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }
    if !buffer.is_multiple_of(FIELD_SIZE as u64) {
        return Err(STATUS_DATATYPE_MISALIGNMENT);
    }
    let query = read_array::<QUERY_SIZE>(emu, buffer).ok_or(STATUS_ACCESS_VIOLATION)?;
    if query[..FIELD_SIZE] != MANAGE_HOT_PATCH_QUERY_VERSION.to_le_bytes()
        || query[FIELD_SIZE..] != 0u32.to_le_bytes()
    {
        return Err(STATUS_INVALID_PARAMETER);
    }
    Ok(0)
}

fn query_single_hot_patch(
    emu: &mut emu::Emu,
    buffer: u64,
    length: u32,
    wow64: bool,
) -> Result<u32, u64> {
    type Native = HotPatchQuerySingle<u64>;
    type Wow64 = HotPatchQuerySingle<u32>;
    let (size, process_offset, base_offset, flags_offset, path_offset, output_size) = if wow64 {
        // WoW64 clears both string lengths and keeps the caller's buffer pointer.
        (
            size_of::<Wow64>(),
            offset_of!(Wow64, process),
            offset_of!(Wow64, base_address),
            offset_of!(Wow64, flags),
            offset_of!(Wow64, path),
            size_of::<u32>(),
        )
    } else {
        (
            size_of::<Native>(),
            offset_of!(Native, process),
            offset_of!(Native, base_address),
            offset_of!(Native, flags),
            offset_of!(Native, path),
            size_of::<HotPatchPath<u64>>(),
        )
    };
    if length < size as u32 {
        return Err(STATUS_INFO_LENGTH_MISMATCH);
    }
    if !buffer.is_multiple_of(align_of::<u32>() as u64) {
        return Err(STATUS_DATATYPE_MISALIGNMENT);
    }
    if !emu.maps.can_access_range(buffer, size, Permission::READ) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    let handle =
        read_pointer(emu, buffer + process_offset as u64).ok_or(STATUS_ACCESS_VIOLATION)?;
    let base = read_pointer(emu, buffer + base_offset as u64).ok_or(STATUS_ACCESS_VIOLATION)?;
    if emu.maps.read_dword(buffer) != Some(MANAGE_HOT_PATCH_QUERY_VERSION)
        || emu.maps.read_dword(buffer + flags_offset as u64) != Some(0)
        || base == 0
        || !query_current_process(emu, handle)
    {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if emu.maps.find_pe_image_info(base).is_none() {
        return Err(if emu.maps.is_mapped(base) {
            STATUS_CONFLICTING_ADDRESSES
        } else {
            STATUS_MEMORY_NOT_ALLOCATED
        });
    }
    let empty_path = [0; size_of::<HotPatchPath<u64>>()];
    if !emu
        .maps
        .write_bytes(buffer + path_offset as u64, &empty_path[..output_size])
    {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    // WoW64 also reports the native size.
    Ok(size_of::<Native>() as u32)
}

fn compute_crc32(emu: &mut emu::Emu, call: WindowsAbi) -> ApiResult {
    let seed = call.arg_u32(emu, 0)?;
    let mut address = call.arg(emu, 1)?;
    let mut remaining = call.arg_u32(emu, 2)? as usize;
    log_api!(emu, "seed={seed:#x} buffer={address:#x} length={remaining}");
    let mut checksum = Hasher::new_with_initial(seed);
    while remaining > 0 {
        const CHUNK_SIZE: usize = 64 * 1024;
        let len = remaining.min(CHUNK_SIZE);
        let Some(chunk) = emu.maps.try_read_bytes(address, len) else {
            return Ok(ApiExit::bad_address(emu));
        };
        checksum.update(&chunk);
        remaining -= len;
        if remaining > 0 {
            let Some(next) = address.checked_add(len as u64) else {
                return Ok(ApiExit::bad_address(emu));
            };
            address = next;
        }
    }
    Ok(ApiExit::Return(checksum.finalize() as u64))
}

windows_exports! {
    Ntdll, EXPORTS, {
        RtlComputeCrc32 => compute_crc32(),
        RtlFormatCurrentUserKeyPath => format_current_user_key_path(),
        RtlFreeUnicodeString => free_counted_string(),
        RtlFreeAnsiString => free_counted_string(),
        RtlOpenCurrentUser => registry::open_current_user(true),
    }
}

fn compare_unicode(emu: &mut emu::Emu, call: WindowsAbi, equal: bool) -> ApiResult {
    let [left, right, insensitive] = call.args(emu)?;
    let ignore_case = insensitive as u8 != 0;
    log_api!(
        emu,
        "left={left:#x} right={right:#x} ignore_case={ignore_case}"
    );
    let (Ok(a), Ok(b)) = (
        read_counted_units(emu, left),
        read_counted_units(emu, right),
    ) else {
        return Ok(ApiExit::Unsupported);
    };
    let fold = |c| {
        if ignore_case {
            map_unit_case(c, true)
        } else {
            c
        }
    };
    // Compare counted UTF-16 units, including embedded nulls and isolated surrogates.
    let delta = a
        .iter()
        .zip(&b)
        .map(|(&x, &y)| fold(x) as i32 - fold(y) as i32)
        .find(|&difference| difference != 0)
        .unwrap_or_else(|| size_of_val(a.as_slice()) as i32 - size_of_val(b.as_slice()) as i32);
    let result = if equal {
        (delta == 0) as u64
    } else {
        delta as u32 as u64
    };
    Ok(ApiExit::Return(result))
}

fn unicode_case(emu: &mut emu::Emu, call: WindowsAbi, uppercase: bool) -> ApiResult {
    let unit = call.arg_u16(emu, 0)?;
    let result = map_unit_case(unit, uppercase);
    log_api!(emu, "character={unit:#x} => {result:#x}");
    Ok(ApiExit::Return(result as u64))
}

windows_exports! {
    Ntdll, COUNTED_STRINGS, {
        RtlCompareUnicodeString => compare_unicode(false),
        RtlEqualUnicodeString => compare_unicode(true),
        RtlUpcaseUnicodeChar => unicode_case(true),
        RtlDowncaseUnicodeChar => unicode_case(false),
        RtlInitUnicodeString => initialize_counted_string(true, false),
        RtlInitUnicodeStringEx => initialize_counted_string(true, true),
        RtlInitAnsiString => initialize_counted_string(false, false),
        RtlInitString => initialize_counted_string(false, false),
        RtlInitUTF8String => initialize_counted_string(false, false),
        RtlInitAnsiStringEx => initialize_counted_string(false, true),
    }
}

windows_exports! {
    Ntdll, ETW, {
        EtwEventEnabled => event_enabled(),
        EtwEventRegister => event_register(),
        EtwEventUnregister => event_unregister(),
        EtwEventSetInformation => event_set_information(),
    } unsupported {
        "EtwEventWriteTransfer",
    }
}
