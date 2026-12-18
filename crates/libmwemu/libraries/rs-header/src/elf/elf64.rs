use std::collections::HashSet;
use std::str::from_utf8;

use crate::elf::loader::{ElfLoader, Perm};
use crate::elf::{ET_DYN, ET_EXEC, ElfError};
use std::collections::HashMap;

// Load addresses and segment type previously sourced from
// `libmwemu::windows::constants`. Kept here so the parser is self-contained.
const PT_LOAD: u32 = 1;
const CFG_DEFAULT_BASE: u64 = 0x3c0000;
const ELF64_DYN_BASE: u64 = 0x555555554000;
const ELF64_STA_BASE: u64 = 0x400000;

macro_rules! read_u8 {
    ($raw:expr, $off:expr) => {
        $raw[$off]
    };
}

macro_rules! read_u16_le {
    ($raw:expr, $off:expr) => {
        (($raw[$off + 1] as u16) << 8) | ($raw[$off] as u16)
    };
}

macro_rules! read_u32_le {
    ($raw:expr, $off:expr) => {
        (($raw[$off + 3] as u32) << 24)
            | (($raw[$off + 2] as u32) << 16)
            | (($raw[$off + 1] as u32) << 8)
            | ($raw[$off] as u32)
    };
}

macro_rules! read_u64_le {
    ($raw:expr, $off:expr) => {
        (($raw[$off + 7] as u64) << 56)
            | (($raw[$off + 6] as u64) << 48)
            | (($raw[$off + 5] as u64) << 40)
            | (($raw[$off + 4] as u64) << 32)
            | (($raw[$off + 3] as u64) << 24)
            | (($raw[$off + 2] as u64) << 16)
            | (($raw[$off + 1] as u64) << 8)
            | ($raw[$off] as u64)
    };
}

pub const EI_NIDENT: usize = 16;
pub const ELFCLASS64: u8 = 0x02;
// `e_machine` (architecture) values, mirroring PE's IMAGE_FILE_MACHINE_*.
pub const EM_386: u16 = 0x03;
pub const EM_X86_64: u16 = 0x3E;
pub const EM_AARCH64: u16 = 0xB7;
pub const DT_NEEDED: u64 = 1;
pub const DT_PLTRELSZ: u64 = 2;
pub const DT_NULL: u64 = 0;
pub const DT_SYMTAB: u64 = 6;
pub const DT_RELA: u64 = 7;
pub const DT_RELASZ: u64 = 8;
pub const DT_RELAENT: u64 = 9;
pub const DT_STRTAB: u64 = 5;
pub const DT_SYMENT: u64 = 11;
pub const DT_JMPREL: u64 = 23;
pub const PT_DYNAMIC: u32 = 2;
pub const STT_FUNC: u8 = 2;
pub const STT_OBJECT: u8 = 1;
pub const R_X86_64_64: u32 = 1;
pub const R_X86_64_GLOB_DAT: u32 = 6;
pub const R_X86_64_JUMP_SLOT: u32 = 7;
pub const R_X86_64_RELATIVE: u32 = 8;
pub const R_X86_64_IRELATIVE: u32 = 37;
pub const STT_GNU_IFUNC: u8 = 10;
pub const R_AARCH64_GLOB_DAT: u32 = 1025;
pub const R_AARCH64_JUMP_SLOT: u32 = 1026;
pub const R_AARCH64_RELATIVE: u32 = 0x403;
pub const R_AARCH64_IRELATIVE: u32 = 0x408;
// ELF identification byte values per ELF ABI gabi4+ ch4.eheader.
const ELFMAG0: u8 = 0x7f;
const ELFMAG1: u8 = b'E';
const ELFMAG2: u8 = b'L';
const ELFMAG3: u8 = b'F';
const EV_CURRENT: u8 = 1;
const ELFDATA2LSB: u8 = 1;
// Extended-numbering sentinels: when `e_shnum`/`e_phnum`/`e_shstrndx`
// reach `SHN_LORESERVE` (0xff00) the actual value lives in the matching
// field of the section header at index 0.
const SHN_LORESERVE: u16 = 0xff00;
const SHN_UNDEF: u16 = 0;
const SHN_XINDEX: u16 = 0xffff;
const PN_XNUM: u16 = 0xffff;
// Upper bounds mirror LIEF `Parser::NB_MAX_*` to keep accidental huge
// allocations and OOM-path slices bounded.
const MAX_PHDR_ENTRIES: usize = 0x10_000;
const MAX_SHDR_ENTRIES: usize = 0x10_000;
const STR_TAB_LIMIT: usize = 0x400_000;

fn check_elf64_ident(bin: &[u8]) -> Result<(), ElfError> {
    if bin.len() < 64 {
        return Err(ElfError::new(
            "elf64 image too small for its header (need 64 bytes)",
        ));
    }
    if bin[0] != ELFMAG0 || bin[1] != ELFMAG1 || bin[2] != ELFMAG2 || bin[3] != ELFMAG3 {
        return Err(ElfError::new("e_ident magic mismatch"));
    }
    if bin[4] != ELFCLASS64 {
        return Err(ElfError::new("e_ident EI_CLASS is not ELFCLASS64"));
    }
    if bin[5] != ELFDATA2LSB {
        return Err(ElfError::new(
            "rs-header only parses ELFDATA2LSB images (e_ident EI_DATA != 1)",
        ));
    }
    if bin[6] != EV_CURRENT {
        return Err(ElfError::new("e_ident EI_VERSION is not EV_CURRENT"));
    }
    Ok(())
}

