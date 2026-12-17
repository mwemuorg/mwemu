use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::str::from_utf8;

use byteorder::{LE, ReadBytesExt};
use goblin::mach::constants::cputype::{CPU_TYPE_ARM64, CPU_TYPE_X86_64};
use goblin::mach::fat::FAT_CIGAM;
use goblin::mach::header::{MH_DYLIB, MH_KEXT_BUNDLE, MH_MAGIC_64};
use goblin::mach::symbols::{N_EXT, N_SECT, N_TYPE};
use goblin::mach::{Mach, MachO};

use crate::arch::Arch;
use goblin::mach::load_command::CommandVariant;

use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::mem64::Permission;

// Chained fixup pointer format constants
const DYLD_CHAINED_PTR_64_OFFSET: u16 = 6;
const DYLD_CHAINED_IMPORT: u32 = 1;
const DYLD_CHAINED_PTR_START_NONE: u16 = u16::MAX;

#[derive(Debug)]
pub struct Macho64Segment {
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub data: Vec<u8>,
    pub initprot: u32, // VM_PROT_READ=1, VM_PROT_WRITE=2, VM_PROT_EXECUTE=4
}

#[derive(Debug)]
pub struct Macho64 {
    pub bin: Vec<u8>,
    pub entry: u64,
    pub old_style_entry: bool,
    pub segments: Vec<Macho64Segment>,
    pub addr_to_symbol: HashMap<u64, String>,
    /// Byte offset of the active Mach-O slice inside `bin`. `0` for plain
    /// Mach-O containers; non-zero when `bin` is a FAT (CAFEBABE) container
    /// and we picked an arch slice further into the file. Load-command
    /// `dataoff`/`fileoff` fields are relative to the *slice* start, so any
    /// raw indexing into `bin` for those needs to add this offset.
    pub slice_offset: u64,
}

/// A resolved chained fixup bind entry: GOT address -> import ordinal
#[derive(Debug)]
pub struct ChainedBind {
    pub got_vmaddr: u64,
    pub import_ordinal: u32,
}

/// A chained-fixup rebase. `target` is an absolute vmaddr, or an offset from
/// the image base when `relative`; `high8` is the pointer's top byte.
#[derive(Debug, PartialEq, Eq)]
pub struct ChainedRebase {
    pub vmaddr: u64,
    pub target: u64,
    pub high8: u64,
    pub relative: bool,
}

/// An import from the chained fixups import table
#[derive(Debug)]
pub struct ChainedImport {
    pub name: String,
    pub lib_ordinal: i8,
    pub weak: bool,
}

struct ChainedFixups<'a> {
    starts: &'a [u8],
    imports: Vec<ChainedImport>,
}

impl<'a> ChainedFixups<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let mut header = data;
        let _version = header.read_u32::<LE>().ok()?;
        let starts = header.read_u32::<LE>().ok()? as usize;
        let imports = header.read_u32::<LE>().ok()? as usize;
        let symbols = header.read_u32::<LE>().ok()? as usize;
        let count = header.read_u32::<LE>().ok()?;
        let format = header.read_u32::<LE>().ok()?;
        let mut table = data.get(imports..)?;
        let names = data.get(symbols..)?;
        let mut entries = Vec::new();
        if count != 0 && format != DYLD_CHAINED_IMPORT {
            log::warn!("macho64: unsupported chained import format {format}");
        } else {
            for _ in 0..count {
                let raw = table.read_u32::<LE>().ok()?;
                // DYLD_CHAINED_IMPORT packs an 8-bit ordinal, a weak bit and a 23-bit name offset.
                let name = names.get((raw >> 9) as usize..)?;
                let end = name.iter().position(|&b| b == 0)?;
                entries.push(ChainedImport {
                    name: from_utf8(&name[..end]).ok()?.to_owned(),
                    lib_ordinal: raw as i8,
                    weak: raw & (1 << 8) != 0,
                });
            }
        }
        let starts = data.get(starts..)?;
        let mut offsets = starts;
        let segments = offsets.read_u32::<LE>().ok()? as usize;
        offsets.get(..segments.checked_mul(size_of::<u32>())?)?;
        Some(Self {
            starts,
            imports: entries,
        })
    }
}

