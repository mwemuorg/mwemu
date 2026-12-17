use std::{env, fs};

use goblin::pe::characteristic::{IMAGE_FILE_DLL, IMAGE_FILE_RELOCS_STRIPPED};
use goblin::pe::dll_characteristic::IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE;
use goblin::pe::header::{Header, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC};
use goblin::pe::section_table::{
    IMAGE_SCN_CNT_CODE, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_WRITE,
};
use itertools::iproduct;
use rs_header::pe::shared::{
    IMAGE_DIRECTORY_ENTRY_BASERELOC, IMAGE_REL_BASED_DIR64, IMAGE_REL_BASED_HIGHLOW, ImageDosHeader,
};

use crate::api::abi::windows::{
    CallingConvention::Stdcall, WindowsAbi::WinApi, X64_SHADOW_SPACE, X64_STACK_ALIGNMENT,
};
use crate::api::windows::common::{memory, sections};
use crate::api::windows::{winapi32, winapi64};
use crate::emu::{Emu, PeLoadOptions};
use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::image::ImageRegion;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, MemoryKind, PAGE_SIZE};
use crate::serialization::Serialization;
use crate::tests::helpers::{
    LOADER32, LOADER64, call_winapi_export, call_winapi32, call_winapi64, prepare_winapi,
    roundtrip_snapshot,
};
use crate::windows::constants::errors::{STATUS_PARTIAL_COPY, STATUS_SUCCESS};
use crate::windows::constants::memory::*;
use crate::windows::constants::process::{DLL_PROCESS_ATTACH, NT_CURRENT_PROCESS};
use crate::windows::peb::{peb32, peb64};
use crate::{emu32, emu64};

const PAGE: u32 = PAGE_SIZE as u32;

#[derive(Clone, Copy, Debug)]
enum Loader {
    Pe32,
    Pe64,
    Dll64,
}

const LOADERS: [Loader; 3] = [Loader::Pe32, Loader::Pe64, Loader::Dll64];

impl Loader {
    fn is_64(self) -> bool {
        !matches!(self, Self::Pe32)
    }

    fn emu(self) -> Emu {
        let mut emu = if self.is_64() { emu64() } else { emu32() };
        emu.cfg.console_enabled = false;
        emu.cfg.winver = None;
        emu
    }

    fn load(self, emu: &mut Emu, raw: &[u8], name: &str) -> u64 {
        let base = self.try_load(emu, raw, name).unwrap();
        assert_ne!(base, 0, "{self:?}");
        base
    }

    fn try_load(self, emu: &mut Emu, raw: &[u8], name: &str) -> Result<u64, MwemuError> {
        let path = env::temp_dir().join(format!("mwemu_alignment_{name}.dll"));
        fs::write(&path, raw).unwrap();
        let filename = path.to_str().unwrap();
        let base = self.load_file(emu, filename);
        fs::remove_file(path).unwrap();
        base
    }

    fn load_file(self, emu: &mut Emu, filename: &str) -> Result<u64, MwemuError> {
        match self {
            Self::Pe32 => emu.load_pe32(filename, false, 0).map(|image| image.base),
            Self::Pe64 => emu.load_pe64(filename, false, 0).map(|image| image.base),
            Self::Dll64 => emu.map_dll_pe64(filename).map(|image| image.base),
        }
    }
}

fn write_u32(raw: &mut [u8], offset: usize, value: u32) {
    raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn image(
    loader: Loader,
    alignment: u32,
    rva: u32,
    pointer: u32,
    raw_size: u32,
    virtual_size: u32,
) -> Vec<u8> {
    let fixture = if loader.is_64() { LOADER64 } else { LOADER32 };
    let mut raw = vec![0; 0x3000];
    raw[..0x400].copy_from_slice(&fixture[..0x400]);
    let nt = u32::from_le_bytes(raw[0x3c..0x40].try_into().unwrap()) as usize;
    let opt = nt + 24;
    let optional_size = u16::from_le_bytes(raw[nt + 20..nt + 22].try_into().unwrap()) as usize;
    raw[nt + 6..nt + 8].copy_from_slice(&1u16.to_le_bytes());
    write_u32(&mut raw, opt + 16, rva);
    // An unavailable preferred base forces DLL allocation without relocations.
    write_u32(&mut raw, opt + if loader.is_64() { 24 } else { 28 }, 0);
    if loader.is_64() {
        write_u32(&mut raw, opt + 28, 0);
    }
    write_u32(&mut raw, opt + 32, alignment);
    write_u32(&mut raw, opt + 36, alignment.min(0x200));
    write_u32(&mut raw, opt + 56, 0x4000.max(rva + virtual_size));
    write_u32(&mut raw, opt + 60, 0x400);
    let directories = opt + if loader.is_64() { 112 } else { 96 };
    raw[directories..directories + 16 * 8].fill(0);
    let section = opt + optional_size;
    raw[section..0x400].fill(0);
    raw[section..section + 8].copy_from_slice(b".probe\0\0");
    write_u32(&mut raw, section + 8, virtual_size);
    write_u32(&mut raw, section + 12, rva);
    write_u32(&mut raw, section + 16, raw_size);
    write_u32(&mut raw, section + 20, pointer);
    write_u32(
        &mut raw,
        section + 36,
        IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
    );
    for (i, byte) in raw.iter_mut().enumerate().skip(0x400) {
        *byte = ((i ^ (i >> 8)) % 251 + 1) as u8;
    }
    raw
}

#[test]
fn section_raw_offsets_follow_image_alignment() {
    for (loader, pointer, file_alignment) in
        iproduct!(LOADERS, [0x143, 0x801, 0x9ff], [0x200, 0x1000])
    {
        let mut raw = image(loader, PAGE, PAGE, pointer, 0x200, PAGE);
        let nt = u32::from_le_bytes(raw[0x3c..0x40].try_into().unwrap()) as usize;
        write_u32(&mut raw, nt + 24 + 36, file_alignment);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "offsets");
        let mapped = emu.maps.get_mem_by_addr(base + PAGE as u64).unwrap();
        let offset = (pointer & !0x1ff) as usize;
        assert_eq!(
            &mapped.get_mem()[..32],
            &raw[offset..offset + 32],
            "{loader:?}, pointer={pointer:#x}, file alignment={file_alignment:#x}"
        );
    }
}

