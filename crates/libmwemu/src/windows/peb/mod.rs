use std::mem::offset_of;

use goblin::pe::header::{SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC};
use goblin::pe::optional_header::{
    SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64, SIZEOF_WINDOWS_FIELDS_32,
    SIZEOF_WINDOWS_FIELDS_64, StandardFields64,
};

use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::Maps;
use crate::winapi::common::memory::{pointer_size, read_pointer, writable_pointer, write_pointer};
use crate::windows::hash_unicode_string;
use crate::windows::structures::{
    ImageExportDirectory, LdrDataTableEntry, LdrDataTableEntry64, OrdinalTable, Peb, PebLdrData,
};

pub mod peb32;
pub mod peb64;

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
        u64::from(self.full_capacity) + u64::from(self.base_capacity)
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
    let tail = read_pointer(emu, head + width)
        .filter(|&tail| tail != 0 && read_pointer(emu, tail) == Some(head))
        .ok_or_else(|| MwemuError::new("invalid loader hash chain"))?;
    let node = entry + hash_links_offset(emu);
    let links = [
        (node, head),
        (node + width, tail),
        (tail, node),
        (head + width, node),
    ];
    // Check both neighbors before changing either side of the list.
    if links.iter().any(|&(addr, _)| !writable_pointer(emu, addr)) {
        return Err(MwemuError::new("loader hash chain is not writable"));
    }
    for (addr, value) in links {
        if !write_pointer(emu, addr, value) {
            return Err(MwemuError::new("cannot link the loader hash entry"));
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

fn map_wide_string(
    maps: &mut Maps,
    name: &str,
    text: &str,
    capacity: u16,
) -> Result<u32, MwemuError> {
    let map = maps
        .alloc_rw_pages(name, capacity as u64)
        .ok_or_else(|| MwemuError::new(&format!("cannot allocate process parameter {name}")))?;
    let base = map.get_base();
    let address = u32::try_from(base)
        .map_err(|_| MwemuError::new("process parameter exceeds x86 address space"))?;
    map.write_wide_string(base, text);
    Ok(address)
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