struct ChainPages<'a> {
    page_size: usize,
    pointer_format: u16,
    offsets: &'a [u8],
}

impl<'a> ChainPages<'a> {
    fn parse(mut segment: &'a [u8]) -> Option<Self> {
        let _size = segment.read_u32::<LE>().ok()?;
        let page_size = segment.read_u16::<LE>().ok()? as usize;
        let pointer_format = segment.read_u16::<LE>().ok()?;
        let _segment_offset = segment.read_u64::<LE>().ok()?;
        let _max_valid_pointer = segment.read_u32::<LE>().ok()?;
        let count = segment.read_u16::<LE>().ok()? as usize;
        let offsets = segment.get(..count * size_of::<u16>())?;
        Some(Self {
            page_size,
            pointer_format,
            offsets,
        })
    }
}

impl Macho64 {
    fn read_magic_and_cputype(filename: &str) -> Option<(u32, u32)> {
        let mut f = match fs::File::open(filename) {
            Ok(f) => f,
            Err(_) => return None,
        };
        let mut buf = [0u8; 8];
        if f.read_exact(&mut buf).is_err() {
            return None;
        }
        let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let cputype = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        Some((magic, cputype))
    }

    /// Detect a 64-bit AArch64 Mach-O file by reading the first 8 bytes.
    pub fn is_macho64_aarch64(filename: &str) -> bool {
        if let Some((magic, cpu)) = Self::read_magic_and_cputype(filename) {
            if magic == MH_MAGIC_64 && cpu == CPU_TYPE_ARM64 {
                return true;
            }

            if magic == FAT_CIGAM {
                return true;
            }
        }

        false
    }

    /// Detect a Mach-O kernel extension (`MH_KEXT_BUNDLE`). A kext is also an
    /// arm64/x86_64 Mach-O, so this must be checked before the generic
    /// detectors to route it to the kernel-mode loader. Only plain (non-FAT)
    /// images are classified here — that is what the kext toolchain emits.
    pub fn is_macho64_kext(filename: &str) -> bool {
        let mut f = match fs::File::open(filename) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut buf = [0u8; 16];
        if f.read_exact(&mut buf).is_err() {
            return false;
        }
        let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let filetype = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        magic == MH_MAGIC_64 && filetype == MH_KEXT_BUNDLE
    }

    /// Detect a 64-bit x86_64 Mach-O file by reading the first 8 bytes.
    pub fn is_macho64_x64(filename: &str) -> bool {
        matches!(
            Self::read_magic_and_cputype(filename),
            Some((MH_MAGIC_64, CPU_TYPE_X86_64))
        )
    }

    /// Parse a 64-bit Mach-O binary using goblin.
    /// Supports plain Mach-O and FAT/universal binaries.
    pub fn parse(filename: &str) -> Result<Macho64, MwemuError> {
        Self::parse_image(filename, None)
    }

    pub(crate) fn parse_dylib(filename: &str, arch: Arch) -> Result<Self, MwemuError> {
        let cpu = match arch {
            Arch::Aarch64 => CPU_TYPE_ARM64,
            Arch::X86_64 => CPU_TYPE_X86_64,
            Arch::X86 => return Err(MwemuError::new("unsupported Mach-O architecture")),
        };
        Self::parse_image(filename, Some(cpu))
    }

