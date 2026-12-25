//! Bounded execution of managed PE entry points.

use std::io::{self, ErrorKind};

use goblin::pe::characteristic::IMAGE_FILE_DLL;
use goblin::pe::section_table::SectionTable;
use goblin::pe::{
    data_directories::SIZEOF_DATA_DIRECTORY,
    header::{
        CoffHeader, DOS_MAGIC, DosHeader, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER,
        SIZEOF_PE_MAGIC,
    },
    optional_header::{
        MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
        SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64,
    },
};
use rs_header::pe::shared::{IMAGE_DIRECTORY_ENTRY_DOTNET_HDR, IMAGE_DIRECTORY_ENTRY_TLS};
use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386};

use crate::arch::Arch;
use crate::emu::Emu;
use crate::winapi::common::file_names;
use crate::winapi::common::memory::read_guest_bytes;
use crate::winapi::log_api;
use crate::winapi::registry_store;

mod frame;
mod il;
mod metadata;
mod resources;

use metadata::Streams;

impl Emu {
    /// Register a .NET installation already present in the Windows guest filesystem.
    /// The guest apphost selects the hostfxr and shared framework versions.
    pub fn register_dotnet_runtime(&mut self, guest_root: &str) -> io::Result<()> {
        if !file_names::fully_qualified(guest_root) || guest_root.contains('\0') {
            return Err(ErrorKind::InvalidInput.into());
        }
        let root =
            file_names::absolute_text(self, guest_root).map_err(|_| ErrorKind::InvalidInput)?;
        for child in [r"host\fxr", "shared"] {
            if !self
                .guest_file_metadata(&format!(r"{root}\{child}"))?
                .is_dir()
            {
                return Err(ErrorKind::NotADirectory.into());
            }
        }
        let arch = match self.cfg.arch {
            Arch::X86 => "x86",
            Arch::X86_64 => "x64",
            Arch::Aarch64 => "arm64",
        };
        let key = format!(r"HKEY_LOCAL_MACHINE\SOFTWARE\dotnet\Setup\InstalledVersions\{arch}");
        if self.registry.create_key(&key).is_none()
            || !self
                .registry
                .set_value(&key, "InstallLocation", registry_store::sz(&root))
        {
            return Err(io::Error::other(
                "cannot register .NET in the guest registry",
            ));
        }
        Ok(())
    }
}

type CliResult<T> = Result<T, &'static str>;

const COR20_HEADER_SIZE: u64 = 72;
const OPTIONAL_HEADER_IMAGE_SIZE_OFFSET: u64 = 56;
const METADATA_RVA: u64 = 8;
const METADATA_SIZE: u64 = 12;
const FLAGS: u64 = 16;
const ENTRY_POINT_TOKEN: u64 = 20;
const RESOURCES_RVA: u64 = 24;
const RESOURCES_SIZE: u64 = 28;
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
// ECMA-335 II.23.2. Method signature flags and element types occupy distinct fields.
const INSTANCE: u8 = 0x20;
const GENERIC_METHOD: u8 = 0x10;
const INSTANTIATION: u8 = 0x0a;
const FIELD_SIGNATURE: u8 = 0x06;

const ELEMENT_TYPE_VOID: u8 = 1;
const ELEMENT_TYPE_BOOLEAN: u8 = 2;
const ELEMENT_TYPE_CHAR: u8 = 3;
const ELEMENT_TYPE_U1: u8 = 5;
const ELEMENT_TYPE_U2: u8 = 7;
const ELEMENT_TYPE_I4: u8 = 8;
const ELEMENT_TYPE_U4: u8 = 9;
const ELEMENT_TYPE_I8: u8 = 10;
const ELEMENT_TYPE_U8: u8 = 0x0b;
const ELEMENT_TYPE_STRING: u8 = 0x0e;
const ELEMENT_TYPE_PTR: u8 = 0x0f;
const ELEMENT_TYPE_BYREF: u8 = 0x10;
const ELEMENT_TYPE_VALUETYPE: u8 = 0x11;
const ELEMENT_TYPE_CLASS: u8 = 0x12;
const ELEMENT_TYPE_VAR: u8 = 0x13;
const ELEMENT_TYPE_GENERICINST: u8 = 0x15;
const ELEMENT_TYPE_I: u8 = 0x18;
const ELEMENT_TYPE_U: u8 = 0x19;
const ELEMENT_TYPE_OBJECT: u8 = 0x1c;
const ELEMENT_TYPE_SZARRAY: u8 = 0x1d;
const ELEMENT_TYPE_MVAR: u8 = 0x1e;
const ELEMENT_TYPE_PINNED: u8 = 0x45;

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
    let image = Image::Main(end);
    let bytes = image.read(emu, rva, size)?;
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
    il::run(emu, image, streams.tables()?, token)
}

/// PE32 is also the container for portable managed executables. Only a
/// pure IL application can use the caller's selected 64-bit CLR.
pub(crate) fn supports_clr64(bytes: &[u8]) -> bool {
    AssemblyImage::parse(bytes, true)
        .is_ok_and(|(image, _)| image.any_cpu && !image.is_dll && image.entry != 0)
}

