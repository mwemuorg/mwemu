use std::io::Read;
use std::mem::offset_of;

use flate2::read::ZlibDecoder;
use goblin::pe::header::{SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC};
use goblin::pe::optional_header::{
    SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64, SIZEOF_WINDOWS_FIELDS_32,
    SIZEOF_WINDOWS_FIELDS_64, StandardFields64,
};
use memchr::memmem;

use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::memory::{pointer_size, read_pointer, writable_pointer, write_pointer};
use crate::windows::hash_unicode_string;
use crate::windows::structures::{
    ImageExportDirectory, LdrDataTableEntry, LdrDataTableEntry64, OrdinalTable, Peb, Peb64,
    PebLdrData, TEB, TEB64,
};

pub mod peb32;
pub mod peb64;
mod shared;

pub(crate) use shared::init_loader_data;

/// Each thread owns an empty ACTIVATION_CONTEXT_STACK inside its TEB.
/// The frame cache is a circular list and the first cookie sequence is one.
pub(crate) fn init_activation_stack(emu: &mut Emu, teb: u64) -> Result<(), MwemuError> {
    let (stack, slot) = if emu.cfg.arch.is_64bits() {
        (
            TEB64::ACTIVATION_STACK_OFFSET,
            TEB64::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,
        )
    } else {
        (
            TEB::ACTIVATION_STACK_OFFSET,
            TEB::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,
        )
    };
    let stack = teb + stack;
    let width = pointer_size(emu);
    let head = stack + width;
    let flags = head + 2 * width;
    let next_cookie = flags + size_of::<u32>() as u64;
    let stack_id = next_cookie + size_of::<u32>() as u64;
    if !write_pointer(emu, stack, 0)
        || !write_pointer(emu, head, head)
        || !write_pointer(emu, head + width, head)
        || !emu.maps.write_dword(flags, 0)
        || !emu.maps.write_dword(next_cookie, 1)
        || !emu.maps.write_dword(stack_id, 0)
        || !write_pointer(emu, teb + slot, stack)
    {
        return Err(MwemuError::new(
            "cannot initialize the thread activation context stack",
        ));
    }
    Ok(())
}

/// The embedded Win11 24H2 namespace from sogen's default_apiset.hpp uses
/// relative offsets, so both guest pointer widths can share the schema.
fn init_api_set_map(emu: &mut Emu) -> Result<(), MwemuError> {
    const SCHEMA: &[u8] = include_bytes!("../../../data/apiset_w11.zlib");
    const MAP_NAME: &str = "peb_apiset_map";
    let offset = if emu.cfg.arch.is_64bits() {
        Peb64::API_SET_MAP_OFFSET
    } else {
        Peb::API_SET_MAP_OFFSET
    };
    let slot = emu
        .maps
        .get_map_by_name("peb")
        .ok_or_else(|| MwemuError::new("missing PEB for API set mapping"))?
        .get_base()
        + offset;
    let base = if let Some(map) = emu.maps.get_map_by_name(MAP_NAME) {
        map.get_base()
    } else {
        let mut bytes = Vec::new();
        ZlibDecoder::new(SCHEMA)
            .read_to_end(&mut bytes)
            .map_err(|error| MwemuError::new(&format!("cannot decode API set schema: {error}")))?;
        let size = (bytes.len() as u64).next_multiple_of(PAGE_SIZE);
        let base = emu
            .maps
            .alloc(size)
            .ok_or_else(|| MwemuError::new("cannot allocate API set schema"))?;
        let map = emu
            .maps
            .create_map(MAP_NAME, base, size, Permission::READ_WRITE)
            .map_err(|error| MwemuError::new(&error))?;
        map.memcpy(&bytes, bytes.len());
        map.set_permission(Permission::READ);
        base
    };
    if !write_pointer(emu, slot, base) {
        return Err(MwemuError::new("cannot write PEB.ApiSetMap"));
    }
    Ok(())
}

const OPTIONAL_HEADER_OFFSET: usize = SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
const ENTRY_POINT_RVA_OFFSET: u64 =
    (OPTIONAL_HEADER_OFFSET + offset_of!(StandardFields64, address_of_entry_point)) as u64;
const EXPORT_DIRECTORY_OFFSET32: u64 =
    (OPTIONAL_HEADER_OFFSET + SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32) as u64;
const EXPORT_DIRECTORY_OFFSET64: u64 =
    (OPTIONAL_HEADER_OFFSET + SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64) as u64;

// Reserve space for loader-owned UTF-16 names, including names replaced after startup.
const LDR_NAME_RESERVE: u64 = 0x840;

const LDR_HASH_TABLE: &str = "ldr_hash_table";
const LDR_HASH_BUCKETS: u64 = 32;

