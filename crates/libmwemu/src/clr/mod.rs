//! Bounded execution of managed PE entry points.

use goblin::pe::{
    data_directories::SIZEOF_DATA_DIRECTORY,
    header::{DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC},
    optional_header::{
        MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
        SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64,
    },
};
use rs_header::pe::shared::IMAGE_DIRECTORY_ENTRY_DOTNET_HDR;

use crate::emu::Emu;
use crate::winapi::common::memory::read_guest_bytes;
use crate::winapi::log_api;

mod frame;
mod il;
mod metadata;

use metadata::Streams;

type CliResult<T> = Result<T, &'static str>;

const COR20_HEADER_SIZE: u64 = 72;
const OPTIONAL_HEADER_IMAGE_SIZE_OFFSET: u64 = 56;
const METADATA_RVA: u64 = 8;
const METADATA_SIZE: u64 = 12;
const FLAGS: u64 = 16;
const ENTRY_POINT_TOKEN: u64 = 20;
const IL_ONLY: u32 = 1;
const NATIVE_ENTRY_POINT: u32 = 0x10;
const MAX_METADATA: usize = 16 * 1024 * 1024;
const MAX_METHOD_BYTES: usize = 4096;
const TINY_FORMAT: u8 = 2;
const FAT_FORMAT: u8 = 3;
const FORMAT_MASK: u8 = 3;
const FAT_HEADER_SIZE: usize = 12;
const MORE_SECTIONS: u16 = 8;
const INIT_LOCALS: u16 = 0x10;
const TINY_MAX_STACK: usize = 8;
const ELEMENT_TYPE_VOID: u8 = 1;
const ELEMENT_TYPE_I4: u8 = 8;
const ELEMENT_TYPE_U4: u8 = 9;
const ELEMENT_TYPE_I8: u8 = 10;

fn take<const N: usize>(data: &[u8], offset: usize) -> CliResult<[u8; N]> {
    data.get(offset..)
        .and_then(|bytes| bytes.first_chunk().copied())
        .ok_or("truncated CLI field")
}

pub(crate) fn run_entry(emu: &mut Emu) -> CliResult<(u32, usize)> {
    let (header, end) = clr_header(emu).ok_or("no valid CLR directory")?;
    let field = |offset: u64| {
        emu.maps
            .read_dword(header + offset)
            .ok_or("truncated CLR header")
    };
    if field(0)? < COR20_HEADER_SIZE as u32 {
        return Err("incomplete CLR header");
    }
    let rva = field(METADATA_RVA)?;
    let size = field(METADATA_SIZE)? as usize;
    let flags = field(FLAGS)?;
    let token = field(ENTRY_POINT_TOKEN)?;
    if size > MAX_METADATA {
        return Err("metadata exceeds the reader limit");
    }
    let bytes = read_image(emu, end, rva, size)?;
    let streams = Streams::parse(&bytes)?;
    let version = String::from_utf8_lossy(streams.version)
        .trim_end_matches('\0')
        .to_owned();
    log_api!(
        emu,
        "runtime={version} flags={flags:#x} entry_token={token:#010x}"
    );
    preview_strings(emu, &streams);
    if flags & (IL_ONLY | NATIVE_ENTRY_POINT) != IL_ONLY {
        return Err("mixed or native entry point");
    }
    il::run(emu, end, streams.tables()?, token)
}

fn read_image(emu: &Emu, end: u64, rva: u32, size: usize) -> CliResult<Vec<u8>> {
    let start = emu.base.checked_add(rva as u64).ok_or("invalid RVA")?;
    if rva == 0 || start >= end || size as u64 > end - start {
        return Err("CLI range outside image");
    }
    read_guest_bytes(emu, start, size).ok_or("unreadable CLI range")
}

struct Body {
    code: Vec<u8>,
    max_stack: usize,
    local_signature: u32,
    init_locals: bool,
    finally: Option<frame::Finally>,
}