/// Resolve the ELF64 extended-header counts. The ABI places the actual
/// program/section counts and the section-name-table index in section
/// header 0 when any of `e_phnum`/`e_shnum`/`e_shstrndx` reach the
/// reserved sentinel range. When the section-header table is itself
/// absent (`e_shoff == 0`), the non-extended values are used directly.
fn resolve_extended_counts_64(
    bin: &[u8],
    ehdr: &Elf64Ehdr,
) -> Result<(usize, usize, usize), ElfError> {
    let shoff = ehdr.e_shoff as usize;
    let shent = ehdr.e_shentsize as usize;

    let table_present = shoff != 0
        && shent >= core::mem::size_of::<Elf64Shdr>()
        && shoff.checked_add(shent).is_some_and(|end| end <= bin.len());
    let s0: Option<Elf64Shdr> = if table_present {
        Some(Elf64Shdr::parse(bin, shoff))
    } else {
        None
    };

    // `e_phnum == PN_XNUM` => real program-header count is `sh_info` of
    // section header 0.
    let phnum_raw = ehdr.e_phnum as usize;
    let phnum = if phnum_raw == PN_XNUM as usize {
        match &s0 {
            Some(h) => h.sh_info as usize,
            None => return Err(ElfError::new("PN_XNUM but no section header 0")),
        }
    } else {
        phnum_raw
    };

    // `e_shnum == 0` is the extended-numbering sentinel only when a
    // section-header table exists; otherwise it just means "no sections".
    let shnum_raw = ehdr.e_shnum as usize;
    let shnum = if shnum_raw == 0 {
        match &s0 {
            Some(h) => h.sh_size as usize,
            None => 0,
        }
    } else if shnum_raw >= SHN_LORESERVE as usize {
        match &s0 {
            Some(h) => h.sh_size as usize,
            None => {
                return Err(ElfError::new(
                    "e_shnum in SHN_LORESERVE range but no section header 0",
                ));
            }
        }
    } else {
        shnum_raw
    };

    let shstrndx_raw = ehdr.e_shstrndx as usize;
    let shstrndx = if shstrndx_raw == SHN_XINDEX as usize {
        match &s0 {
            Some(h) => h.sh_link as usize,
            None => return Err(ElfError::new("SHN_XINDEX but no section header 0")),
        }
    } else if shstrndx_raw >= SHN_LORESERVE as usize {
        return Err(ElfError::new(
            "e_shstrndx in SHN_LORESERVE range without SHN_XINDEX",
        ));
    } else {
        shstrndx_raw
    };

    Ok((phnum, shnum, shstrndx))
}

#[derive(Debug)]
pub struct Elf64 {
    pub base: u64,
    pub bin: Vec<u8>,
    pub elf_hdr: Elf64Ehdr,
    pub elf_phdr: Vec<Elf64Phdr>,
    pub elf_shdr: Vec<Elf64Shdr>,
    pub elf_strtab: Vec<u8>, // no sense, use offset instead repeat the blob
    pub init: Option<u64>,
    pub elf_dynsym: Vec<Elf64Sym>,
    pub elf_dynstr_off: u64,
    pub elf_got_off: u64,
    pub needed_libs: Vec<String>,
    pub sym_to_addr: HashMap<String, u64>,
    pub addr_to_symbol: HashMap<u64, String>,
    /// When true, `load()` maps the image by PT_LOAD segments (covering the ELF
    /// header and program headers, exactly like the kernel/mmap) instead of by
    /// sections. Required to run the real ld.so / libc code.
    pub segment_mode: bool,
}

impl Elf64 {
    /// Parse an ELF64 image from its raw bytes. The struct keeps an owned copy
    /// of the bytes (relocations and symbol resolution read them at load time).
    pub fn parse(raw: &[u8]) -> Result<Elf64, ElfError> {
        check_elf64_ident(raw)?;
        let bin = raw.to_vec();

        let ehdr: Elf64Ehdr = Elf64Ehdr::parse(&bin);

        let mut ephdr: Vec<Elf64Phdr> = Vec::new();
        let mut eshdr: Vec<Elf64Shdr> = Vec::new();

        // Resolve extended counts first.
        let (phnum, shnum, shstrndx) = resolve_extended_counts_64(&bin, &ehdr)?;

        // Program headers: bounded, fallible walk.
        let phent_sz = ehdr.e_phentsize as usize;
        // A relocatable object (ET_REL, e.g. a kernel module) has no program
        // headers at all, and records that as `e_phnum = e_phentsize = 0`.
        // Only a table that actually has entries needs a valid entry size.
        if phnum > 0 && phent_sz < core::mem::size_of::<Elf64Phdr>() {
            return Err(ElfError::new("e_phentsize smaller than sizeof(Elf64_Phdr)"));
        }
        if phnum > MAX_PHDR_ENTRIES {
            return Err(ElfError::new("e_phnum exceeds MAX_PHDR_ENTRIES"));
        }
        let ph_table_bytes = phnum
            .checked_mul(phent_sz)
            .ok_or_else(|| ElfError::new("e_phnum * e_phentsize overflows usize"))?;
        let phoff = ehdr.e_phoff as usize;
        if phnum > 0
            && phoff
                .checked_add(ph_table_bytes)
                .is_none_or(|end| end > bin.len())
        {
            return Err(ElfError::new(
                "program-header table extends past end of image",
            ));
        }
        ephdr
            .try_reserve_exact(phnum)
            .map_err(|_| ElfError::new("allocating program-header vector"))?;
        let mut off = phoff;
        for _ in 0..phnum {
            ephdr.push(Elf64Phdr::parse(&bin, off));
            off += phent_sz;
        }

        // Section headers: bounded, fallible walk.
        let shent_sz = ehdr.e_shentsize as usize;
        if shnum > 0 && shent_sz < core::mem::size_of::<Elf64Shdr>() {
            return Err(ElfError::new("e_shentsize smaller than sizeof(Elf64_Shdr)"));
        }
        if shnum > MAX_SHDR_ENTRIES {
            return Err(ElfError::new("e_shnum exceeds MAX_SHDR_ENTRIES"));
        }
        let sh_table_bytes = shnum
            .checked_mul(shent_sz)
            .ok_or_else(|| ElfError::new("e_shnum * e_shentsize overflows usize"))?;
        let shoff = ehdr.e_shoff as usize;
        if shoff == 0 && shnum > 0 {
            return Err(ElfError::new(
                "section-header table offset is zero yet e_shnum > 0",
            ));
        }
        if shnum > 0
            && shoff
                .checked_add(sh_table_bytes)
                .is_none_or(|end| end > bin.len())
        {
            return Err(ElfError::new(
                "section-header table extends past end of image",
            ));
        }
        eshdr
            .try_reserve_exact(shnum)
            .map_err(|_| ElfError::new("allocating section-header vector"))?;
        let mut off = shoff;
        for _ in 0..shnum {
            eshdr.push(Elf64Shdr::parse(&bin, off));
            off += shent_sz;
        }

        // Section-name table: clamp to EOF; SHN_UNDEF / out-of-bounds leaves
        // `blob_strtab` empty.
        let mut blob_strtab: Vec<u8> = Vec::new();
        if shstrndx != SHN_UNDEF as usize && shstrndx < eshdr.len() {
            let sh = &eshdr[shstrndx];
            let off = sh.sh_offset as usize;
            let sz = sh.sh_size as usize;
            if off < bin.len() {
                let end = off.saturating_add(sz).min(bin.len());
                if end > off {
                    let cap = end - off;
                    if cap <= STR_TAB_LIMIT {
                        blob_strtab = bin[off..end].to_vec();
                    }
                }
            }
        }

        Ok(Elf64 {
            base: 0,
            bin,
            elf_hdr: ehdr,
            elf_phdr: ephdr,
            elf_shdr: eshdr,
            elf_strtab: blob_strtab,
            init: None,
            elf_dynsym: Vec::new(),
            elf_dynstr_off: 0,
            elf_got_off: 0,
            needed_libs: Vec::new(),
            sym_to_addr: HashMap::new(),
            addr_to_symbol: HashMap::new(),
            segment_mode: false,
        })
    }