fn named_export(
    maps: &Maps,
    base: u64,
    directory: u64,
    names: u64,
    index: u64,
) -> Option<OrdinalTable> {
    let field = |offset| {
        maps.read_dword(directory.checked_add(offset)?)
            .map(u64::from)
    };
    let rva = |value: u64| base.checked_add(value).filter(|_| value != 0);
    if directory == 0 || names == 0 || index >= field(ImageExportDirectory::NUMBER_OF_NAMES_OFFSET)?
    {
        return None;
    }
    let name_slot = names.checked_add(index.checked_mul(size_of::<u32>() as u64)?)?;
    let name = rva(maps.read_dword(name_slot)? as u64)?;
    let ordinal_tbl_rva = field(ImageExportDirectory::ADDRESS_OF_ORDINALS_OFFSET)?;
    let ordinal_tbl = rva(ordinal_tbl_rva)?;
    let ordinal = maps.read_word(ordinal_tbl.checked_add(index * size_of::<u16>() as u64)?)? as u64;
    if ordinal >= field(ImageExportDirectory::NUMBER_OF_FUNCTIONS_OFFSET)? {
        return None;
    }
    let func_addr_tbl_rva = field(ImageExportDirectory::ADDRESS_OF_FUNCTIONS_OFFSET)?;
    let func_addr_tbl = rva(func_addr_tbl_rva)?;
    let func_rva =
        maps.read_dword(func_addr_tbl.checked_add(ordinal * size_of::<u32>() as u64)?)? as u64;
    let func_va = rva(func_rva)?;
    let func_name = maps.read_string(name);
    if func_name.is_empty() {
        return None;
    }
    Some(OrdinalTable {
        func_name,
        ordinal_tbl_rva,
        ordinal_tbl,
        ordinal,
        func_addr_tbl_rva,
        func_addr_tbl,
        func_rva,
        func_va,
    })
}

pub(crate) fn module_basename(path: &str) -> &str {
    path.rsplit_once(['\\', '/']).map_or(path, |(_, name)| name)
}

struct LdrNames<'a> {
    full: String,
    base: &'a str,
    full_capacity: u16,
    base_capacity: u16,
}

impl<'a> LdrNames<'a> {
    fn new(path: &'a str) -> Option<Self> {
        let base = module_basename(path);
        let full = if base == path {
            format!(r"C:\Windows\System32\{path}")
        } else {
            path.to_owned()
        };
        Some(Self {
            full_capacity: unicode_capacity(&full).ok()?,
            base_capacity: unicode_capacity(base).ok()?,
            full,
            base,
        })
    }

    fn storage_size(&self) -> u64 {
        self.full_capacity as u64
    }

    fn basename_offset(&self) -> u16 {
        self.full_capacity - self.base_capacity
    }

    // Windows keeps ntdll's base name in the DLL itself. Other modules
    // normally point at the final component of FullDllName.
    fn image_basename(&self, emu: &Emu, base: u64) -> Option<u64> {
        if base == 0
            || !self.base.eq_ignore_ascii_case("ntdll.dll")
            || emu.maps.get_map_by_name("ntdll.pe")?.get_base() != base
        {
            return None;
        }
        let literal: Vec<_> = "ntdll.dll"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        for section in ["ntdll.rdata", "ntdll.text"] {
            let Some(map) = emu.maps.get_map_by_name(section) else {
                continue;
            };
            let bytes = map.get_bytes();
            let mut offsets = memmem::find_iter(&bytes, &literal)
                .filter(|offset| offset.is_multiple_of(size_of::<u16>()));
            if let Some(offset) = offsets.next()
                && offsets.next().is_none()
            {
                return map.get_base().checked_add(offset as u64);
            }
        }
        None
    }
}

fn hash_links_offset(emu: &Emu) -> u64 {
    if emu.cfg.arch.is_64bits() {
        LdrDataTableEntry64::HASH_LINKS_OFFSET
    } else {
        LdrDataTableEntry::HASH_LINKS_OFFSET
    }
}

// The guest loader owns its private table in SSDT mode. WinAPI keeps the
// bucket heads in a separate guest map so snapshots preserve all links.
fn init_ldr_hash_table(emu: &mut Emu, image: u64, path: &str) -> Result<(), MwemuError> {
    if emu.cfg.emulate_winapi {
        return Ok(());
    }

    let width = pointer_size(emu);
    let stride = 2 * width;
    let size = LDR_HASH_BUCKETS * stride;
    let table = emu
        .maps
        .alloc_rw_pages(LDR_HASH_TABLE, size)
        .ok_or_else(|| MwemuError::new("cannot allocate the loader hash table"))?
        .get_base();
    for bucket in 0..LDR_HASH_BUCKETS {
        let head = table + bucket * stride;
        if !write_pointer(emu, head, head) || !write_pointer(emu, head + width, head) {
            return Err(MwemuError::new("cannot initialize the loader hash table"));
        }
    }
    link_ldr_hash(emu, image, module_basename(path))
}