fn method_body(emu: &Emu, end: u64, rva: u32) -> CliResult<Body> {
    let first = take::<1>(&read_image(emu, end, rva, 1)?, 0)?[0];
    let (header_size, size, max_stack, local_signature, flags) = match first & FORMAT_MASK {
        TINY_FORMAT => (1, (first >> 2) as usize, TINY_MAX_STACK, 0, 0),
        FAT_FORMAT => {
            let header = read_image(emu, end, rva, FAT_HEADER_SIZE)?;
            let flags = u16::from_le_bytes(take(&header, 0)?);
            let header_size = (flags >> 12) as usize * size_of::<u32>();
            if header_size != FAT_HEADER_SIZE {
                return Err("unsupported fat method header");
            }
            (
                header_size,
                u32::from_le_bytes(take(&header, 4)?) as usize,
                u16::from_le_bytes(take(&header, 2)?) as usize,
                u32::from_le_bytes(take(&header, 8)?),
                flags,
            )
        }
        _ => return Err("invalid method header"),
    };
    if size == 0 || size > MAX_METHOD_BYTES {
        return Err("unsupported IL body length");
    }
    let start = rva
        .checked_add(header_size as u32)
        .ok_or("invalid IL range")?;
    let code = read_image(emu, end, start, size)?;
    Ok(Body {
        code,
        max_stack,
        local_signature,
        init_locals: flags & INIT_LOCALS != 0,
        finally: if flags & MORE_SECTIONS != 0 {
            let at = start
                .checked_add(size as u32)
                .and_then(|rva| rva.checked_next_multiple_of(4))
                .ok_or("invalid method section offset")?;
            Some(frame::Finally::read(emu, end, at, size)?)
        } else {
            None
        },
    })
}

fn utf16_units(bytes: &[u8]) -> CliResult<Vec<u16>> {
    let (pairs, []) = bytes.as_chunks::<2>() else {
        return Err("invalid managed UTF-16 length");
    };
    Ok(pairs.iter().copied().map(u16::from_le_bytes).collect())
}

fn preview_strings(emu: &mut Emu, streams: &Streams<'_>) {
    const PREVIEW_BYTES: usize = 65536;
    const PREVIEW_STRINGS: usize = 50;
    let strings = &streams.strings[..streams.strings.len().min(PREVIEW_BYTES)];
    for name in strings
        .split(|&b| b == 0)
        .filter(|s| s.len() >= 2)
        .take(PREVIEW_STRINGS)
    {
        log_red!(emu, "#Strings {:?}", String::from_utf8_lossy(name));
    }
    let users = &streams.user_strings[..streams.user_strings.len().min(PREVIEW_BYTES)];
    let Some((_, mut heap)) = users.split_first() else {
        return;
    };
    for _ in 0..PREVIEW_STRINGS {
        let Ok((data, tail)) = metadata::blob(heap) else {
            break;
        };
        let Some((_, utf16)) = data.split_last() else {
            break;
        };
        let Ok(units) = utf16_units(utf16) else {
            break;
        };
        log_red!(emu, "#US {:?}", String::from_utf16_lossy(&units));
        heap = tail;
    }
}

/// Return the mapped CLR header and the exclusive end of its PE image.
pub(crate) fn clr_header(emu: &Emu) -> Option<(u64, u64)> {
    let base = emu.base;
    if emu.maps.read_word(base)? != DOS_MAGIC {
        return None;
    }
    let pe = base.checked_add(u64::from(
        emu.maps
            .read_dword(base.checked_add(PE_POINTER_OFFSET.into())?)?,
    ))?;
    if emu.maps.read_dword(pe)? != PE_MAGIC {
        return None;
    }
    let optional = pe.checked_add((SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER) as u64)?;
    // The final two COFF fields are SizeOfOptionalHeader and Characteristics.
    let optional_size = emu.maps.read_word(optional - 4)? as usize;
    let dirs = match emu.maps.read_word(optional)? {
        MAGIC_32 => SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32,
        MAGIC_64 => SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64,
        _ => return None,
    };
    let offset = dirs + IMAGE_DIRECTORY_ENTRY_DOTNET_HDR * SIZEOF_DATA_DIRECTORY;
    if optional_size < offset + SIZEOF_DATA_DIRECTORY
        || emu
            .maps
            .read_dword(optional.checked_add((dirs - 4) as u64)?)? as usize
            <= IMAGE_DIRECTORY_ENTRY_DOTNET_HDR
    {
        return None;
    }
    let addr = optional.checked_add(offset as u64)?;
    let rva = u64::from(emu.maps.read_dword(addr)?);
    let size = u64::from(emu.maps.read_dword(addr.checked_add(4)?)?);
    let image_size = u64::from(
        emu.maps
            .read_dword(optional.checked_add(OPTIONAL_HEADER_IMAGE_SIZE_OFFSET)?)?,
    );
    if rva == 0 || size < COR20_HEADER_SIZE || rva + size > image_size {
        return None;
    }
    Some((base.checked_add(rva)?, base.checked_add(image_size)?))
}