/// Apphost can load an assembly named .dll whose COFF header describes an
/// executable. CoreCLR invokes the managed entry point after loading the image.
pub(crate) fn portable_module(bytes: &[u8]) -> bool {
    AssemblyImage::parse(bytes, true).is_ok_and(|(image, metadata)| {
        image.any_cpu && image.is_dll == (image.entry == 0) && metadata.starts_with(b"BSJB")
    })
}

// Parse guest files and byte arrays without binding native imports or running a native entry point.
struct AssemblyImage<'a> {
    bytes: &'a [u8],
    sections: Vec<SectionTable>,
    resources: (u32, u32),
    is_dll: bool,
    entry: u32,
    any_cpu: bool,
}

impl<'a> AssemblyImage<'a> {
    fn parse(bytes: &'a [u8], is64: bool) -> CliResult<(Self, &'a [u8])> {
        const PREFERS_32BIT: u32 = 0x0002_0000;
        const REQUIRES_32BIT: u32 = 2;
        const MAX_SECTIONS: u16 = 96;
        // A PE can start directly after IMAGE_DOS_HEADER, with no DOS stub.
        let nt = DosHeader::parse(bytes)
            .map_err(|_| "invalid managed DOS header")?
            .pe_pointer as usize;
        if nt < PE_POINTER_OFFSET as usize + size_of::<u32>()
            || u32::from_le_bytes(take(bytes, nt)?) != PE_MAGIC
        {
            return Err("invalid managed PE signature");
        }
        let mut start = nt + SIZEOF_PE_MAGIC;
        let coff =
            CoffHeader::parse(bytes, &mut start).map_err(|_| "invalid managed COFF header")?;
        if coff.number_of_sections > MAX_SECTIONS
            || !(coff.machine == IMAGE_FILE_MACHINE_I386
                || (is64 && coff.machine == IMAGE_FILE_MACHINE_AMD64))
        {
            return Err("unsupported assembly architecture");
        }
        let optional = bytes
            .get(start..)
            .and_then(|b| b.get(..coff.size_of_optional_header as usize))
            .ok_or("missing managed optional header")?;
        let dirs = match (coff.machine, u16::from_le_bytes(take(optional, 0)?)) {
            (IMAGE_FILE_MACHINE_I386, MAGIC_32) => {
                SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32
            }
            (IMAGE_FILE_MACHINE_AMD64, MAGIC_64) => {
                SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64
            }
            _ => return Err("incompatible managed optional header"),
        };
        let dir = |index: usize| {
            let at = dirs + index * SIZEOF_DATA_DIRECTORY;
            Ok::<_, &'static str>((
                u32::from_le_bytes(take(optional, at)?),
                u32::from_le_bytes(take(optional, at + size_of::<u32>())?),
            ))
        };
        let count = u32::from_le_bytes(take(optional, dirs - size_of::<u32>())?) as usize;
        if count <= IMAGE_DIRECTORY_ENTRY_DOTNET_HDR {
            return Err("missing managed directory");
        }
        let (rva, len) = dir(IMAGE_DIRECTORY_ENTRY_DOTNET_HDR)?;
        if len < COR20_HEADER_SIZE as u32 || rva == 0 {
            return Err("short managed directory");
        }
        let tls = dir(IMAGE_DIRECTORY_ENTRY_TLS)?;
        start += optional.len();
        let sections = coff
            .sections(bytes, &mut start)
            .map_err(|_| "invalid managed image sections")?;
        let mut library = Self {
            bytes,
            sections,
            resources: (0, 0),
            is_dll: coff.characteristics & IMAGE_FILE_DLL != 0,
            entry: 0,
            any_cpu: false,
        };
        let cli = library.range(rva, COR20_HEADER_SIZE as usize)?;
        let field = |at: u64| take(cli, at as usize).map(u32::from_le_bytes);
        let flags = field(FLAGS)?;
        if field(0)? < COR20_HEADER_SIZE as u32
            || flags & (IL_ONLY | NATIVE_ENTRY_POINT) != IL_ONLY
            || (is64 && flags & (REQUIRES_32BIT | PREFERS_32BIT) == REQUIRES_32BIT)
        {
            return Err("unsupported managed image");
        }
        let size = field(METADATA_SIZE)? as usize;
        if size > MAX_METADATA {
            return Err("assembly metadata limit");
        }
        let metadata = library.range(field(METADATA_RVA)?, size)?;
        let entry = field(ENTRY_POINT_TOKEN)?;
        library.resources = (field(RESOURCES_RVA)?, field(RESOURCES_SIZE)?);
        library.entry = entry;
        library.any_cpu = coff.machine == IMAGE_FILE_MACHINE_I386
            && tls == (0, 0)
            && flags & (REQUIRES_32BIT | PREFERS_32BIT) == 0;
        Ok((library, metadata))
    }

    fn range(&self, rva: u32, length: usize) -> CliResult<&'a [u8]> {
        for section in &self.sections {
            let Some(delta) = rva.checked_sub(section.virtual_address) else {
                continue;
            };
            let size = section.size_of_raw_data.min(section.virtual_size);
            if delta < size && length <= (size - delta) as usize {
                let start = section
                    .pointer_to_raw_data
                    .checked_add(delta)
                    .ok_or("invalid DLL offset")? as usize;
                return self
                    .bytes
                    .get(start..)
                    .and_then(|bytes| bytes.get(..length))
                    .ok_or("truncated managed image");
            }
        }
        Err("unmapped managed image range")
    }
}

