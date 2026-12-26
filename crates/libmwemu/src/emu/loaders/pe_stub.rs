//! Synthetic guest DLLs use identity-mapped sections and a shared export index.

use std::mem::offset_of;

use goblin::pe::characteristic::{
    IMAGE_FILE_32BIT_MACHINE, IMAGE_FILE_DLL, IMAGE_FILE_EXECUTABLE_IMAGE,
    IMAGE_FILE_LARGE_ADDRESS_AWARE,
};
use goblin::pe::data_directories::SIZEOF_DATA_DIRECTORY;
use goblin::pe::export::{ExportDirectoryTable, SIZEOF_EXPORT_DIRECTORY_TABLE};
use goblin::pe::header::{
    COFF_MACHINE_X86, COFF_MACHINE_X86_64, CoffHeader, DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET,
    SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{
    MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
    SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64, StandardFields32, WindowsFields32,
};
use goblin::pe::section_table::{
    IMAGE_SCN_CNT_CODE, IMAGE_SCN_CNT_INITIALIZED_DATA, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ,
    SIZEOF_SECTION_TABLE,
};
use goblin::pe::subsystem::IMAGE_SUBSYSTEM_WINDOWS_CUI;
use rs_header::pe::IMAGE_FILE_MACHINE_ARM64;
use rs_header::pe::export_index::{ExportIndexData, ExportTarget, NamedExport};
use rs_header::pe::shared::IMAGE_NUMBEROF_DIRECTORY_ENTRIES;

use crate::api::windows::common::modules::module_stem;
use crate::api::windows::export_index::ModuleExportIndex;
use crate::emu::Emu;
use crate::maps::image::ImageRegion;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::winapi64::msvcrt;
use crate::windows::constants::memory::{LIBS32_MAX, LIBS32_MIN, LIBS64_MAX, LIBS64_MIN};

const PAGE: u32 = PAGE_SIZE as u32;
const FILE_ALIGNMENT: u32 = 0x200;
const HEADERS_RVA: u64 = 0;
const TEXT_RVA: u32 = PAGE;
const FUNC_SLOT: u32 = 4;
const ORDINAL_BASE: u32 = 1;
const X86_RET: u8 = 0xc3;
const ARM64_RET: u32 = 0xd65f_03c0;

struct StubImage {
    machine: u16,
    base: u64,
    text_size: u32,
    edata_raw: u32,
    edata_size: u32,
}

impl StubImage {
    fn headers(&self) -> Vec<u8> {
        const NT: usize = 0x80;
        const COFF: usize = NT + SIZEOF_PE_MAGIC;
        const OPTIONAL: usize = COFF + SIZEOF_COFF_HEADER;
        const DIRECTORY_BYTES: usize = IMAGE_NUMBEROF_DIRECTORY_ENTRIES * SIZEOF_DATA_DIRECTORY;
        // The image base ends at the same offset in PE32 and PE32+.
        const WINDOWS32: usize = OPTIONAL + SIZEOF_STANDARD_FIELDS_32;

        let mut hdr = vec![0; PAGE as usize];
        w16(&mut hdr, 0, DOS_MAGIC);
        w32(&mut hdr, PE_POINTER_OFFSET as usize, NT as u32);
        w32(&mut hdr, NT, PE_MAGIC);

        let edata_rva = TEXT_RVA + self.text_size;
        let (magic, flag, fields) = if self.machine == COFF_MACHINE_X86 {
            w32(
                &mut hdr,
                OPTIONAL + offset_of!(StandardFields32, base_of_data),
                edata_rva,
            );
            w32(&mut hdr, WINDOWS32, self.base as u32);
            (
                MAGIC_32,
                IMAGE_FILE_32BIT_MACHINE,
                SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32,
            )
        } else {
            let at = OPTIONAL + SIZEOF_STANDARD_FIELDS_64;
            hdr[at..at + size_of::<u64>()].copy_from_slice(&self.base.to_le_bytes());
            (
                MAGIC_64,
                IMAGE_FILE_LARGE_ADDRESS_AWARE,
                SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64,
            )
        };
        let optional_size = fields + DIRECTORY_BYTES;
        w16(
            &mut hdr,
            COFF + offset_of!(CoffHeader, machine),
            self.machine,
        );
        w16(
            &mut hdr,
            COFF + offset_of!(CoffHeader, number_of_sections),
            2,
        );
        w16(
            &mut hdr,
            COFF + offset_of!(CoffHeader, size_of_optional_header),
            optional_size as u16,
        );
        w16(
            &mut hdr,
            COFF + offset_of!(CoffHeader, characteristics),
            IMAGE_FILE_DLL | IMAGE_FILE_EXECUTABLE_IMAGE | flag,
        );

        w16(&mut hdr, OPTIONAL, magic);
        w32(
            &mut hdr,
            OPTIONAL + offset_of!(StandardFields32, size_of_code),
            self.text_size,
        );
        w32(
            &mut hdr,
            OPTIONAL + offset_of!(StandardFields32, size_of_initialized_data),
            self.edata_size,
        );
        w32(
            &mut hdr,
            OPTIONAL + offset_of!(StandardFields32, base_of_code),
            TEXT_RVA,
        );
        w32(
            &mut hdr,
            WINDOWS32 + offset_of!(WindowsFields32, section_alignment),
            PAGE,
        );
        w32(
            &mut hdr,
            WINDOWS32 + offset_of!(WindowsFields32, file_alignment),
            FILE_ALIGNMENT,
        );
        w32(
            &mut hdr,
            WINDOWS32 + offset_of!(WindowsFields32, size_of_image),
            edata_rva + self.edata_size,
        );
        w32(
            &mut hdr,
            WINDOWS32 + offset_of!(WindowsFields32, size_of_headers),
            FILE_ALIGNMENT,
        );
        w16(
            &mut hdr,
            WINDOWS32 + offset_of!(WindowsFields32, subsystem),
            IMAGE_SUBSYSTEM_WINDOWS_CUI,
        );

        let directories = OPTIONAL + fields;
        w32(
            &mut hdr,
            directories - size_of::<u32>(),
            IMAGE_NUMBEROF_DIRECTORY_ENTRIES as u32,
        );
        w32(&mut hdr, directories, edata_rva);
        w32(&mut hdr, directories + size_of::<u32>(), self.edata_raw);

        let first = OPTIONAL + optional_size;
        section(
            &mut hdr[first..],
            b".text",
            TEXT_RVA,
            self.text_size,
            IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE,
        );
        section(
            &mut hdr[first + SIZEOF_SECTION_TABLE..],
            b".edata",
            edata_rva,
            self.edata_size,
            IMAGE_SCN_CNT_INITIALIZED_DATA,
        );
        hdr
    }
}

fn section(header: &mut [u8], name: &[u8], rva: u32, size: u32, flags: u32) {
    const VIRTUAL_SIZE: usize = 8;
    const VIRTUAL_ADDRESS: usize = 12;
    const RAW_SIZE: usize = 16;
    const RAW_OFFSET: usize = 20;
    const CHARACTERISTICS: usize = 36;

    header[..name.len()].copy_from_slice(name);
    w32(header, VIRTUAL_SIZE, size);
    w32(header, VIRTUAL_ADDRESS, rva);
    w32(header, RAW_SIZE, size);
    w32(header, RAW_OFFSET, rva);
    w32(header, CHARACTERISTICS, IMAGE_SCN_MEM_READ | flags);
}

impl Emu {
    /// Map an in-memory PE32 DLL. Return zero if no image was registered.
    pub fn create_stub_pe32(&mut self, dll_name: &str, exports: &[&str]) -> u32 {
        self.create_stub_image(dll_name, exports, COFF_MACHINE_X86)
            .unwrap_or(0) as u32
    }

    /// Map an in-memory PE32+ DLL with guest-native return instructions.
    pub fn create_stub_pe64(&mut self, dll_name: &str, exports: &[&str]) -> u64 {
        let machine = if self.cfg.arch.is_aarch64() {
            IMAGE_FILE_MACHINE_ARM64
        } else {
            COFF_MACHINE_X86_64
        };
        self.create_stub_image(dll_name, exports, machine)
            .unwrap_or(0)
    }

    fn create_stub_image(&mut self, dll_name: &str, exports: &[&str], machine: u16) -> Option<u64> {
        // Each entry in the name ordinal table is a zero-based WORD.
        u16::try_from(exports.len().checked_sub(1)?).ok()?;
        let n = exports.len() as u32;
        let map_name = module_stem(dll_name).to_string();
        let name = format!("{map_name}.dll");

        let text_size = (n * FUNC_SLOT).next_multiple_of(PAGE);
        let edata_rva = TEXT_RVA + text_size;
        let functions = SIZEOF_EXPORT_DIRECTORY_TABLE;
        let names = functions + exports.len() * size_of::<u32>();
        let ordinals = names + exports.len() * size_of::<u32>();
        let strings = ordinals + exports.len() * size_of::<u16>();
        let end = exports
            .iter()
            .try_fold(strings.checked_add(name.len() + 1)?, |at, s| {
                at.checked_add(s.len() + 1)
            })?;
        let edata_raw = u32::try_from(end).ok()?;
        let edata_size = edata_raw.checked_next_multiple_of(PAGE)?;
        let size_of_image = edata_rva.checked_add(edata_size)?;
        let is64 = machine != COFF_MACHINE_X86;
        let (low, high) = if is64 {
            (LIBS64_MIN, LIBS64_MAX)
        } else {
            (LIBS32_MIN, LIBS32_MAX)
        };
        let base = self.alloc_pe_image(size_of_image as u64, low, high)?;
        let hdr = StubImage {
            machine,
            base,
            text_size,
            edata_raw,
            edata_size,
        }
        .headers();
        let mut text = vec![0; text_size as usize];
        let mut ed = vec![0; edata_size as usize];
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, name_rva),
            edata_rva + strings as u32,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, ordinal_base),
            ORDINAL_BASE,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, address_table_entries),
            n,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, number_of_name_pointers),
            n,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, export_address_table_rva),
            edata_rva + functions as u32,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, name_pointer_rva),
            edata_rva + names as u32,
        );
        w32(
            &mut ed,
            offset_of!(ExportDirectoryTable, ordinal_table_rva),
            edata_rva + ordinals as u32,
        );
        ed[strings..strings + name.len()].copy_from_slice(name.as_bytes());
        let mut at = strings + name.len() + 1;
        let mut ordinal_targets = Vec::with_capacity(exports.len());
        let mut named_exports = Vec::with_capacity(exports.len());
        let ret = if machine == IMAGE_FILE_MACHINE_ARM64 {
            ARM64_RET
        } else {
            X86_RET as u32
        };
        for (index, export) in exports.iter().enumerate() {
            let offset = index as u32 * FUNC_SLOT;
            let rva = TEXT_RVA + offset;
            w32(&mut text, offset as usize, ret);
            w32(&mut ed, functions + index * size_of::<u32>(), rva);
            ordinal_targets.push(Some(ExportTarget::Direct { rva }));
            named_exports.push(NamedExport {
                name: export.to_string(),
                ordinal_index: index as u32,
            });
        }
        // The guest searches a sorted name table. Ordinals still index the original slots.
        named_exports.sort_by(|a, b| a.name.cmp(&b.name));
        for (index, export) in named_exports.iter().enumerate() {
            w32(
                &mut ed,
                names + index * size_of::<u32>(),
                edata_rva + at as u32,
            );
            w16(
                &mut ed,
                ordinals + index * size_of::<u16>(),
                export.ordinal_index as u16,
            );
            ed[at..at + export.name.len()].copy_from_slice(export.name.as_bytes());
            at += export.name.len() + 1;
        }
        let regions = [
            ImageRegion {
                name: format!("{map_name}.pe"),
                offset: HEADERS_RVA,
                size: PAGE_SIZE,
                permission: Permission::READ_WRITE,
                data: &hdr,
            },
            ImageRegion {
                // The native MSVCRT execution path only applies to file-backed code.
                name: if is64 && map_name.eq_ignore_ascii_case("msvcrt") {
                    msvcrt::SYNTHETIC_TEXT.into()
                } else {
                    format!("{map_name}.text")
                },
                offset: TEXT_RVA as u64,
                size: text_size as u64,
                permission: Permission::READ_WRITE_EXECUTE,
                data: &text,
            },
            ImageRegion {
                name: format!("{map_name}.edata"),
                offset: edata_rva as u64,
                size: edata_size as u64,
                permission: Permission::READ_WRITE,
                data: &ed,
            },
        ];
        if let Err(error) = self.maps.map_image(base, size_of_image as u64, &regions) {
            log::error!("cannot map stub image {}: {}", dll_name, error);
            return None;
        }

        let parsed = ExportIndexData {
            export_base: ORDINAL_BASE,
            number_of_functions: n,
            ordinal_targets,
            named_exports,
        };
        let index = ModuleExportIndex::from_parsed(map_name, base, parsed);
        self.export_indexes.register(index);
        log::info!("created stub for {dll_name} at {base:#x} ({n} exports)");
        Some(base)
    }
}

fn w32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn w16(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}