#[test]
fn section_initialized_extent_includes_sector_and_page_padding() {
    for (loader, (pointer, raw_size, expected)) in iproduct!(
        LOADERS,
        [
            (0x800, 0x201, 0x400),
            (0x801, 0x800, 0xa00),
            (0x9ff, 0x201, 0x400),
            (0x800, 0x1200, 0x1000)
        ]
    ) {
        let raw = image(loader, PAGE, PAGE, pointer, raw_size, 0x20);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "extent");
        let mapped = emu.maps.get_mem_by_addr(base + PAGE as u64).unwrap();
        let offset = (pointer & !0x1ff) as usize;
        assert_eq!(mapped.size(), PAGE as usize, "{loader:?}");
        assert_eq!(
            &mapped.get_mem()[..expected],
            &raw[offset..offset + expected],
            "{loader:?}, pointer={pointer:#x}, size={raw_size:#x}"
        );
        assert!(mapped.get_mem()[expected..].iter().all(|&byte| byte == 0));
    }
}

#[test]
fn zero_raw_pointer_leaves_section_uninitialized() {
    for loader in LOADERS {
        let raw = image(loader, PAGE, PAGE, 0, 0x200, PAGE);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "zero");
        let mapped = emu.maps.get_mem_by_addr(base + PAGE as u64).unwrap();
        assert!(mapped.get_mem().iter().all(|&byte| byte == 0), "{loader:?}");
    }
}

#[test]
fn low_alignment_preserves_exact_file_offsets() {
    for (loader, alignment) in iproduct!(LOADERS, [1, 0x10, 0x200]) {
        let raw = image(loader, alignment, 0x403, 0x403, 0x20, 0x20);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "low");
        let mapped = emu.maps.get_mem_by_addr(base + 0x403).unwrap();
        assert_eq!(
            &mapped.get_mem()[0x403..0x423],
            &raw[0x403..0x423],
            "{loader:?}, alignment={alignment:#x}"
        );
    }
}

#[test]
fn dll_allocation_uses_granularity_and_full_virtual_extent() {
    for loader in LOADERS {
        let mut emu = loader.emu();
        let bottom = if loader.is_64() {
            LIBS64_MIN
        } else {
            LIBS32_MIN
        };
        emu.maps
            .create_map("first", bottom, 0x1001, Permission::READ_WRITE)
            .unwrap();
        emu.maps
            .create_map("obstacle", bottom + 0x20000, 0x1001, Permission::READ_WRITE)
            .unwrap();
        // The file fits the first aligned gap, but the late section does not.
        let raw = image(loader, PAGE, 0x10000, 0x800, 0x200, PAGE);
        let base = loader.load(&mut emu, &raw, "placement");
        assert_eq!(base, bottom + 0x30000, "{loader:?}");
        let section = emu.maps.get_mem_by_addr(base + 0x10000).unwrap();
        assert_eq!(&section.get_mem()[..0x200], &raw[0x800..0xa00]);
    }
}

#[test]
fn consecutive_stub_images_use_allocation_granularity() {
    for is_64 in [false, true] {
        let mut emu = if is_64 { emu64() } else { emu32() };
        for name in ["first.dll", "second.dll", "third.dll"] {
            let base = if is_64 {
                emu.create_stub_pe64(name, &["Example"])
            } else {
                emu.create_stub_pe32(name, &["Example"]) as u64
            };
            assert_ne!(base, 0);
            assert_eq!(base % ALLOCATION_GRANULARITY, 0, "{name}, is_64={is_64}");
        }
    }
}

#[test]
fn pe_image_gaps_remain_owned_and_excluded_from_allocation() {
    for loader in LOADERS {
        let raw = image(loader, PAGE, 0x30000, 0x800, 0x200, PAGE);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "owned");
        let gap = base + 0x10000;
        assert!(!emu.maps.is_mapped(gap));
        assert!(!emu.maps.is_range_free(gap, 1), "{loader:?}");
        assert!(
            emu.maps
                .create_map("intruder", gap, 0x1000, Permission::READ_WRITE)
                .is_err()
        );
        assert_eq!(
            emu.maps
                .find_free_range(0x1000, ALLOCATION_GRANULARITY, base, base + 0x50000),
            Some(base + 0x40000)
        );
        assert_eq!(
            emu.maps
                .find_free_range_top_down(0x1000, ALLOCATION_GRANULARITY, base, base + 0x31000),
            None
        );
        let info = emu.maps.query_memory(gap);
        assert_eq!(info.allocation_base, base);
        assert_eq!(info.kind, MemoryKind::Image);
        assert!(!info.state.unwrap().committed);
        assert_eq!(info.size, 0x20000);
        let next = if loader.is_64() {
            emu.create_stub_pe64("next.dll", &["Example"])
        } else {
            emu.create_stub_pe32("next.dll", &["Example"]) as u64
        };
        assert!(next >= base + 0x31000);
    }
}

