//! Windows Compression API buffer mode.

use crc32fast::Hasher;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{read_guest_bytes, writable_pointer, write_pointer};
use crate::winapi::common::ntdll::xpress_huff_decompress;
use crate::windows::constants::errors::*;

const COMPRESS_ALGORITHM_XPRESS_HUFF: u32 = 4;
const BUFFER_MAGIC: u32 = 0xc0e5_510a;
const HEADER_BYTES: usize = 24;
const CHECKSUM: usize = 6;
const ALGORITHM: usize = 7;

struct Header {
    size: usize,
    block: usize,
}

impl Header {
    fn parse(input: &[u8]) -> Option<Self> {
        let header = input.get(..HEADER_BYTES)?;
        let mut crc = Hasher::new();
        crc.update(&header[..CHECKSUM]);
        crc.update(&header[CHECKSUM + 1..]);
        if u32::from_le_bytes(header[..4].try_into().ok()?) != BUFFER_MAGIC
            || u16::from_le_bytes(header[4..6].try_into().ok()?) as usize != HEADER_BYTES
            || crc.finalize() as u8 != header[CHECKSUM]
            || header[ALGORITHM] as u32 != COMPRESS_ALGORITHM_XPRESS_HUFF
        {
            return None;
        }
        let size = usize::try_from(u64::from_le_bytes(header[8..16].try_into().ok()?)).ok()?;
        let block = usize::try_from(u64::from_le_bytes(header[16..].try_into().ok()?)).ok()?;
        (block != 0 && size != 0).then_some(Self { size, block })
    }

    fn decode(&self, input: &[u8]) -> Option<Vec<u8>> {
        let mut remaining = input.get(HEADER_BYTES..)?;
        let mut output = Vec::new();
        while output.len() < self.size {
            let (length, rest) = remaining.split_first_chunk::<4>()?;
            let packed = u32::from_le_bytes(*length) as usize;
            let (bytes, tail) = rest.split_at_checked(packed)?;
            let required = self.block.min(self.size - output.len());
            if packed == required {
                output.extend_from_slice(bytes);
            } else {
                output.append(&mut xpress_huff_decompress(bytes, required)?);
            }
            remaining = tail;
        }
        Some(output)
    }
}

fn fail(emu: &mut Emu, error: u64) -> ApiResult {
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

fn create(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [algorithm, allocator, output] = call.args(emu)?;
    let algorithm = algorithm as u32;
    log_api!(
        emu,
        "algorithm={algorithm} allocator={allocator:#x} output={output:#x}"
    );
    if algorithm != COMPRESS_ALGORITHM_XPRESS_HUFF || allocator != 0 {
        return Ok(ApiExit::Unsupported);
    }
    if output == 0 || !writable_pointer(emu, output) {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    let handle = emu.handle_management.create_decompressor();
    if !write_pointer(emu, output, handle) {
        emu.handle_management.close_decompressor(handle);
        return fail(emu, ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(1))
}

fn decompress(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, source, length, output, capacity, written] = call.args(emu)?;
    log_api!(
        emu,
        "handle={handle:#x} source={source:#x} length={length} output={output:#x} capacity={capacity} written={written:#x}"
    );
    if !emu.handle_management.is_decompressor(handle) {
        return fail(emu, ERROR_INVALID_HANDLE);
    }
    if source == 0 || (written != 0 && !writable_pointer(emu, written)) {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    if length > emu.maps.max_alloc_size {
        return fail(emu, ERROR_NOT_ENOUGH_MEMORY);
    }
    let Some(input) = read_guest_bytes(emu, source, length as usize) else {
        return fail(emu, ERROR_NOACCESS);
    };
    let Some(header) = Header::parse(&input) else {
        return fail(emu, ERROR_BAD_COMPRESSION_BUFFER);
    };
    let size = header.size as u64;
    if size > capacity {
        if written != 0 {
            write_pointer(emu, written, size);
        }
        return fail(emu, ERROR_INSUFFICIENT_BUFFER);
    }
    if size > emu.maps.max_alloc_size {
        return fail(emu, ERROR_NOT_ENOUGH_MEMORY);
    }
    if output == 0 || !emu.maps.validate_write_range(output, size) {
        return fail(emu, ERROR_NOACCESS);
    }
    let Some(bytes) = header.decode(&input) else {
        return fail(emu, ERROR_BAD_COMPRESSION_BUFFER);
    };
    if !emu.maps.write_bytes(output, &bytes) || (written != 0 && !write_pointer(emu, written, size))
    {
        return fail(emu, ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(1))
}

fn close(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "handle={handle:#x}");
    if !emu.handle_management.close_decompressor(handle) {
        return fail(emu, ERROR_INVALID_HANDLE);
    }
    Ok(ApiExit::Return(1))
}

windows_exports! {
    Cabinet, EXPORTS, {
        CreateDecompressor => create(),
        Decompress => decompress(),
        CloseDecompressor => close(),
    }
}