fn link_ldr_hash(emu: &mut Emu, entry: u64, name: &str) -> Result<(), MwemuError> {
    if emu.cfg.emulate_winapi {
        return Ok(());
    }
    let Some(table) = emu.maps.get_map_by_name(LDR_HASH_TABLE) else {
        // Older snapshots and externally supplied PEBs have no host-owned index.
        return Ok(());
    };

    let width = pointer_size(emu);
    let bucket = hash_unicode_string(&name.to_uppercase()) as u64 % LDR_HASH_BUCKETS;
    let head = table.get_base() + bucket * 2 * width;
    append_ldr_node(emu, head, entry + hash_links_offset(emu))
}

fn append_ldr_node(emu: &mut Emu, head: u64, node: u64) -> Result<(), MwemuError> {
    let width = pointer_size(emu);
    let tail = read_pointer(emu, head + width)
        .filter(|&tail| tail != 0 && read_pointer(emu, tail) == Some(head))
        .ok_or_else(|| MwemuError::new("invalid loader list tail"))?;
    let links = [
        (node, head),
        (node + width, tail),
        (tail, node),
        (head + width, node),
    ];
    // Check both neighbors before changing either side of the list.
    if links.iter().any(|&(addr, _)| !writable_pointer(emu, addr)) {
        return Err(MwemuError::new("loader list is not writable"));
    }
    for (addr, value) in links {
        if !write_pointer(emu, addr, value) {
            return Err(MwemuError::new("cannot append a loader entry"));
        }
    }
    Ok(())
}

/// Remove a loader-owned entry from the three module lists and its hash bucket.
pub(crate) fn unlink_dynamic_entry(emu: &mut Emu, entry: u64) {
    let width = pointer_size(emu);
    let list_size = 2 * width;
    let head32 = if width == 4 {
        emu.maps
            .get_map_by_name("peb")
            .and_then(|peb| emu.maps.read_dword(peb.get_base() + Peb::LDR_OFFSET))
            .map(u64::from)
    } else {
        None
    };
    let hash_offset = (!emu.cfg.emulate_winapi && emu.maps.exists_mapname(LDR_HASH_TABLE))
        .then(|| hash_links_offset(emu));
    let mut unlink = |offset: u64, header: Option<u64>| {
        let Some((node, blink)) = entry
            .checked_add(offset)
            .and_then(|node| Some((node, node.checked_add(width)?)))
        else {
            return;
        };
        let (Some(next), Some(prev)) = (read_pointer(emu, node), read_pointer(emu, blink)) else {
            return;
        };
        let Some(next_blink) = next.checked_add(width) else {
            return;
        };
        if next != 0
            && prev != 0
            && read_pointer(emu, prev) == Some(node)
            && read_pointer(emu, next_blink) == Some(node)
        {
            write_pointer(emu, prev, next);
            write_pointer(emu, next_blink, prev);
            if let Some(head) = header {
                if read_pointer(emu, head) == Some(node) {
                    write_pointer(emu, head, next);
                }
                if read_pointer(emu, head + width) == Some(node) {
                    write_pointer(emu, head + width, prev);
                }
            }
        }
    };
    for offset in [0, list_size, list_size * 2] {
        unlink(
            offset,
            head32.map(|ldr| ldr + PebLdrData::IN_LOAD_ORDER_MODULE_LIST_OFFSET + offset),
        );
    }
    if let Some(offset) = hash_offset {
        unlink(offset, None);
    }
    emu.maps.dealloc(entry);
}

fn unicode_capacity(text: &str) -> Result<u16, MwemuError> {
    let bytes = (text.encode_utf16().count() + 1) * size_of::<u16>();
    u16::try_from(bytes).map_err(|_| MwemuError::new("string exceeds UNICODE_STRING capacity"))
}

/// Build the guest command line from its image path and the configured raw arguments.
pub(crate) fn command_line(emu: &Emu, image: &str) -> String {
    if let Some(child) = &emu.windows_child {
        return child.command_line.clone();
    }
    let arguments = &emu.cfg.arguments;
    let mut line = if image.contains([' ', '\t']) {
        format!("\"{image}\"")
    } else {
        image.to_owned()
    };
    if !arguments.is_empty() && !arguments.starts_with([' ', '\t']) {
        line.push(' ');
    }
    line.push_str(arguments);
    line
}