    fn parse_image(filename: &str, dylib_cpu: Option<u32>) -> Result<Self, MwemuError> {
        let bin = fs::read(filename)
            .map_err(|e| MwemuError::new(&format!("cannot read macho binary: {}", e)))?;

        let macho = Mach::parse(&bin)
            .map_err(|e| MwemuError::new(&format!("cannot parse macho binary: {}", e)))?;

        let (macho, slice_offset) = match macho {
            Mach::Binary(m) => (m, 0),
            Mach::Fat(fat) => {
                let cpu = dylib_cpu.unwrap_or(CPU_TYPE_ARM64);
                let arch = fat
                    .iter_arches()
                    .find_map(|entry| entry.ok().filter(|a| a.cputype == cpu))
                    .ok_or_else(|| MwemuError::new("missing guest architecture in FAT Mach-O"))?;
                let slice = MachO::parse(arch.slice(&bin), 0)
                    .map_err(|e| MwemuError::new(&format!("cannot parse Mach-O slice: {e}")))?;
                (slice, arch.offset as u64)
            }
        };
        if let Some(cpu) = dylib_cpu
            && (macho.header.cputype != cpu || macho.header.filetype != MH_DYLIB)
        {
            return Err(MwemuError::new(&format!(
                "not a matching Mach-O dylib: {filename}"
            )));
        }

        if !macho.is_64 {
            return Err(MwemuError::new("not a 64-bit Mach-O"));
        }

        let entry = macho.entry;
        let old_style_entry = macho.old_style_entry;

        let mut segments = Vec::new();

        for segment in &macho.segments {
            let name = segment
                .name()
                .map_err(|e| MwemuError::new(&format!("cannot read segment name: {}", e)))?
                .to_string();

            if name == "__PAGEZERO" {
                continue;
            }

            if segment.filesize > segment.vmsize && dylib_cpu.is_some() {
                return Err(MwemuError::new("dylib segment exceeds its virtual size"));
            }
            let data = segment.data.to_vec();

            segments.push(Macho64Segment {
                name,
                vmaddr: segment.vmaddr,
                vmsize: segment.vmsize,
                data,
                initprot: segment.initprot,
            });
        }

        Ok(Macho64 {
            bin,
            entry,
            old_style_entry,
            segments,
            addr_to_symbol: HashMap::new(),
            slice_offset,
        })
    }

    pub fn parse_prev(filename: &str) -> Result<Macho64, MwemuError> {
        Self::parse(filename)
    }

    pub(crate) fn preferred_base(&self) -> Result<u64, MwemuError> {
        self.segments
            .iter()
            .filter(|segment| segment.vmsize != 0)
            .map(|segment| segment.vmaddr)
            .min()
            .ok_or_else(|| MwemuError::new("Mach-O has no mapped segments"))
    }

    pub fn load(&self, maps: &mut Maps) {
        for seg in &self.segments {
            if seg.vmsize == 0 {
                continue;
            }

            let perm = prot_to_permission(seg.initprot);

            let mem = match maps.create_map(&seg.name, seg.vmaddr, seg.vmsize, perm) {
                Ok(m) => m,
                Err(_) => {
                    log::warn!(
                        "cannot create map for segment '{}' at 0x{:x}, skipping",
                        seg.name,
                        seg.vmaddr
                    );
                    continue;
                }
            };

            if !seg.data.is_empty() {
                mem.force_write_bytes(seg.vmaddr, &seg.data);
            }
        }
    }

    /// Get the list of dependent dylib paths from load commands.
    /// Supports plain Mach-O and FAT/universal binaries.
    pub fn get_libs(&self) -> Vec<String> {
        let Ok(macho) = self.reparse() else {
            log::warn!("macho64: cannot re-parse for libs");
            return vec![];
        };
        macho
            .libs
            .iter()
            .skip(1) // Ordinal zero is the image itself, including LC_ID_DYLIB.
            .map(|l| l.to_string())
            .collect()
    }