    pub fn is_static(&self) -> bool {
        let is_dynamic = self.elf_phdr.iter().any(|ph| ph.p_type == PT_DYNAMIC);
        !is_dynamic
    }

    pub fn is_loadable(&self, addr: u64) -> bool {
        for phdr in &self.elf_phdr {
            if phdr.p_type != PT_LOAD {
                continue;
            }
            // Half-open `[p_vaddr, p_vaddr + p_memsz)` mirrors the kernel
            // segment-style mapping. Saturating math avoids wrap on crafted
            // inputs; vaddr-zero segments are now correctly eligible.
            let end = phdr.p_vaddr.saturating_add(phdr.p_memsz);
            if phdr.p_vaddr <= addr && addr < end {
                return true;
            }
        }
        false
    }

    pub fn get_section_name(&self, offset: usize) -> String {
        // strtab may be empty (no shstrtab, or truncated). Out-of-range
        // offsets must not panic.
        if offset >= self.elf_strtab.len() {
            return String::new();
        }
        let end = self.elf_strtab[offset..]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(self.elf_strtab.len() - offset);
        from_utf8(&self.elf_strtab[offset..offset + end])
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    pub fn sym_get_addr_from_name(&self, name: &str) -> Option<u64> {
        self.sym_to_addr.get(name).copied().or_else(|| {
            self.elf_dynsym
                .iter()
                .find(|sym| sym.st_dynstr_name == name && sym.st_value > 0)
                .map(|sym| sym.st_value)
        })
    }

    pub fn sym_get_name_from_addr(&self, addr: u64) -> String {
        self.addr_to_symbol
            .get(&addr)
            .cloned()
            .or_else(|| {
                self.elf_dynsym
                    .iter()
                    .find(|sym| sym.st_value == addr)
                    .map(|sym| sym.st_dynstr_name.clone())
            })
            .unwrap_or_default()
    }

    pub fn exported_symbols(&self) -> Vec<(String, u64)> {
        let mut exports = Vec::new();
        for sym in &self.elf_dynsym {
            if !sym.st_dynstr_name.is_empty() && sym.st_value > 0 {
                exports.push((sym.st_dynstr_name.clone(), sym.st_value));
            }
        }
        exports
    }

    /// Addresses of exported STT_GNU_IFUNC resolvers. A relocation pointing at
    /// one of these must run the resolver to obtain the real implementation
    /// instead of being written directly.
    pub fn ifunc_resolver_addrs(&self) -> HashSet<u64> {
        let mut set = HashSet::new();
        for sym in &self.elf_dynsym {
            if sym.st_value > 0 && sym.get_st_type() == STT_GNU_IFUNC {
                set.insert(sym.st_value);
            }
        }
        set
    }

    pub fn rebase_vaddr(&self, vaddr: u64) -> u64 {
        if vaddr == 0 {
            0
        } else if vaddr < self.base {
            vaddr + self.base
        } else {
            vaddr
        }
    }

    fn image_size(&self) -> u64 {
        let mut max_end = 0;
        for phdr in &self.elf_phdr {
            if phdr.p_type == PT_LOAD {
                max_end = max_end.max(phdr.p_vaddr + phdr.p_memsz);
            }
        }

        if max_end == 0 {
            for shdr in &self.elf_shdr {
                max_end = max_end.max(shdr.sh_addr + shdr.sh_size);
            }
        }

        max_end.max(0x4000)
    }

    fn read_c_string(&self, offset: usize) -> Option<String> {
        if offset >= self.bin.len() {
            return None;
        }
        let end = self.bin[offset..]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(self.bin.len() - offset);
        from_utf8(&self.bin[offset..offset + end])
            .ok()
            .map(|s| s.to_string())
    }

    fn dynamic_table_bounds(&self) -> Option<(usize, usize)> {
        for shdr in &self.elf_shdr {
            if self.get_section_name(shdr.sh_name as usize) == ".dynamic" {
                return Some((shdr.sh_offset as usize, shdr.sh_size as usize));
            }
        }

        for phdr in &self.elf_phdr {
            if phdr.p_type == PT_DYNAMIC {
                return Some((phdr.p_offset as usize, phdr.p_filesz as usize));
            }
        }

        None
    }

    pub fn vaddr_to_file_offset(&self, vaddr: u64) -> Option<usize> {
        for phdr in &self.elf_phdr {
            if phdr.p_type != PT_LOAD {
                continue;
            }
            // File-backed region is `[p_vaddr, p_vaddr + p_filesz)`. Anything
            // past `p_filesz` is the BSS tail (zero-filled `p_memsz -
            // p_filesz`) per ELF ABI gabi4+ ch5.pheader and has no file
            // contents.
            let filesz_end = phdr.p_vaddr.saturating_add(phdr.p_filesz);
            if vaddr >= phdr.p_vaddr && vaddr < filesz_end {
                return Some((phdr.p_offset + (vaddr - phdr.p_vaddr)) as usize);
            }
        }

        for shdr in &self.elf_shdr {
            if shdr.sh_addr == 0 || shdr.sh_size == 0 {
                continue;
            }
            let end = shdr.sh_addr.saturating_add(shdr.sh_size);
            if vaddr >= shdr.sh_addr && vaddr < end {
                return Some((shdr.sh_offset + (vaddr - shdr.sh_addr)) as usize);
            }
        }

        None
    }

    pub fn dynamic_info(&self) -> Option<Elf64DynamicInfo> {
        let (mut off, size) = self.dynamic_table_bounds()?;
        let end = off.saturating_add(size).min(self.bin.len());
        let mut info = Elf64DynamicInfo::default();
        let mut needed_offsets = Vec::new();

        while off + 16 <= end {
            let d_tag = read_u64_le!(self.bin, off);
            let d_val = read_u64_le!(self.bin, off + 8);

            if d_tag == DT_NULL {
                break;
            }

            match d_tag {
                DT_NEEDED => needed_offsets.push(d_val),
                DT_STRTAB => info.strtab_addr = d_val,
                DT_SYMTAB => info.symtab_addr = d_val,
                DT_SYMENT => info.syment = d_val,
                DT_RELA => info.rela_addr = d_val,
                DT_RELASZ => info.rela_size = d_val,
                DT_RELAENT => info.rela_ent = d_val,
                DT_JMPREL => info.jmprel_addr = d_val,
                DT_PLTRELSZ => info.pltrelsz = d_val,
                _ => {}
            }

            off += 16;
        }

        let strtab_off = self
            .vaddr_to_file_offset(info.strtab_addr)
            .or_else(|| usize::try_from(info.strtab_addr).ok())
            .filter(|off| *off < self.bin.len())?;

        for needed_off in needed_offsets {
            let name_off = strtab_off.saturating_add(needed_off as usize);
            if let Some(name) = self.read_c_string(name_off) {
                info.needed.push(name);
            }
        }

        Some(info)
    }

    pub fn apply_dynamic_relocations<L: ElfLoader>(
        &self,
        loader: &mut L,
        export_map: &HashMap<String, u64>,
    ) -> Vec<String> {
        let empty = HashSet::new();
        self.apply_dynamic_relocations_full(loader, export_map, &empty)
            .unresolved
    }

    /// Apply all dynamic relocations and report both the unresolved symbolic
    /// imports and the IRELATIVE (ifunc) relocations, which can only be
    /// completed once the emulator is able to *run* the resolver function.
    /// `ifunc_resolvers` is the set of resolver addresses across all loaded
    /// libraries; symbolic relocations that land on one are deferred too.
    pub fn apply_dynamic_relocations_full<L: ElfLoader>(
        &self,
        loader: &mut L,
        export_map: &HashMap<String, u64>,
        ifunc_resolvers: &HashSet<u64>,
    ) -> RelocationOutcome {
        let mut outcome = RelocationOutcome::default();
        let Some(info) = self.dynamic_info() else {
            return outcome;
        };

        let rela_ent = if info.rela_ent == 0 {
            Elf64Rela::size()
        } else {
            info.rela_ent as usize
        };

        self.apply_rela_table(
            loader,
            export_map,
            ifunc_resolvers,
            info.rela_addr,
            info.rela_size,
            rela_ent,
            &mut outcome,
        );

        self.apply_rela_table(
            loader,
            export_map,
            ifunc_resolvers,
            info.jmprel_addr,
            info.pltrelsz,
            rela_ent,
            &mut outcome,
        );

        outcome
    }

    /// Patch a relocation slot. The consumer's `write_qword` is expected to
    /// handle writing into otherwise read-only maps; we only report a genuinely
    /// unmapped target.
    fn write_reloc_qword<L: ElfLoader>(
        &self,
        loader: &mut L,
        patch_addr: u64,
        value: u64,
        what: &str,
    ) {
        if !loader.write_qword(patch_addr, value) {
            log::warn!(
                "elf64: relocation target 0x{:x} for {} is not mapped",
                patch_addr,
                what
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_rela_table<L: ElfLoader>(
        &self,
        loader: &mut L,
        export_map: &HashMap<String, u64>,
        ifunc_resolvers: &HashSet<u64>,
        rela_addr: u64,
        rela_size: u64,
        rela_ent: usize,
        outcome: &mut RelocationOutcome,
    ) {
        if rela_addr == 0 || rela_size == 0 || rela_ent == 0 {
            return;
        }

        let Some(mut off) = self.vaddr_to_file_offset(rela_addr) else {
            log::warn!("elf64: could not translate rela addr 0x{:x}", rela_addr);
            return;
        };
        let end = off.saturating_add(rela_size as usize).min(self.bin.len());

        while off + rela_ent <= end {
            let rela = Elf64Rela::parse(&self.bin, off);
            let r_type = rela.r_type();
            let patch_addr = self.rebase_vaddr(rela.r_offset);

            // Base-relative relocations carry no symbol: *patch = base + addend.
            // These are what fill libc's own internal data pointers, so they are
            // essential when executing the real libc code.
            if r_type == R_X86_64_RELATIVE {
                let value = self.base.wrapping_add(rela.r_addend as u64);
                self.write_reloc_qword(loader, patch_addr, value, "RELATIVE");
                off += rela_ent;
                continue;
            }

            // IRELATIVE: the resolver lives at base+addend and must be executed
            // to obtain the real implementation address. Defer to the caller.
            if r_type == R_X86_64_IRELATIVE {
                let resolver = self.base.wrapping_add(rela.r_addend as u64);
                outcome.irelative.push((patch_addr, resolver));
                off += rela_ent;
                continue;
            }

            if r_type != R_X86_64_GLOB_DAT && r_type != R_X86_64_JUMP_SLOT && r_type != R_X86_64_64
            {
                off += rela_ent;
                continue;
            }

            let sym_idx = rela.r_sym() as usize;
            let Some(sym) = self.elf_dynsym.get(sym_idx) else {
                off += rela_ent;
                continue;
            };

            if sym.st_dynstr_name.is_empty() {
                off += rela_ent;
                continue;
            }

            let resolved = export_map
                .get(&sym.st_dynstr_name)
                .copied()
                .or_else(|| self.sym_get_addr_from_name(&sym.st_dynstr_name));

            let Some(mut target_addr) = resolved else {
                if !outcome.unresolved.contains(&sym.st_dynstr_name) {
                    outcome.unresolved.push(sym.st_dynstr_name.clone());
                }
                off += rela_ent;
                continue;
            };

            if r_type == R_X86_64_64 {
                target_addr = target_addr.wrapping_add(rela.r_addend as u64);
            }

            // If the resolved symbol is an ifunc, the address we have is its
            // resolver — defer so the emulator can run it and patch the slot
            // with the real implementation.
            if ifunc_resolvers.contains(&target_addr) {
                outcome.irelative.push((patch_addr, target_addr));
                off += rela_ent;
                continue;
            }

            self.write_reloc_qword(loader, patch_addr, target_addr, &sym.st_dynstr_name);

            off += rela_ent;
        }
    }

    /// Apply AArch64 relocations (.rela.dyn and .rela.plt) using section headers.
    /// Handles `R_AARCH64_GLOB_DAT`, `R_AARCH64_JUMP_SLOT`, the
    /// base-relative `R_AARCH64_RELATIVE`, and the ifunc resolver
    /// deferral path for `R_AARCH64_IRELATIVE`.
    pub fn apply_rela_aarch64<L: ElfLoader>(
        &mut self,
        loader: &mut L,
        export_map: &HashMap<String, u64>,
    ) {
        let mut rela_sections: Vec<(u64, u64)> = self
            .elf_shdr
            .iter()
            .filter(|shdr| {
                let name = self.get_section_name(shdr.sh_name as usize);
                name == ".rela.dyn" || name == ".rela.plt"
            })
            .map(|shdr| (shdr.sh_offset, shdr.sh_size))
            .collect();

        if rela_sections.is_empty()
            && let Some(info) = self.dynamic_info()
        {
            for (addr, size) in [
                (info.rela_addr, info.rela_size),
                (info.jmprel_addr, info.pltrelsz),
            ] {
                if addr != 0
                    && size != 0
                    && let Some(off) = self.vaddr_to_file_offset(addr)
                {
                    rela_sections.push((off as u64, size));
                }
            }
        }
        let entsize = Elf64Rela::size();

        for (sh_offset, sh_size) in rela_sections {
            let mut off = sh_offset as usize;
            let end = off.saturating_add(sh_size as usize).min(self.bin.len());

            while end.saturating_sub(off) >= entsize {
                let r_offset = read_u64_le!(self.bin, off);
                let r_info = read_u64_le!(self.bin, off + 8);
                let addend = read_u64_le!(self.bin, off + 16);

                let r_type = (r_info & 0xFFFFFFFF) as u32;
                let r_sym = (r_info >> 32) as u32;

                if r_type == R_AARCH64_RELATIVE {
                    let value = self.base.wrapping_add(addend);
                    loader.write_qword(self.rebase_vaddr(r_offset), value);
                    off += entsize;
                    continue;
                }
                if r_type == R_AARCH64_IRELATIVE {
                    let resolver = self.base.wrapping_add(addend);
                    let patch = self.rebase_vaddr(r_offset);
                    let _ = loader.write_qword(patch, patch);
                    log::debug!(
                        "elf64: AArch64 IRELATIVE at 0x{:x} resolver=0x{:x}; emulator will run it",
                        patch,
                        resolver
                    );
                    off += entsize;
                    continue;
                }

                if r_type != R_AARCH64_GLOB_DAT && r_type != R_AARCH64_JUMP_SLOT {
                    off += entsize;
                    continue;
                }

                let sym_name = self.get_dynsym_name(r_sym);
                if sym_name.is_empty() {
                    off += entsize;
                    continue;
                }

                if let Some(&target_addr) = export_map.get(&sym_name) {
                    let got_addr = self.rebase_vaddr(r_offset);
                    loader.write_qword(got_addr, target_addr);
                    self.sym_to_addr.insert(sym_name.clone(), target_addr);
                    self.addr_to_symbol.insert(target_addr, sym_name);
                }

                off += entsize;
            }
        }
    }

    /// Look up a symbol name from .dynsym by index.
    fn get_dynsym_name(&self, sym_index: u32) -> String {
        let idx = sym_index as usize;
        if idx < self.elf_dynsym.len() {
            return self.elf_dynsym[idx].st_dynstr_name.clone();
        }

        // Fallback: read from raw binary
        let dynsym_shdr = self
            .elf_shdr
            .iter()
            .find(|shdr| self.get_section_name(shdr.sh_name as usize) == ".dynsym");
        let Some(shdr) = dynsym_shdr else {
            return String::new();
        };

        let entry_off = shdr.sh_offset as usize + (idx * 24);
        if entry_off + 4 > self.bin.len() {
            return String::new();
        }

        let st_name = read_u32_le!(self.bin, entry_off);
        if st_name == 0 || self.elf_dynstr_off == 0 {
            return String::new();
        }

        let name_off = (self.elf_dynstr_off + st_name as u64) as usize;
        if name_off >= self.bin.len() {
            return String::new();
        }

        let end = self.bin[name_off..]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(self.bin.len() - name_off);
        from_utf8(&self.bin[name_off..name_off + end])
            .unwrap_or("")
            .to_string()
    }

    /// Map an image into the backend. A failure can leave earlier mappings in place.
    pub fn load<L: ElfLoader>(
        &mut self,
        loader: &mut L,
        name: &str,
        is_lib: bool,
        dynamic_linking: bool,
        force_base: u64,
    ) -> Result<(), ElfError> {
        // Main images and sectionless libraries get their runtime bytes from PT_LOAD.
        // The section walk below still populates the symbol tables.
        let has_loads = self.elf_phdr.iter().any(|ph| ph.p_type == PT_LOAD);
        let map_by_segments = self.segment_mode
            || (has_loads && (!is_lib || !dynamic_linking || self.elf_shdr.is_empty()));

        let elf64_base = if dynamic_linking {
            if is_lib {
                loader
                    .lib_alloc(self.image_size())
                    .ok_or_else(|| ElfError(format!("cannot allocate ELF64 library {name}")))?
            } else if self.elf_hdr.e_type == ET_EXEC {
                0
            } else {
                ELF64_DYN_BASE
            }
        } else if force_base != CFG_DEFAULT_BASE {
            force_base
        } else if self.elf_hdr.e_type == ET_DYN {
            // A static PIE can load a fixed-address executable into the same process.
            ELF64_DYN_BASE
        } else {
            ELF64_STA_BASE
        };

        if !dynamic_linking && !map_by_segments {
            let hdr_copy_len = self.bin.len().min(512);
            let header = loader
                .map("elf64.hdr", elf64_base, 512, Perm::READ_WRITE)
                .ok_or_else(|| ElfError::new("cannot map ELF64 header"))?;
            if !loader.write_bytes(header, &self.bin[..hdr_copy_len]) {
                return Err(ElfError::new("cannot write ELF64 header"));
            }
        }

        self.base = elf64_base;
        self.sym_to_addr.clear();
        self.addr_to_symbol.clear();
        self.needed_libs = self.get_dynamic();

        // Segment (PT_LOAD) mapping for running the real ld.so / libc code.
        if map_by_segments {
            self.map_segments(loader, name, elf64_base)?;
        }

        // pre-load .dynstr
        for shdr in &self.elf_shdr {
            let sname = self.get_section_name(shdr.sh_name as usize);
            if sname == ".dynstr" {
                self.elf_dynstr_off = shdr.sh_offset;
            }
        }

        // map sections, remember to skip section start from 0 because it is empty section
        for i in 1..self.elf_shdr.len() {
            let sh_name = self.elf_shdr[i].sh_name;
            let sh_offset = self.elf_shdr[i].sh_offset;
            let sh_size = self.elf_shdr[i].sh_size;
            let mut sh_addr = self.elf_shdr[i].sh_addr;

            let sh_flags = self.elf_shdr[i].sh_flags;
            // SHF_ALLOC (0x2) means the section occupies memory at runtime and should be readable
            let is_alloc = sh_flags & 0x2 != 0;
            let can_write = sh_flags & 0x1 != 0; // SHF_WRITE
            let can_execute = sh_flags & 0x4 != 0; // SHF_EXECINSTR
            let can_read = is_alloc;
            let permission = Perm::from_flags(can_read, can_write, can_execute);

            //TODO: align sh_size to page size by extending the size, something like:
            //sh_size = ((sh_size + constants::ELF_PAGE_SIZE - 1) / constants::ELF_PAGE_SIZE) * constants::ELF_PAGE_SIZE;

            let sname = self.get_section_name(sh_name as usize);

            //log::trace!("loading elf64 section {}", sname);
            if sname == ".comment"
                || sname.starts_with(".note")
                || sname == ".interp"
                || sname.starts_with(".gnu")
            {
                continue;
            }

            // get .got offset
            if sname == ".got" {
                self.elf_got_off = sh_offset;
            }

            // load dynsym
            if sname == ".dynsym" {
                self.elf_dynsym.clear();
                let mut off = sh_offset as usize;
                let entsize = if self.elf_shdr[i].sh_entsize == 0 {
                    Elf64Sym::size() as u64
                } else {
                    self.elf_shdr[i].sh_entsize
                };

                for _ in 0..(sh_size / entsize) {
                    let mut sym = Elf64Sym::parse(&self.bin, off);

                    let off2 = (self.elf_dynstr_off + sym.st_name as u64) as usize;
                    if let Some(name) = self.read_c_string(off2) {
                        sym.st_dynstr_name = name;
                    }

                    if sym.st_value > 0 {
                        sym.st_value = self.rebase_vaddr(sym.st_value);
                    }

                    if !sym.st_dynstr_name.is_empty() && sym.st_value > 0 {
                        self.sym_to_addr
                            .insert(sym.st_dynstr_name.clone(), sym.st_value);
                        self.addr_to_symbol
                            .insert(sym.st_value, sym.st_dynstr_name.clone());
                    }

                    self.elf_dynsym.push(sym);
                    off += entsize as usize;
                }
            }

            // Segment mode already mapped the whole image by PT_LOAD; here we
            // only need the section walk for symbol/.dynamic parsing, so skip
            // the per-section map creation entirely.
            if map_by_segments {
                self.elf_shdr[i].sh_addr = self.rebase_vaddr(sh_addr);
                continue;
            }

            // map if its vaddr is on a PT_LOAD program
            if self.is_loadable(sh_addr) || !dynamic_linking {
                if sname == ".shstrtab" || sname == ".tbss" {
                    continue;
                }

                // Skip non-allocated sections (e.g. .symtab, .strtab) — they are metadata
                // and should not be mapped into the runtime address space.
                if !is_alloc {
                    continue;
                }

                let map_name: String = if sname == ".text" && !is_lib {
                    "code".to_string()
                } else {
                    format!("{}{}", name, sname) //self.get_section_name(shdr.sh_name as usize));
                };
                if sname == ".init" {
                    self.init = Some(sh_addr);
                }

                if sh_size == 0 {
                    log::trace!("section {} size is zero, skipping.", sname);
                    continue;
                }

                if sh_addr < elf64_base {
                    sh_addr += elf64_base;
                }
                // The loader maps the region and reports where it actually
                // landed; on an overlap it may relocate the map elsewhere, in
                // which case we keep that address for the section.
                sh_addr = loader
                    .map(&map_name, sh_addr, sh_size, permission)
                    .ok_or_else(|| {
                        ElfError(format!(
                            "cannot map {map_name} at {sh_addr:#x} ({sh_size:#x} bytes)"
                        ))
                    })?;

                // SHT_NOBITS (.bss / .tbss) occupies memory but has NO file
                // contents — its `sh_offset` points at unrelated file bytes.
                // The map is already zero-filled, so just leave it untouched;
                // copying file bytes here would corrupt e.g. ld.so's `_rtld_local`.
                const SHT_NOBITS: u32 = 8;
                if self.elf_shdr[i].sh_type == SHT_NOBITS {
                    self.elf_shdr[i].sh_addr = sh_addr;
                    continue;
                }

                let mut end_off = (sh_offset + sh_size) as usize;
                if end_off > self.bin.len() {
                    end_off = self.bin.len();
                }

                if sh_offset > end_off as u64 {
                    log::trace!("invalid section {}: sh_offset > end_off", sname);
                    continue;
                }
                if end_off as u64 - sh_offset > sh_size {
                    log::trace!(
                        "no room at sh_size for all the data in the section, skipping {}",
                        sname
                    );
                    continue;
                }

                let segment = &self.bin[sh_offset as usize..end_off];
                if !loader.write_bytes(sh_addr, segment) {
                    return Err(ElfError(format!("cannot write ELF64 section {map_name}")));
                }

                self.elf_shdr[i].sh_addr = sh_addr;
            }
        }
        Ok(())
    }

    /// Map the image by PT_LOAD segments (like the kernel/`mmap` does), so the
    /// ELF header, program headers and inter-section padding are all present and
    /// contiguous — required for the real ld.so / libc to introspect themselves.
    fn map_segments<L: ElfLoader>(
        &mut self,
        loader: &mut L,
        name: &str,
        base: u64,
    ) -> Result<(), ElfError> {
        const PAGE: u64 = 0x1000;
        for idx in 0..self.elf_phdr.len() {
            let phdr = &self.elf_phdr[idx];
            if phdr.p_type != PT_LOAD {
                continue;
            }

            // Kernel-style rebase, identical to `rebase_vaddr`: ET_EXEC segments carry
            // absolute vaddrs (p_vaddr >= base -> use as-is); ET_DYN/PIE and low-linked
            // images carry offsets (p_vaddr < base -> base + p_vaddr). For the dynamic
            // paths (p_vaddr << base) this is byte-for-byte the old `base + p_vaddr`.
            let seg_vaddr = if phdr.p_vaddr < base {
                base.checked_add(phdr.p_vaddr)
                    .ok_or_else(|| ElfError::new("ELF64 segment address overflow"))?
            } else {
                phdr.p_vaddr
            };
            let map_start = seg_vaddr & !(PAGE - 1);
            let map_end = seg_vaddr
                .checked_add(phdr.p_memsz)
                .and_then(|end| end.checked_next_multiple_of(PAGE))
                .ok_or_else(|| ElfError::new("ELF64 segment extent overflow"))?;
            let map_size = (map_end - map_start).max(PAGE);

            let can_x = phdr.p_flags & 1 != 0;
            let can_w = phdr.p_flags & 2 != 0;
            let can_r = phdr.p_flags & 4 != 0;
            // ld.so writes into its own RELRO/GOT during bootstrap before the
            // kernel would mprotect it read-only, so keep writable here.
            let perm = Perm::from_flags(can_r, true, can_x);
            let _ = can_w;

            let map_name = format!("{}.seg{}", name, idx);
            let actual = loader
                .map(&map_name, map_start, map_size, perm)
                .ok_or_else(|| {
                    ElfError(format!(
                        "cannot map {map_name} at {map_start:#x} ({map_size:#x} bytes)"
                    ))
                })?;
            if phdr.p_filesz != 0 {
                let file = phdr
                    .p_offset
                    .checked_add(phdr.p_filesz)
                    .and_then(|end| self.bin.get(phdr.p_offset as usize..end as usize))
                    .ok_or_else(|| ElfError(format!("incomplete ELF64 segment {map_name}")))?;
                let dest = actual
                    .checked_add(seg_vaddr - map_start)
                    .ok_or_else(|| ElfError::new("ELF64 segment destination overflow"))?;
                if !loader.write_bytes(dest, file) {
                    return Err(ElfError(format!("cannot write ELF64 segment {map_name}")));
                }
            }
        }
        Ok(())
    }

    /// Apply RELR (DT_RELR / `.relr.dyn`) relative relocations: `*where += base`
    /// for a compact bitmap-encoded list of addresses. Modern glibc ld.so uses
    /// this for most of its internal pointers; we apply it as the loader so the
    /// real interpreter's data pointers are valid before it runs.
    pub fn apply_relr<L: ElfLoader>(&self, loader: &mut L, base: u64) {
        const SHT_RELR: u32 = 19;
        let Some((off, size)) = self.elf_shdr.iter().find_map(|sh| {
            if sh.sh_type == SHT_RELR || self.get_section_name(sh.sh_name as usize) == ".relr.dyn" {
                Some((sh.sh_offset as usize, sh.sh_size as usize))
            } else {
                None
            }
        }) else {
            return;
        };

        let end = (off + size).min(self.bin.len());
        let mut cur = off;
        let mut where_addr: u64 = 0;

        let reloc = |loader: &mut L, at: u64, base: u64| {
            let v = loader.read_qword(at).unwrap_or(0).wrapping_add(base);
            loader.write_qword(at, v);
        };

        while cur + 8 <= end {
            let entry = read_u64_le!(self.bin, cur);
            cur += 8;
            if entry & 1 == 0 {
                // Address entry: relocate one slot, set the running pointer.
                // `entry == 0` is reserved as a padding marker; skip relocation
                // for it but still advance the pointer so subsequent bitmap
                // entries run against the correct base.
                where_addr = base.wrapping_add(entry);
                if entry != 0 {
                    reloc(loader, where_addr, base);
                }
                where_addr = where_addr.wrapping_add(8);
            } else {
                // Bitmap entry: bits 1..63 relocate consecutive slots.
                let mut bits = entry >> 1;
                let mut i = 0u64;
                while bits != 0 {
                    if bits & 1 != 0 {
                        reloc(loader, where_addr.wrapping_add(i * 8), base);
                    }
                    i += 1;
                    bits >>= 1;
                }
                where_addr = where_addr.wrapping_add(63 * 8);
            }
        }
    }

    pub fn get_dynamic(&self) -> Vec<String> {
        self.dynamic_info()
            .map(|info| info.needed)
            .unwrap_or_default()
    }

    /// Path of the program interpreter (PT_INTERP), e.g.
    /// `/lib64/ld-linux-x86-64.so.2`, if present.
    pub fn get_interp(&self) -> Option<String> {
        const PT_INTERP: u32 = 3;
        for phdr in &self.elf_phdr {
            if phdr.p_type == PT_INTERP {
                let start = phdr.p_offset as usize;
                let end = (phdr.p_offset + phdr.p_filesz) as usize;
                if start < self.bin.len() && end <= self.bin.len() && end > start {
                    let bytes = &self.bin[start..end];
                    let s: Vec<u8> = bytes.iter().take_while(|&&c| c != 0).copied().collect();
                    return String::from_utf8(s).ok();
                }
            }
        }
        None
    }

    /// `true` if `raw` is any ELF image (`0x7f 'E' 'L' 'F'` magic), regardless
    /// of class or architecture.
    pub fn is_elf(raw: &[u8]) -> bool {
        raw.len() >= 4 && raw[0] == 0x7f && raw[1] == b'E' && raw[2] == b'L' && raw[3] == b'F'
    }

    /// `true` if `raw` is a 64-bit ELF image (`ELFCLASS64`), regardless of
    /// architecture.
    pub fn is_elf64(raw: &[u8]) -> bool {
        Self::is_elf(raw) && raw.len() > 4 && raw[4] == ELFCLASS64
    }

    /// The `e_machine` (architecture) field of an ELF image, or `None` if `raw`
    /// is not an ELF. The value is one of the `EM_*` constants. Byte-based,
    /// mirroring PE's `pe_machine_type`. Works for both ELF32 and ELF64 (the
    /// field lives at the same offset).
    pub fn elf_machine(raw: &[u8]) -> Option<u16> {
        if !Self::is_elf(raw) || raw.len() < 20 {
            return None;
        }
        Some(u16::from_le_bytes([raw[18], raw[19]]))
    }

    pub fn is_elf64_x64(raw: &[u8]) -> bool {
        Self::is_elf64(raw) && Self::elf_machine(raw) == Some(EM_X86_64)
    }

    pub fn is_elf64_aarch64(raw: &[u8]) -> bool {
        Self::is_elf64(raw) && Self::elf_machine(raw) == Some(EM_AARCH64)
    }
}

#[derive(Debug)]
pub struct Elf64Ehdr {
    pub e_ident: [u8; EI_NIDENT],
    pub e_type: u16,
    pub e_machine: u16,
    pub e_version: u32,
    pub e_entry: u64,
    pub e_phoff: u64,
    pub e_shoff: u64,
    pub e_flags: u32,
    pub e_ehsize: u16,
    pub e_phentsize: u16,
    pub e_phnum: u16,
    pub e_shentsize: u16,
    pub e_shnum: u16,
    pub e_shstrndx: u16,
}

impl Default for Elf64Ehdr {
    fn default() -> Self {
        Self::new()
    }
}

impl Elf64Ehdr {
    pub fn new() -> Elf64Ehdr {
        Elf64Ehdr {
            e_ident: [0; EI_NIDENT],
            e_type: 0,
            e_machine: 0,
            e_version: 0,
            e_entry: 0,
            e_phoff: 0,
            e_shoff: 0,
            e_flags: 0,
            e_ehsize: 0,
            e_phentsize: 0,
            e_phnum: 0,
            e_shentsize: 0,
            e_shnum: 0,
            e_shstrndx: 0,
        }
    }

    pub fn parse(bin: &[u8]) -> Elf64Ehdr {
        Elf64Ehdr {
            e_ident: [
                read_u8!(bin, 0),
                read_u8!(bin, 1),
                read_u8!(bin, 2),
                read_u8!(bin, 3),
                read_u8!(bin, 4),
                read_u8!(bin, 5),
                read_u8!(bin, 6),
                read_u8!(bin, 7),
                read_u8!(bin, 8),
                read_u8!(bin, 9),
                read_u8!(bin, 10),
                read_u8!(bin, 11),
                read_u8!(bin, 12),
                read_u8!(bin, 13),
                read_u8!(bin, 14),
                read_u8!(bin, 15),
            ],
            e_type: read_u16_le!(bin, 16),
            e_machine: read_u16_le!(bin, 18),
            e_version: read_u32_le!(bin, 20),
            e_entry: read_u64_le!(bin, 24),
            e_phoff: read_u64_le!(bin, 32),
            e_shoff: read_u64_le!(bin, 40),
            e_flags: read_u32_le!(bin, 48),
            e_ehsize: read_u16_le!(bin, 52),
            e_phentsize: read_u16_le!(bin, 54),
            e_phnum: read_u16_le!(bin, 56),
            e_shentsize: read_u16_le!(bin, 58),
            e_shnum: read_u16_le!(bin, 60),
            e_shstrndx: read_u16_le!(bin, 62),
        }
    }
}

#[derive(Debug)]
pub struct Elf64Phdr {
    pub p_type: u32,
    pub p_flags: u32,
    pub p_offset: u64,
    pub p_vaddr: u64,
    pub p_paddr: u64,
    pub p_filesz: u64,
    pub p_memsz: u64,
    pub p_align: u64,
}

impl Elf64Phdr {
    pub fn parse(bin: &[u8], phoff: usize) -> Elf64Phdr {
        Elf64Phdr {
            p_type: read_u32_le!(bin, phoff),
            p_flags: read_u32_le!(bin, phoff + 4),
            p_offset: read_u64_le!(bin, phoff + 8),
            p_vaddr: read_u64_le!(bin, phoff + 16),
            p_paddr: read_u64_le!(bin, phoff + 24),
            p_filesz: read_u64_le!(bin, phoff + 32),
            p_memsz: read_u64_le!(bin, phoff + 40),
            p_align: read_u64_le!(bin, phoff + 48),
        }
    }
}

#[derive(Debug)]
pub struct Elf64Shdr {
    pub sh_name: u32,
    pub sh_type: u32,
    pub sh_flags: u64,
    pub sh_addr: u64,
    pub sh_offset: u64,
    pub sh_size: u64,
    pub sh_link: u32,
    pub sh_info: u32,
    pub sh_addralign: u64,
    pub sh_entsize: u64,
}

impl Elf64Shdr {
    pub fn parse(bin: &[u8], shoff: usize) -> Elf64Shdr {
        Elf64Shdr {
            sh_name: read_u32_le!(bin, shoff),
            sh_type: read_u32_le!(bin, shoff + 4),
            sh_flags: read_u64_le!(bin, shoff + 8),
            sh_addr: read_u64_le!(bin, shoff + 16),
            sh_offset: read_u64_le!(bin, shoff + 24),
            sh_size: read_u64_le!(bin, shoff + 32),
            sh_link: read_u32_le!(bin, shoff + 40),
            sh_info: read_u32_le!(bin, shoff + 44),
            sh_addralign: read_u64_le!(bin, shoff + 48),
            sh_entsize: read_u64_le!(bin, shoff + 56),
        }
    }
}

#[derive(Debug)]
pub struct Elf64Sym {
    pub st_dynstr_name: String,
    pub st_name: u32,
    pub st_info: u8,
    pub st_other: u8,
    pub st_shndx: u16,
    pub st_value: u64,
    pub st_size: u64,
}

/// Result of applying a binary's dynamic relocations.
#[derive(Debug, Default)]
pub struct RelocationOutcome {
    /// Symbolic imports that could not be resolved against any loaded library.
    pub unresolved: Vec<String>,
    /// IRELATIVE (ifunc) relocations as `(patch_addr, resolver_addr)`; the
    /// resolver must be executed by the emulator to obtain the final value.
    pub irelative: Vec<(u64, u64)>,
}

#[derive(Debug, Default)]
pub struct Elf64DynamicInfo {
    pub needed: Vec<String>,
    pub strtab_addr: u64,
    pub symtab_addr: u64,
    pub syment: u64,
    pub rela_addr: u64,
    pub rela_size: u64,
    pub rela_ent: u64,
    pub jmprel_addr: u64,
    pub pltrelsz: u64,
}

#[derive(Debug)]
pub struct Elf64Rela {
    pub r_offset: u64,
    pub r_info: u64,
    pub r_addend: i64,
}

impl Elf64Rela {
    pub fn parse(bin: &[u8], off: usize) -> Elf64Rela {
        Elf64Rela {
            r_offset: read_u64_le!(bin, off),
            r_info: read_u64_le!(bin, off + 8),
            r_addend: read_u64_le!(bin, off + 16) as i64,
        }
    }

    pub fn size() -> usize {
        24
    }

    pub fn r_sym(&self) -> u32 {
        (self.r_info >> 32) as u32
    }

    pub fn r_type(&self) -> u32 {
        self.r_info as u32
    }
}

impl Elf64Sym {
    pub fn parse(bin: &[u8], off: usize) -> Elf64Sym {
        Elf64Sym {
            st_dynstr_name: String::new(),
            st_name: read_u32_le!(bin, off),
            st_info: read_u8!(bin, off + 4),
            st_other: read_u8!(bin, off + 5),
            st_shndx: read_u16_le!(bin, off + 6),
            st_value: read_u64_le!(bin, off + 8),
            st_size: read_u64_le!(bin, off + 16),
        }
    }

    pub fn size() -> usize {
        24
    }

    pub fn get_st_type(&self) -> u8 {
        self.st_info & 0x0f
    }
}