#[derive(Clone, Copy)]
enum Image<'a> {
    Main(u64),
    File(&'a AssemblyImage<'a>),
}

impl Image<'_> {
    fn read(self, emu: &Emu, rva: u32, size: usize) -> CliResult<Vec<u8>> {
        let end = match self {
            Self::File(library) => return library.range(rva, size).map(<[u8]>::to_vec),
            Self::Main(end) => end,
        };
        let start = emu.base.checked_add(rva as u64).ok_or("invalid RVA")?;
        if rva == 0 || start >= end || size as u64 > end - start {
            return Err("CLI range outside image");
        }
        read_guest_bytes(emu, start, size).ok_or("unreadable CLI range")
    }

    fn resource(self, emu: &Emu, offset: u32, limit: usize) -> CliResult<Vec<u8>> {
        const PREFIX: u32 = size_of::<u32>() as u32;
        let (rva, size) = match self {
            Self::Main(_) => {
                let (header, _) = clr_header(emu).ok_or("missing CLR directory")?;
                let field = |at| {
                    emu.maps
                        .read_dword(header + at)
                        .ok_or("missing resource directory")
                };
                (field(RESOURCES_RVA)?, field(RESOURCES_SIZE)?)
            }
            Self::File(lib) => lib.resources,
        };
        let data = offset
            .checked_add(PREFIX)
            .ok_or("invalid resource offset")?;
        if rva == 0 || data > size || rva.checked_add(size).is_none() {
            return Err("invalid resource directory");
        }
        let bytes = self.read(emu, rva + offset, PREFIX as usize)?;
        let len = u32::from_le_bytes(take(&bytes, 0)?);
        if len > size - data || len as usize > limit {
            return Err("invalid manifest resource length");
        }
        self.read(emu, rva + data, len as usize)
    }
}

struct Body {
    code: Vec<u8>,
    max_stack: usize,
    local_signature: u32,
    init_locals: bool,
    regions: Option<frame::ExceptionRegions>,
}

fn method_body(emu: &Emu, image: Image<'_>, rva: u32) -> CliResult<Body> {
    let first = take::<1>(&image.read(emu, rva, 1)?, 0)?[0];
    let (header_size, size, max_stack, local_signature, flags) = match first & FORMAT_MASK {
        TINY_FORMAT => (1, (first >> 2) as usize, TINY_MAX_STACK, 0, 0),
        FAT_FORMAT => {
            let header = image.read(emu, rva, FAT_HEADER_SIZE)?;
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
    let code = image.read(emu, start, size)?;
    Ok(Body {
        code,
        max_stack,
        local_signature,
        init_locals: flags & INIT_LOCALS != 0,
        regions: if flags & MORE_SECTIONS != 0 {
            let at = start
                .checked_add(size as u32)
                .and_then(|rva| rva.checked_next_multiple_of(4))
                .ok_or("invalid method section offset")?;
            Some(frame::ExceptionRegions::read(emu, image, at, size)?)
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
    clr_header_at(emu, emu.base, false)
}

pub(crate) fn is_il_library(emu: &Emu, base: u64) -> bool {
    let Some((header, end)) = clr_header_at(emu, base, true) else {
        return false;
    };
    let Some(metadata) = emu
        .maps
        .read_dword(header + METADATA_RVA)
        .and_then(|rva| base.checked_add(rva as u64))
    else {
        return false;
    };
    emu.maps
        .read_dword(header + METADATA_SIZE)
        .is_some_and(|size| {
            size >= size_of::<u32>() as u32
                && metadata
                    .checked_add(size as u64)
                    .is_some_and(|limit| limit <= end)
        })
        && emu.maps.read_dword(metadata) == Some(u32::from_le_bytes(*b"BSJB"))
        && emu
            .maps
            .read_dword(header)
            .is_some_and(|size| size >= COR20_HEADER_SIZE as u32)
        && emu
            .maps
            .read_dword(header + FLAGS)
            .is_some_and(|flags| flags & (IL_ONLY | NATIVE_ENTRY_POINT) == IL_ONLY)
        && emu.maps.read_dword(header + ENTRY_POINT_TOKEN) == Some(0)
}

fn clr_header_at(emu: &Emu, base: u64, require_dll: bool) -> Option<(u64, u64)> {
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
    let coff_word = size_of::<u16>() as u64;
    if require_dll && emu.maps.read_word(optional - coff_word)? & IMAGE_FILE_DLL == 0 {
        return None;
    }
    let optional_size = emu.maps.read_word(optional - 2 * coff_word)? as usize;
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