    fn reparse(&self) -> Result<MachO<'_>, MwemuError> {
        let slice = self
            .bin
            .get(self.slice_offset as usize..)
            .ok_or_else(|| MwemuError::new("invalid Mach-O slice offset"))?;
        MachO::parse(slice, 0).map_err(|e| MwemuError::new(&format!("cannot parse Mach-O: {e}")))
    }

    pub fn get_libs_prev(&self) -> Vec<String> {
        self.get_libs()
    }

    /// Get exported symbols with their offsets (relative to binary load address).
    ///
    /// Tries the LC_DYLD_INFO export trie first, then falls back to (or
    /// supplements with) the LC_SYMTAB nlist entries.  arm64e dylibs extracted
    /// from the dyld shared cache often have an empty or missing export trie
    /// while their nlist symbol table is intact.
    pub fn get_exports(&self) -> Vec<(String, u64)> {
        let Ok(macho) = self.reparse() else {
            log::warn!("macho64: cannot re-parse for exports");
            return vec![];
        };
        let mut result: Vec<(String, u64)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // 1. Export trie (preferred — contains only public exports).
        if let Ok(exports) = macho.exports() {
            for e in &exports {
                if e.offset != 0 && seen.insert(e.name.clone()) {
                    result.push((e.name.clone(), e.offset));
                }
            }
        }

        // 2. Symbol table (nlist) — pick globally-visible defined symbols.
        //    nlist n_value is an absolute virtual address in the dylib's own
        //    address space.  Convert to a 0-based offset by subtracting the
        //    base vmaddr of the __TEXT segment (the lowest mapped segment).
        if let Some(ref symbols) = macho.symbols {
            let Ok(text_base) = self.preferred_base() else {
                return result;
            };

            for (name, nlist) in symbols.iter().flatten() {
                let is_external = nlist.n_type & N_EXT != 0;
                let is_defined = (nlist.n_type & N_TYPE) == N_SECT;
                if is_external && is_defined && nlist.n_value != 0 {
                    let Some(offset) = nlist.n_value.checked_sub(text_base) else {
                        continue;
                    };
                    let name = name.to_string();
                    if seen.insert(name.clone()) {
                        result.push((name, offset));
                    }
                }
            }
        }

        result
    }

    /// Parse chained fixups to extract imports and their GOT bind/rebase locations.
    pub fn parse_chained_fixups(
        &self,
    ) -> (Vec<ChainedImport>, Vec<ChainedBind>, Vec<ChainedRebase>) {
        let Ok(macho) = self.reparse() else {
            log::warn!("macho64: cannot re-parse for fixups");
            return (vec![], vec![], vec![]);
        };

        let mut imports = Vec::new();
        let mut binds = Vec::new();
        let mut rebases = Vec::new();

        for lc in &macho.load_commands {
            if let CommandVariant::DyldChainedFixups(cmd) = &lc.command {
                // `dataoff` is relative to the Mach-O slice start. For FAT
                // (CAFEBABE) containers the slice lives at `slice_offset`
                // inside `bin`; without this adjustment we'd index into the
                // FAT header bytes (or far past the end of `bin`).
                let Some(data) = self
                    .slice_offset
                    .checked_add(cmd.dataoff as u64)
                    .and_then(|offset| usize::try_from(offset).ok())
                    .and_then(|offset| self.bin.get(offset..))
                    .and_then(|tail| tail.get(..cmd.datasize as usize))
                    .and_then(ChainedFixups::parse)
                else {
                    log::warn!("macho64: incomplete chained fixups");
                    continue;
                };
                imports.extend(data.imports);
                let mut offsets = data.starts;
                let Ok(count) = offsets.read_u32::<LE>() else {
                    continue;
                };
                for segment in macho.segments.iter().take(count as usize) {
                    let Ok(offset) = offsets.read_u32::<LE>() else {
                        break;
                    };
                    if offset == 0 {
                        continue;
                    }
                    let Some(pages) = data
                        .starts
                        .get(offset as usize..)
                        .and_then(ChainPages::parse)
                    else {
                        log::warn!("macho64: incomplete chained segment at offset {offset}");
                        continue;
                    };
                    let Some(file_base) = self.slice_offset.checked_add(segment.fileoff) else {
                        continue;
                    };
                    for (page, bytes) in pages.offsets.chunks_exact(size_of::<u16>()).enumerate() {
                        let start = u16::from_le_bytes([bytes[0], bytes[1]]);
                        if start == DYLD_CHAINED_PTR_START_NONE {
                            continue;
                        }
                        let delta = page as u64 * pages.page_size as u64 + start as u64;
                        let Some(file) = file_base
                            .checked_add(delta)
                            .and_then(|n| usize::try_from(n).ok())
                        else {
                            break;
                        };
                        let Some(address) = segment.vmaddr.checked_add(delta) else {
                            break;
                        };
                        self.walk_chain(
                            pages.pointer_format,
                            file,
                            address,
                            &mut binds,
                            &mut rebases,
                        );
                    }
                }
            }
        }

        (imports, binds, rebases)
    }

    /// Walk a chain of fixup pointers starting at file_off/vmaddr.
    fn walk_chain(
        &self,
        pointer_format: u16,
        mut file_off: usize,
        mut vmaddr: u64,
        binds: &mut Vec<ChainedBind>,
        rebases: &mut Vec<ChainedRebase>,
    ) {
        while let Some(bytes) = self.bin.get(file_off..).and_then(|b| b.first_chunk::<8>()) {
            let raw = u64::from_le_bytes(*bytes);

            let (bind, next, ordinal, stride) = match pointer_format {
                // DYLD_CHAINED_PTR_ARM64E (1) / ARM64E_KERNEL (7) /
                // ARM64E_USERLAND24 (12): auth:1@63, bind:1@62, next:11@51..61.
                // Ordinal is 24-bit only for USERLAND24; 16-bit otherwise. The
                // KERNEL format (kexts) chains in 4-byte strides, the others 8.
                1 | 7 | 12 => {
                    let bind = (raw >> 62) & 1;
                    let next = ((raw >> 51) & 0x7FF) as usize;
                    let ordinal_mask = if pointer_format == 12 {
                        0xFF_FFFF
                    } else {
                        0xFFFF
                    };
                    let stride = if pointer_format == 7 { 4 } else { 8 };
                    (bind, next, (raw & ordinal_mask) as u32, stride)
                }
                // DYLD_CHAINED_PTR_64 (2) / DYLD_CHAINED_PTR_64_OFFSET (6):
                //   bind:1@63, next:12@51..62, ordinal:24@0..23
                DYLD_CHAINED_PTR_64_OFFSET | 2 => {
                    let bind = raw >> 63;
                    let next = ((raw >> 51) & 0xFFF) as usize;
                    (bind, next, (raw & 0xFF_FFFF) as u32, 4usize)
                }
                _ => {
                    log::warn!(
                        "macho64: unsupported chained pointer format {} at 0x{:x}",
                        pointer_format,
                        vmaddr
                    );
                    break;
                }
            };

            if bind == 1 {
                binds.push(ChainedBind {
                    got_vmaddr: vmaddr,
                    import_ordinal: ordinal,
                });
            } else {
                rebases.push(decode_rebase(pointer_format, raw, vmaddr));
            }

            if next == 0 {
                break;
            }
            let delta = next * stride;
            let Some(file) = file_off.checked_add(delta) else {
                break;
            };
            let Some(address) = vmaddr.checked_add(delta as u64) else {
                break;
            };
            file_off = file;
            vmaddr = address;
        }
    }
}