#[test]
fn pe_image_load_failure_rolls_back_earlier_regions() {
    for loader in LOADERS {
        let raw = image(loader, PAGE, PAGE, 0x800, 0x200, PAGE);
        let mut emu = loader.emu();
        emu.maps
            .create_map(
                "mwemu_alignment_rollback.probe",
                0x100000,
                0x1000,
                Permission::READ_WRITE,
            )
            .unwrap();
        let count = emu.maps.maps.len();
        let error = loader.try_load(&mut emu, &raw, "rollback").unwrap_err();
        assert!(error.message.contains("cannot map PE"), "{error}");
        assert!(
            error.message.contains("mwemu_alignment_rollback.probe"),
            "{error}"
        );
        assert_eq!(emu.maps.maps.len(), count);
        assert!(!emu.maps.exists_mapname("mwemu_alignment_rollback.pe"));
        assert_eq!(emu.maps.read_byte(0x100000), Some(0));
    }
}

#[test]
fn pe_image_stub_failure_rolls_back_earlier_regions() {
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.maps
            .create_map("broken.edata", 0x100000, 0x1000, Permission::READ_WRITE)
            .unwrap();
        let base = if is64 {
            emu.create_stub_pe64("broken.dll", &["Example"])
        } else {
            emu.create_stub_pe32("broken.dll", &["Example"]) as u64
        };
        assert_eq!(base, 0);
        assert_eq!(emu.maps.maps.len(), 1);
        assert!(emu.export_indexes.get_by_name("broken").is_none());
    }
}

fn sparse_image(loader: Loader) -> Vec<u8> {
    let mut raw = image(loader, PAGE, 0x30000, 0x800, 0x200, 4 * PAGE);
    let nt = u32::from_le_bytes(raw[0x3c..0x40].try_into().unwrap()) as usize;
    // Preserve a reserved tail beyond the final section as well as the middle gap.
    write_u32(&mut raw, nt + 24 + 56, 0x38000);
    raw
}

fn assert_image_owner(emu: &Emu, base: u64) {
    for offset in [0x1000, 0x10000, 0x35000] {
        let info = emu.maps.query_memory(base + offset);
        assert_eq!(info.allocation_base, base);
        assert_eq!(info.kind, MemoryKind::Image);
        assert!(!info.state.unwrap().committed);
        assert!(!emu.maps.is_range_free(base + offset, 1));
        assert_eq!(emu.maps.read_byte(base + offset), None);
    }
    assert_eq!(
        emu.maps.find_pe_image_info(base + 0x35000),
        Some((base, 0x38000))
    );
    assert_eq!(
        emu.maps
            .query_memory(base + 0x30000)
            .state
            .unwrap()
            .protection,
        0x40
    );
}

#[test]
fn pe_image_partial_unmap_keeps_owner_until_whole_view_is_released() {
    for loader in LOADERS {
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &sparse_image(loader), "lifetime");
        emu.maps.unmap_range(base + 0x31000, 0x1000);
        assert!(
            !emu.maps
                .query_memory(base + 0x31000)
                .state
                .unwrap()
                .committed
        );
        assert_eq!(emu.maps.read_byte(base + 0x32000), Some(0));
        assert!(!emu.maps.is_range_free(base + 0x31000, 0x1000));
        // Image identity must not depend on mutable guest headers.
        assert!(emu.maps.write_dword(base, 0));
        assert_eq!(
            emu.maps.find_pe_image_info(base + 0x35000),
            Some((base, 0x38000))
        );
        assert!(emu.maps.release_memory(base).is_err());
        sections::unmap(&mut emu, base + 0x10000).unwrap();
        assert!(emu.maps.is_range_free(base, 0x38000));
        assert!(emu.maps.find_pe_image_info(base).is_none());
        assert!(!emu.maps.is_mapped(base + 0x32000));
    }
}

#[test]
fn win32_can_write_image_code_without_granting_write_access() {
    const CODE: u64 = 0x400000;
    const PATCH: u8 = 0xcc;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let written = data + size_of::<u64>() as u64;
        let text = ImageRegion {
            name: "sample.text".into(),
            offset: 0,
            size: PAGE_SIZE,
            permission: Permission::READ_EXECUTE,
            data: &[0x90],
        };
        emu.maps.map_image(CODE, PAGE_SIZE, &[text]).unwrap();
        assert!(emu.maps.write_byte(data, PATCH));
        let args = [NT_CURRENT_PROCESS, CODE, data, 1, written];
        let result = call_winapi_export(&mut emu, "ntdll.dll", "NtWriteVirtualMemory", &args);
        assert_eq!(result, STATUS_PARTIAL_COPY);
        assert_eq!(memory::read_pointer(&emu, written), Some(0));
        assert_eq!(emu.maps.read_byte(CODE), Some(0x90));
        assert_eq!(
            call_winapi_export(&mut emu, "kernel32.dll", "WriteProcessMemory", &args),
            1
        );
        assert_eq!(memory::read_pointer(&emu, written), Some(1));
        assert_eq!(emu.maps.read_byte(CODE), Some(PATCH));
        assert!(emu.maps.can_access_range(CODE, 1, Permission::READ_EXECUTE));
        assert!(!emu.maps.can_access_range(CODE, 1, Permission::WRITE));
    }
}

#[test]
fn pe_image_query_and_allocation_apis_respect_reserved_holes() {
    for loader in LOADERS {
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &sparse_image(loader), "query");
        let gap = base + 0x10000;
        assert!(
            memory::allocate(
                &mut emu,
                gap,
                PAGE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE
            )
            .is_err()
        );
        assert!(
            emu.maps
                .protect_memory(gap, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
                .is_err()
        );
        let output = 0x5000000;
        emu.maps
            .create_map("query_output", output, 0x1000, Permission::READ_WRITE)
            .unwrap();
        let query: fn(&mut Emu) = |emu| memory::virtual_query(emu, false);
        let nt_query: fn(&mut Emu) = |emu| memory::nt_query(emu, WinApi(Stdcall));
        let (length, state_offset) = if loader.is_64() { (48, 32) } else { (28, 16) };
        let result = if loader.is_64() {
            call_winapi64(&mut emu, query, &[gap, output, length])
        } else {
            call_winapi32(&mut emu, query, &[gap as u32, output as u32, length as u32]) as u64
        };
        assert_eq!(result, length);
        assert_eq!(
            memory::read_pointer(&emu, output + memory::pointer_size(&emu)),
            Some(base)
        );
        assert_eq!(
            emu.maps.read_dword(output + state_offset),
            Some(MEM_RESERVE)
        );
        assert_eq!(
            emu.maps.read_dword(output + state_offset + 8),
            Some(MEM_IMAGE)
        );
        let expected = emu.maps.read_bytes(output, length as usize).into_owned();
        emu.maps.fill_range(output, 0xcc, length as usize);
        let result = if loader.is_64() {
            call_winapi64(
                &mut emu,
                nt_query,
                &[
                    NT_CURRENT_PROCESS,
                    gap,
                    MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION,
                    output,
                    length,
                    0,
                ],
            )
        } else {
            call_winapi32(
                &mut emu,
                nt_query,
                &[
                    NT_CURRENT_PROCESS as u32,
                    gap as u32,
                    MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION as u32,
                    output as u32,
                    length as u32,
                    0,
                ],
            ) as u64
        };
        assert_eq!(result, STATUS_SUCCESS);
        assert_eq!(
            emu.maps.read_bytes(output, length as usize).as_ref(),
            expected
        );
    }
}

#[test]
fn pe_image_native_and_minidump_snapshots_keep_unbacked_gaps() {
    for loader in LOADERS {
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &sparse_image(loader), "snapshot");
        assert_image_owner(&emu, base);
        let native = roundtrip_snapshot(&emu);
        assert_image_owner(&native, base);
        let directory = env::temp_dir().join(format!("mwemu_pe_owner_{loader:?}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("image.mdmp");
        Serialization::dump_to_minidump(&emu, path.to_str().unwrap()).unwrap();
        assert!(
            fs::metadata(&path).unwrap().len() < 0x10000,
            "gaps must not create backing bytes"
        );
        let mut restored = Serialization::load_from_minidump(path.to_str().unwrap())
            .expect("restore test snapshot");
        assert_image_owner(&restored, base);
        assert_eq!(
            restored.maps.read_dword(base + 0x30000),
            emu.maps.read_dword(base + 0x30000)
        );
        sections::unmap(&mut restored, base + 0x35000).unwrap();
        assert!(restored.maps.is_range_free(base, 0x38000));
        for file in fs::read_dir(&directory).unwrap() {
            fs::remove_file(file.unwrap().path()).unwrap();
        }
        fs::remove_dir(directory).unwrap();
    }
}

#[test]
fn pe_image_unmap_removes_stub_exports_and_reuses_the_range() {
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        let base = if is64 {
            emu.create_stub_pe64("unload.dll", &["Example"])
        } else {
            emu.create_stub_pe32("unload.dll", &["Example"]) as u64
        };
        assert!(emu.export_indexes.get_by_base(base).is_some());
        let unmap: fn(&mut Emu) = |emu| sections::nt_unmap(emu, WinApi(Stdcall));
        let result = if is64 {
            call_winapi64(&mut emu, unmap, &[NT_CURRENT_PROCESS, base + 0x1001])
        } else {
            call_winapi32(
                &mut emu,
                unmap,
                &[NT_CURRENT_PROCESS as u32, (base + 0x1001) as u32],
            ) as u64
        };
        assert_eq!(result, STATUS_SUCCESS);
        assert!(emu.export_indexes.get_by_base(base).is_none());
        assert!(emu.maps.is_range_free(base, 0x3000));
        let next = if is64 {
            emu.create_stub_pe64("replacement.dll", &["Example"])
        } else {
            emu.create_stub_pe32("replacement.dll", &["Example"]) as u64
        };
        assert_eq!(next, base);
    }
}

#[test]
fn pe_image_owner_and_backing_search_matches_exhaustive_candidates() {
    for owner in 1..20u64 {
        let mut maps = Maps::default();
        maps.map_image(owner, 3, &[]).unwrap();
        maps.create_map("backing", 24, 2, Permission::READ_WRITE)
            .unwrap();
        for (alignment, bottom, size) in iproduct!([1, 2, 4, 8, 16], 0..20, [1, 2, 3, 8]) {
            for top in bottom..32 {
                let candidates: Vec<_> = (bottom..top)
                    .filter(|&base| {
                        base % alignment == 0
                            && base + size <= top
                            && (base + size <= owner || base >= owner + 3)
                            && (base + size <= 24 || base >= 26)
                    })
                    .collect();
                assert_eq!(
                    maps.find_free_range(size, alignment, bottom, top),
                    candidates.first().copied()
                );
                assert_eq!(
                    maps.find_free_range_top_down(size, alignment, bottom, top),
                    candidates.last().copied()
                );
            }
        }
    }
}