/// Decode a non-bind chained pointer per `dyld_chained_fixups.h`.
/// Plain ARM64E (1) and PTR_64 (2) rebases hold an absolute vmaddr; the
/// userland/offset/kernel formats (6, 7, 12) and every authenticated rebase
/// hold an offset from the image base. Authenticated pointers carry a 32-bit
/// target; plain ARM64E-family pointers a 43-bit target plus a high byte.
fn decode_rebase(pointer_format: u16, raw: u64, vmaddr: u64) -> ChainedRebase {
    let auth = matches!(pointer_format, 1 | 7 | 12) && raw >> 63 == 1;
    let (target, high8) = match pointer_format {
        _ if auth => (raw & 0xFFFF_FFFF, 0),
        1 | 7 | 12 => (raw & 0x7FF_FFFF_FFFF, (raw >> 43) & 0xFF),
        _ => (raw & 0xF_FFFF_FFFF, (raw >> 36) & 0xFF),
    };
    ChainedRebase {
        vmaddr,
        target,
        high8,
        relative: auth || matches!(pointer_format, 6 | 7 | 12),
    }
}

pub(crate) fn prot_to_permission(prot: u32) -> Permission {
    let r = prot & 1 != 0; // VM_PROT_READ
    let w = prot & 2 != 0; // VM_PROT_WRITE
    let x = prot & 4 != 0; // VM_PROT_EXECUTE

    match (r, w, x) {
        (true, true, true) => Permission::READ_WRITE_EXECUTE,
        (true, true, false) => Permission::READ_WRITE,
        (true, false, true) => Permission::READ_EXECUTE,
        (true, false, false) => Permission::READ,
        (false, true, false) => Permission::WRITE,
        (false, false, true) => Permission::EXECUTE,
        _ => Permission::READ_WRITE, // fallback
    }
}

#[cfg(test)]
mod tests {
    use super::{ChainPages, ChainedFixups, ChainedRebase, DYLD_CHAINED_IMPORT, decode_rebase};

    #[test]
    fn chained_fixups_require_complete_tables_and_terminated_names() {
        let mut bytes = Vec::new();
        // Header, one segment offset, one import, then its symbol name.
        for value in [0u32, 28, 36, 40, 1, DYLD_CHAINED_IMPORT, 0, 1, 0, 3] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(b"_main\0");
        let table = ChainedFixups::parse(&bytes).unwrap();
        assert_eq!(table.imports[0].name, "_main");
        assert_eq!(table.imports[0].lib_ordinal, 3);
        for end in 0..bytes.len() {
            assert!(ChainedFixups::parse(&bytes[..end]).is_none(), "end={end}");
        }
        let mut segment = Vec::new();
        segment.extend(24u32.to_le_bytes());
        segment.extend(4096u16.to_le_bytes());
        segment.extend(2u16.to_le_bytes());
        segment.extend(0u64.to_le_bytes());
        segment.extend(0u32.to_le_bytes());
        segment.extend(1u16.to_le_bytes());
        assert!(ChainPages::parse(&segment).is_none());
        segment.extend(0u16.to_le_bytes());
        assert_eq!(ChainPages::parse(&segment).unwrap().page_size, 4096);
    }

    const NEXT: u64 = 5 << 51;

    fn rebase(target: u64, high8: u64, relative: bool) -> ChainedRebase {
        ChainedRebase {
            vmaddr: 0x1000,
            target,
            high8,
            relative,
        }
    }

    #[test]
    fn arm64e_plain_rebase_is_absolute() {
        let raw = NEXT | 0x1_0000_C010;
        assert_eq!(
            decode_rebase(1, raw, 0x1000),
            rebase(0x1_0000_C010, 0, false)
        );
    }

    #[test]
    fn auth_rebase_is_base_relative() {
        let raw = (1 << 63) | NEXT | (0x7 << 49) | 0x4010;
        assert_eq!(decode_rebase(1, raw, 0x1000), rebase(0x4010, 0, true));
        assert_eq!(decode_rebase(12, raw, 0x1000), rebase(0x4010, 0, true));
    }

    #[test]
    fn userland24_rebase_is_relative_with_high8() {
        let raw = NEXT | (0xAB << 43) | 0x4010;
        assert_eq!(decode_rebase(12, raw, 0x1000), rebase(0x4010, 0xAB, true));
    }

    #[test]
    fn arm64e_kernel_rebase_is_relative() {
        // Format 7 (kext) rebases are image-relative; auth carries a 32-bit
        // target, plain a 43-bit target plus high8.
        let auth = (1u64 << 63) | NEXT | 0x4010;
        assert_eq!(decode_rebase(7, auth, 0x1000), rebase(0x4010, 0, true));
        let plain = NEXT | (0xAB << 43) | 0x4010;
        assert_eq!(decode_rebase(7, plain, 0x1000), rebase(0x4010, 0xAB, true));
    }

    #[test]
    fn ptr64_uses_36bit_target() {
        let raw = NEXT | (0x12 << 36) | 0x1_0000_4000;
        assert_eq!(
            decode_rebase(2, raw, 0x1000),
            rebase(0x1_0000_4000, 0x12, false)
        );
        assert_eq!(
            decode_rebase(6, raw, 0x1000),
            rebase(0x1_0000_4000, 0x12, true)
        );
    }
}