#[test]
fn low_alignment_maps_file_gaps_and_zero_fills_to_image_end() {
    for (loader, file_size) in iproduct!(LOADERS, [0x1800, 0x5000]) {
        let mut raw = image(loader, 0x200, 0x800, 0x800, 0x20, 0x20);
        raw.resize(file_size, 0x5a);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "flat_gaps");
        for offset in [0x600, 0x800, 0x1000, 0x1800, 0x3fff] {
            let expected = raw.get(offset).copied().unwrap_or(0);
            assert_eq!(
                emu.maps.read_byte(base + offset as u64),
                Some(expected),
                "{loader:?}, offset={offset:#x}"
            );
        }
        assert!(!emu.maps.is_mapped(base + 0x4000));
        assert_eq!(emu.maps.query_memory(base + 0x600).allocation_base, base);
    }
}

#[test]
fn low_alignment_last_page_is_owned_but_not_read_from_overlay() {
    for loader in LOADERS {
        let mut raw = image(loader, 0x200, 0x800, 0x800, 0x20, 0x20);
        let nt = u32::from_le_bytes(raw[0x3c..0x40].try_into().unwrap()) as usize;
        write_u32(&mut raw, nt + 24 + 56, 0x2200);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "flat_tail");
        assert_eq!(emu.maps.read_byte(base + 0x21ff), Some(raw[0x21ff]));
        for offset in [0x2200, 0x2fff] {
            assert_eq!(emu.maps.read_byte(base + offset), Some(0));
            assert!(!emu.maps.is_range_free(base + offset, 1));
        }
        assert!(!emu.maps.is_mapped(base + 0x3000));
    }
}

#[test]
fn pe_startup_can_reset_registers_and_flags_independently() {
    for loader in [Loader::Pe32, Loader::Pe64] {
        let directory = tempfile::tempdir().unwrap();
        let raw = image(loader, PAGE, PAGE, PLACEMENT_SECTION, 0x200, PAGE);
        for name in ["ntdll.dll", "kernel32.dll", "kernelbase.dll", "sample.exe"] {
            fs::write(directory.path().join(name), &raw).unwrap();
        }
        let path = directory.path().join("sample.exe");
        for (clear_registers, clear_flags) in iproduct!([false, true], [false, true]) {
            let mut emu = loader.emu();
            emu.cfg.maps_folder = directory.path().to_string_lossy().into_owned();
            emu.regs_mut().rsi = 42;
            emu.flags_mut().f_cf = true;
            let options = PeLoadOptions {
                clear_registers,
                clear_flags,
            };
            emu.load_code_with_pe_options(path.to_str().unwrap(), options)
                .unwrap();
            assert_eq!(emu.regs().rsi, if clear_registers { 0 } else { 42 });
            assert_eq!(emu.flags().f_cf, !clear_flags);
        }
    }
}

#[test]
fn dll_attach_can_return_to_the_image_base_on_both_abis() {
    const RET: u8 = 0xc3;
    const RET_STDCALL: u8 = 0xc2;
    const ATTACH_ARGS: u8 = 3;
    const SLOT: u64 = size_of::<u64>() as u64;
    for loader in [Loader::Pe32, Loader::Pe64] {
        let directory = tempfile::tempdir().unwrap();
        let mut raw = image(loader, PAGE, PAGE, PLACEMENT_SECTION, 0x200, PAGE);
        let nt = ImageDosHeader::load(&raw, 0).e_lfanew as usize;
        let opt = nt + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
        let flags = &mut raw[opt - size_of::<u16>()..opt];
        let value = u16::from_le_bytes([flags[0], flags[1]]) | IMAGE_FILE_DLL;
        flags.copy_from_slice(&value.to_le_bytes());
        let entry = PLACEMENT_SECTION as usize;
        if loader.is_64() {
            raw[entry] = RET;
        } else {
            raw[entry..entry + 3].copy_from_slice(&[
                RET_STDCALL,
                ATTACH_ARGS * size_of::<u32>() as u8,
                0,
            ]);
        }
        for name in ["ntdll.dll", "kernel32.dll", "kernelbase.dll", "sample.dll"] {
            fs::write(directory.path().join(name), &raw).unwrap();
        }
        let mut emu = loader.emu();
        emu.cfg.maps_folder = directory.path().to_string_lossy().into_owned();
        emu.cfg.skip_unimplemented = false;
        emu.load_code(directory.path().join("sample.dll").to_str().unwrap())
            .unwrap();
        let base = emu.base;
        if loader.is_64() {
            let regs = emu.regs();
            assert_eq!(regs.rcx, base);
            assert_eq!(regs.rdx, DLL_PROCESS_ATTACH as u64);
            assert_eq!(regs.r8, 0);
            assert_eq!(emu.maps.read_qword(regs.rsp), Some(base));
            assert_eq!((regs.rsp + SLOT) % X64_STACK_ALIGNMENT, 0);
            assert!(
                emu.maps
                    .validate_write_range(regs.rsp + SLOT, X64_SHADOW_SPACE)
            );
        }
        assert_eq!(emu.run(Some(base)).unwrap(), base);
        assert!(!emu.process_terminated);
    }
}

#[test]
fn process_loader_respects_preferred_base_and_reports_allocation_failure() {
    for loader in [Loader::Pe32, Loader::Pe64] {
        let directory = env::temp_dir().join(format!("mwemu_pe_load_result_{loader:?}"));
        fs::create_dir_all(&directory).unwrap();
        let mut raw = image(loader, PAGE, PAGE, 0x800, 0x200, PAGE);
        let opt = ImageDosHeader::load(&raw, 0).e_lfanew as usize + 24;
        raw[opt + 70..opt + 72].fill(0); // This test requests preferred-base placement.
        // Supply import-free images locally so initialization never needs system DLLs.
        for name in ["ntdll.dll", "kernel32.dll", "kernelbase.dll", "sample.exe"] {
            fs::write(directory.join(name), &raw).unwrap();
        }
        let filename = directory.join("sample.exe");
        let preferred = ALLOC32_MIN as u32;
        for (base, span, succeeds) in [
            (0, 0x4000, true),
            (preferred, 0x4000, true),
            (0, u32::MAX - PAGE + 1, false),
        ] {
            let mut input = raw.clone();
            let nt = u32::from_le_bytes(input[0x3c..0x40].try_into().unwrap()) as usize;
            let image_base = nt + 24 + if loader.is_64() { 24 } else { 28 };
            write_u32(&mut input, image_base, base);
            write_u32(&mut input, nt + 24 + 56, span);
            fs::write(&filename, &input).unwrap();
            let mut emu = loader.emu();
            emu.cfg.maps_folder = directory.to_string_lossy().into_owned();
            emu.cfg.skip_unimplemented = false;
            let result = emu.load_code(filename.to_str().unwrap());
            assert_eq!(
                result.is_ok(),
                succeeds,
                "{loader:?}, span={span:#x}: {result:?}"
            );
            if succeeds {
                if base != 0 {
                    assert_eq!(emu.base, base as u64, "{loader:?}");
                }
                let base = emu.base;
                assert_ne!(base, 0);
                assert_eq!(emu.maps.read_word(base), Some(0x5a4d));
                assert_eq!(emu.pc(), base + PAGE as u64);
            } else {
                let message = result.unwrap_err().to_string();
                assert!(message.contains("cannot allocate PE"), "{message}");
                assert!(message.contains("sample.exe"), "{message}");
                assert_eq!(emu.instruction_count, 0);
            }
        }
        for name in ["ntdll.dll", "kernel32.dll", "kernelbase.dll", "sample.exe"] {
            fs::remove_file(directory.join(name)).unwrap();
        }
        fs::remove_dir(directory).unwrap();
    }
}

const PLACEMENT_SECTION: u32 = 0x800;
const POINTER_OFFSET: u32 = 0x20;
const POINTER_RVA: u64 = (PAGE + POINTER_OFFSET) as u64;

#[derive(Clone, Copy)]
enum Relocations {
    Present,
    Absent,
    Stripped,
}

fn placement_image(
    loader: Loader,
    preferred: u64,
    dynamic: bool,
    relocations: Relocations,
) -> Vec<u8> {
    const TABLE_OFFSET: u32 = 0x100;
    const BLOCK_SIZE: u32 = 12; // Two DWORDs, one pointer fixup and one padding entry.

    let mut raw = image(loader, PAGE, PAGE, PLACEMENT_SECTION, 0x200, PAGE);
    let nt = ImageDosHeader::load(&raw, 0).e_lfanew as usize;
    let opt = nt + 24;
    let coff_flags = u16::from_le_bytes(raw[nt + 22..opt].try_into().unwrap());
    let coff_flags = if matches!(relocations, Relocations::Stripped) {
        coff_flags | IMAGE_FILE_RELOCS_STRIPPED
    } else {
        coff_flags & !IMAGE_FILE_RELOCS_STRIPPED
    };
    raw[nt + 22..opt].copy_from_slice(&coff_flags.to_le_bytes());
    let dll_flags = if dynamic {
        IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE
    } else {
        0
    };
    raw[opt + 70..opt + 72].copy_from_slice(&dll_flags.to_le_bytes());

    raw[PLACEMENT_SECTION as usize] = 0xc3; // Position-independent entry point: ret.
    let pointer = (PLACEMENT_SECTION + POINTER_OFFSET) as usize;
    let value = match relocations {
        Relocations::Absent => PAGE_SIZE, // RVA, no fixup needed.
        Relocations::Present | Relocations::Stripped => preferred + PAGE_SIZE,
    };
    if loader.is_64() {
        raw[opt + 24..opt + 32].copy_from_slice(&preferred.to_le_bytes());
        raw[pointer..pointer + 8].copy_from_slice(&value.to_le_bytes());
    } else {
        write_u32(&mut raw, opt + 28, preferred as u32);
        write_u32(&mut raw, pointer, value as u32);
    }
    if matches!(relocations, Relocations::Present) {
        let directories = opt + if loader.is_64() { 112 } else { 96 };
        let directory = directories + IMAGE_DIRECTORY_ENTRY_BASERELOC * 8;
        write_u32(&mut raw, directory, PAGE + TABLE_OFFSET);
        write_u32(&mut raw, directory + 4, BLOCK_SIZE);
        let block = (PLACEMENT_SECTION + TABLE_OFFSET) as usize;
        write_u32(&mut raw, block, PAGE);
        write_u32(&mut raw, block + 4, BLOCK_SIZE);
        let kind = if loader.is_64() {
            IMAGE_REL_BASED_DIR64
        } else {
            IMAGE_REL_BASED_HIGHLOW
        };
        let entry = (kind << 12) | POINTER_OFFSET as u16;
        raw[block + 8..block + 10].copy_from_slice(&entry.to_le_bytes());
        raw[block + 10..block + 12].fill(0);
    }
    raw
}

#[test]
fn main_image_placement_honors_aslr_relocations_and_address_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("placement.exe");
    let filename = path.to_str().unwrap();

    for loader in [Loader::Pe32, Loader::Pe64] {
        let preferred = if loader.is_64() {
            0x1_4000_0000
        } else {
            0x0040_0000
        };
        let load = |dynamic, relocations, seed, occupied, configured_base| {
            fs::write(
                &path,
                placement_image(loader, preferred, dynamic, relocations),
            )
            .unwrap();
            let mut emu = loader.emu();
            emu.set_seed(seed);
            emu.cfg.code_base_addr = configured_base;
            if loader.is_64() {
                peb64::init_peb(&mut emu).unwrap();
            } else {
                peb32::init_peb(&mut emu).unwrap();
            }
            if occupied {
                emu.maps
                    .reserve_private(
                        preferred,
                        PAGE_SIZE,
                        PAGE_READWRITE,
                        Permission::READ_WRITE,
                        false,
                    )
                    .unwrap();
            }
            let before = emu.maps.maps.len();
            let result = if loader.is_64() {
                emu.load_pe64(filename, true, 0)
            } else {
                emu.load_pe32(filename, true, 0)
            };
            if occupied {
                let region = emu.maps.query_memory(preferred);
                assert_eq!(region.kind, MemoryKind::Private);
                assert_eq!(region.allocation_base, preferred);
                assert!(region.state.is_some_and(|page| !page.committed));
            }
            let Ok(image) = result else {
                assert_eq!(
                    emu.maps.maps.len(),
                    before,
                    "partial map on placement failure"
                );
                return None;
            };
            let base = image.base;
            assert_eq!(base % ALLOCATION_GRANULARITY, 0);
            assert_eq!(emu.pc(), base + PAGE_SIZE);
            let target = match relocations {
                Relocations::Absent => PAGE_SIZE,
                Relocations::Present | Relocations::Stripped => base + PAGE_SIZE,
            };
            assert_eq!(memory::read_pointer(&emu, base + POINTER_RVA), Some(target));
            let peb = emu.maps.get_mem("peb").get_base();
            let image_base_slot = peb + if loader.is_64() { 0x10 } else { 0x8 };
            assert_eq!(memory::read_pointer(&emu, image_base_slot), Some(base));
            Some(base)
        };

        let fixed = |occupied| load(true, Relocations::Stripped, 1, occupied, CFG_DEFAULT_BASE);
        assert_eq!(fixed(false), Some(preferred));
        assert_eq!(fixed(true), None);

        let preferred_first =
            |occupied| load(false, Relocations::Present, 1, occupied, CFG_DEFAULT_BASE);
        assert_eq!(preferred_first(false), Some(preferred));
        assert_ne!(
            preferred_first(true).expect("relocatable image can move"),
            preferred
        );

        for relocations in [Relocations::Present, Relocations::Absent] {
            let dynamic = |seed, occupied, configured_base| {
                load(true, relocations, seed, occupied, configured_base)
            };
            let first = dynamic(1, false, CFG_DEFAULT_BASE).expect("ASLR image can load");
            assert_ne!(first, preferred);
            assert_eq!(dynamic(1, false, CFG_DEFAULT_BASE), Some(first));
            assert_ne!(
                dynamic(1, true, CFG_DEFAULT_BASE).expect("occupied preferred base"),
                preferred
            );
            assert!((2..=8).any(|seed| {
                dynamic(seed, false, CFG_DEFAULT_BASE).expect("ASLR placement") != first
            }));
            let explicit = preferred + ALLOCATION_GRANULARITY;
            assert_eq!(dynamic(1, false, explicit), Some(explicit));
        }
    }
}

#[test]
fn system_dll_headers_and_relocations_agree_on_the_load_address() {
    for loader in LOADERS {
        let preferred = if loader.is_64() {
            0x1_4000_0000
        } else {
            0x0040_0000
        };
        if loader.is_64() {
            let fixed = placement_image(loader, preferred, false, Relocations::Stripped);
            let mut emu = loader.emu();
            assert_eq!(
                loader.load(&mut emu, &fixed, "preferred_dll_fixed"),
                preferred
            );
        }

        let raw = placement_image(loader, preferred, true, Relocations::Present);
        let mut emu = loader.emu();
        let base = loader.load(&mut emu, &raw, "preferred_dll_aslr");
        let range = if loader.is_64() {
            LIBS64_MIN..LIBS64_MAX
        } else {
            LIBS32_MIN..LIBS32_MAX
        };
        assert!(range.contains(&base));
        assert_eq!(
            memory::read_pointer(&emu, base + POINTER_RVA),
            Some(base + PAGE_SIZE)
        );
        let mapped = emu.maps.try_read_bytes(base, PAGE as usize).unwrap();
        let header = Header::parse(&mapped).unwrap();
        assert_eq!(
            header.optional_header.unwrap().windows_fields.image_base,
            base,
            "{loader:?}"
        );
    }
}

#[test]
fn pe_dependencies_preserve_main_image_identity() {
    for (loader, emulate_winapi) in iproduct!([Loader::Pe32, Loader::Pe64], [false, true]) {
        let mut emu = loader.emu();
        if loader.is_64() {
            peb64::init_peb(&mut emu).unwrap();
        } else {
            peb32::init_peb(&mut emu).unwrap();
        }
        let raw = image(loader, PAGE, PAGE, 0x800, 0x200, PAGE);
        let path = env::temp_dir().join("mwemu_pe_main_identity.exe");
        fs::write(&path, &raw).unwrap();
        let filename = path.to_str().unwrap();
        let main_base = 0x400000;
        emu.tls_callbacks = vec![0x12345678];
        let base = if loader.is_64() {
            emu.load_pe64(filename, true, main_base).unwrap().base
        } else {
            emu.load_pe32(filename, true, main_base as u32)
                .unwrap()
                .base
        };
        fs::remove_file(path).unwrap();
        assert_eq!(base, main_base);
        assert!(emu.tls_callbacks.is_empty());
        let entry = main_base + PAGE as u64;
        let peb = emu.maps.get_mem("peb").get_base();
        let image_base = if loader.is_64() {
            emu.maps.read_qword(peb + 0x10)
        } else {
            emu.maps.read_dword(peb + 0x8).map(u64::from)
        };
        assert_eq!(image_base, Some(main_base), "{loader:?}");

        // Main-image overrides must not place a dependency on top of the EXE.
        emu.cfg.code_base_addr = main_base;
        emu.cfg.emulate_winapi = emulate_winapi;
        let dependency = image(loader, PAGE, PAGE * 2, 0x800, 0x200, PAGE);
        let dll_base = loader.load(&mut emu, &dependency, "dependency_identity");
        assert_ne!(dll_base, main_base);
        assert_eq!(emu.base, main_base);
        assert_eq!(emu.pc(), entry);
        let current_raw = if loader.is_64() {
            emu.pe64_raw.as_deref()
        } else {
            emu.pe32_raw.as_deref()
        };
        assert_eq!(current_raw, Some(raw.as_slice()));
        let current_entry = if loader.is_64() {
            emu.pe64.as_ref().unwrap().opt.address_of_entry_point
        } else {
            emu.pe32.as_ref().unwrap().opt.address_of_entry_point
        };
        assert_eq!(current_entry, PAGE);
    }
}

#[test]
fn pe_loaders_report_read_errors_without_changing_image_state() {
    let path = env::temp_dir()
        .join("mwemu_missing_pe_directory")
        .join("missing.dll");
    assert!(!path.exists());
    for loader in LOADERS {
        let mut emu = loader.emu();
        let count = emu.maps.maps.len();
        let error = loader
            .load_file(&mut emu, path.to_str().unwrap())
            .unwrap_err();
        assert!(error.message.contains("cannot read PE file"), "{error}");
        assert!(error.message.contains("missing.dll"), "{error}");
        assert_eq!(emu.maps.maps.len(), count);
        assert!(emu.pe32.is_none() && emu.pe64.is_none());
    }
}

#[test]
fn pe_loaders_reject_invalid_images_before_mapping() {
    for loader in LOADERS {
        let wrong_arch = if loader.is_64() { LOADER32 } else { LOADER64 };
        for raw in [&[][..], b"not a PE".as_slice(), wrong_arch] {
            let mut emu = loader.emu();
            let count = emu.maps.maps.len();
            let error = loader.try_load(&mut emu, raw, "invalid").unwrap_err();
            assert!(error.message.contains("is not a PE"), "{loader:?}: {error}");
            assert!(
                error.message.contains("mwemu_alignment_invalid.dll"),
                "{error}"
            );
            assert_eq!(emu.maps.maps.len(), count);
        }
    }
}

#[test]
fn failed_library_load_does_not_register_a_module() {
    for loader in [Loader::Pe32, Loader::Pe64] {
        let directory = env::temp_dir().join(format!("mwemu_failed_dll_{loader:?}"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("broken.dll"), b"invalid PE").unwrap();
        let mut emu = loader.emu();
        emu.cfg.maps_folder = directory.to_string_lossy().into_owned();
        if loader.is_64() {
            peb64::init_peb(&mut emu).unwrap();
        } else {
            peb32::init_peb(&mut emu).unwrap();
        }
        let count = emu.maps.maps.len();
        let base = if loader.is_64() {
            winapi64::kernel32::load_library(&mut emu, "broken.dll")
        } else {
            winapi32::kernel32::load_library(&mut emu, "broken.dll")
        };
        let linked = if loader.is_64() {
            peb64::get_module_base("broken.dll", &mut emu)
        } else {
            peb32::get_module_base("broken.dll", &mut emu)
        };
        assert_eq!(base, 0);
        assert_eq!(linked, None);
        assert!(!emu.library_loaded);
        assert_eq!(emu.maps.maps.len(), count);
        fs::remove_file(directory.join("broken.dll")).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}

#[test]
fn windows_initialization_propagates_system_image_errors() {
    let directory = env::temp_dir().join("mwemu_invalid_system_dll");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("ntdll.dll"), b"invalid PE").unwrap();
    let mut emu = Loader::Pe64.emu();
    emu.cfg.maps_folder = directory.to_string_lossy().into_owned();
    let error = emu.init_win32(false, false).unwrap_err();
    assert!(error.message.contains("ntdll.dll"), "{error}");
    assert!(error.message.contains("is not a PE64"), "{error}");
    assert!(!emu.maps.exists_mapname("ntdll.pe"));
    fs::remove_file(directory.join("ntdll.dll")).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[test]
fn dll_mapping_preserves_host_path_case() {
    let directory = env::temp_dir().join("Mwemu_Pe_Path_Case");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("MixedCase.dll");
    let raw = image(Loader::Dll64, PAGE, PAGE, 0x800, 0x200, PAGE);
    fs::write(&path, &raw).unwrap();
    let mut emu = Loader::Dll64.emu();
    let mapped = emu.map_dll_pe64(path.to_str().unwrap()).unwrap();
    assert_eq!(mapped.image.filename, path.to_str().unwrap());
    assert_eq!(emu.maps.read_word(mapped.base), Some(0x5a4d));
    fs::remove_file(path).unwrap();
    fs::remove_dir(directory).unwrap();
}
