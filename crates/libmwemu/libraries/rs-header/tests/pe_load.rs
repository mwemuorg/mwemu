//! Import binding and relocation against an in-memory loader.

mod fixtures;

use std::array;
use std::collections::HashMap;

use fixtures::{LOADER32, LOADER64};
use rs_header::pe::PeLoader;
use rs_header::pe::pe32::{DelayLoadDirectory, PE32};
use rs_header::pe::pe64::PE64;
use rs_header::pe::shared::{
    IMAGE_DIRECTORY_ENTRY_BASERELOC, IMAGE_DIRECTORY_ENTRY_DELAY_LOAD,
    IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_DOS_SIGNATURE, IMAGE_FILE_MACHINE_AMD64,
    IMAGE_FILE_MACHINE_I386, IMAGE_FILE_RELOCS_STRIPPED, IMAGE_NT_SIGNATURE,
    IMAGE_NUMBEROF_DIRECTORY_ENTRIES, IMAGE_REL_BASED_DIR64, IMAGE_REL_BASED_HIGHLOW,
    IMAGE_SIZEOF_FILE_HEADER, IMAGE_SIZEOF_SHORT_NAME, ImageImportDescriptor, SECTION_HEADER_SZ,
};

const PREFERRED_BASE32: u32 = 0x0040_0000;
const REBASED32: u32 = 0x0050_0000;
const HIGH_LOAD_BASE64: u64 = 0x0001_8000_0000;
const REBASE_DELTA64: u64 = 0x1_0000;

const FILE_ALIGNMENT: u32 = 0x200;
const SECTION_ALIGNMENT: u32 = 0x1000;
const HEADERS_SIZE: usize = 0x400;
const SECTION_RVA: u32 = 0x2000;
const SECTION_RAW_SIZE: u32 = FILE_ALIGNMENT;
const IAT_RVA: u32 = SECTION_RVA + 0x80;
const DLL_NAME_RVA: u32 = SECTION_RVA + 0xc0;
const LOOKUP_RVA: u32 = SECTION_RVA + 0x100;
const DLL_HANDLE_RVA: u32 = SECTION_RVA + 0x140;
const DLL_NAME: &str = "ordinal.dll";

const ORDINALS: [u16; 3] = [7, 9, 11];
const EXPORT_FIRST: u32 = 0x8000_7000;
const EXPORT_LAST: u32 = 0x8000_b000;
const ORDINAL_FLAG32: u32 = 1 << (u32::BITS - 1);
const ORDINAL_FLAG64: u64 = 1 << (u64::BITS - 1);

const NT_HEADER: usize = 0x80;
const COFF_HEADER: usize = NT_HEADER + size_of::<u32>();
const OPTIONAL_HEADER: usize = COFF_HEADER + IMAGE_SIZEOF_FILE_HEADER as usize;
const COFF_OPTIONAL_SIZE: usize = 16;
const DIRECTORY_SIZE: usize = size_of::<[u32; 2]>();

#[derive(Clone, Copy)]
enum Format {
    Pe32,
    Pe64,
}

impl Format {
    fn directories(self) -> usize {
        const PE32_FIXED_OPTIONAL_SIZE: usize = 96;
        const PE32_PLUS_FIXED_OPTIONAL_SIZE: usize = 112;
        OPTIONAL_HEADER
            + match self {
                Self::Pe32 => PE32_FIXED_OPTIONAL_SIZE,
                Self::Pe64 => PE32_PLUS_FIXED_OPTIONAL_SIZE,
            }
    }

    fn image(self, section_name: &[u8], directory: usize, directory_size: usize) -> Vec<u8> {
        const DOS_NT_POINTER: usize = 0x3c;
        const OPTIONAL_ALIGNMENT: usize = 32;
        const OPTIONAL_IMAGE_SIZE: usize = 56;
        const PE32_MAGIC: u16 = 0x10b;
        const PE32_PLUS_MAGIC: u16 = 0x20b;

        let mut raw = vec![0; HEADERS_SIZE + SECTION_RAW_SIZE as usize];
        let directories = self.directories();
        let section = directories + IMAGE_NUMBEROF_DIRECTORY_ENTRIES * DIRECTORY_SIZE;
        let optional_size = (section - OPTIONAL_HEADER) as u16;
        put(&mut raw, 0, &IMAGE_DOS_SIGNATURE.to_le_bytes());
        put(&mut raw, DOS_NT_POINTER, &(NT_HEADER as u32).to_le_bytes());
        put(&mut raw, NT_HEADER, &IMAGE_NT_SIGNATURE.to_le_bytes());
        let (machine, magic) = match self {
            Self::Pe32 => (IMAGE_FILE_MACHINE_I386, PE32_MAGIC),
            Self::Pe64 => (IMAGE_FILE_MACHINE_AMD64, PE32_PLUS_MAGIC),
        };
        put(
            &mut raw,
            COFF_HEADER,
            [machine, 1].map(u16::to_le_bytes).as_flattened(),
        );
        put(
            &mut raw,
            COFF_HEADER + COFF_OPTIONAL_SIZE,
            &optional_size.to_le_bytes(),
        );
        put(&mut raw, OPTIONAL_HEADER, &magic.to_le_bytes());
        let alignment = OPTIONAL_HEADER + OPTIONAL_ALIGNMENT;
        match self {
            Self::Pe32 => put(
                &mut raw,
                alignment - size_of::<u32>(),
                &PREFERRED_BASE32.to_le_bytes(),
            ),
            Self::Pe64 => put(
                &mut raw,
                alignment - size_of::<u64>(),
                &HIGH_LOAD_BASE64.to_le_bytes(),
            ),
        }
        put_dwords(&mut raw, alignment, [SECTION_ALIGNMENT, FILE_ALIGNMENT]);
        put_dwords(
            &mut raw,
            OPTIONAL_HEADER + OPTIONAL_IMAGE_SIZE,
            [SECTION_RVA + SECTION_ALIGNMENT, HEADERS_SIZE as u32],
        );
        put_dwords(
            &mut raw,
            directories - size_of::<u32>(),
            [(directory + 1) as u32],
        );
        put_dwords(
            &mut raw,
            directories + directory * DIRECTORY_SIZE,
            [SECTION_RVA, directory_size as u32],
        );
        put(&mut raw, section, section_name);
        put_dwords(
            &mut raw,
            section + IMAGE_SIZEOF_SHORT_NAME,
            [
                SECTION_ALIGNMENT,
                SECTION_RVA,
                SECTION_RAW_SIZE,
                HEADERS_SIZE as u32,
            ],
        );
        raw
    }
}

#[test]
fn headers_must_fit_the_input_and_the_declared_optional_size() {
    for format in [Format::Pe32, Format::Pe64] {
        let parse = |raw: &[u8]| match format {
            Format::Pe32 => PE32::parse("headers.exe", raw).map(|pe| pe.opt.data_directory),
            Format::Pe64 => PE64::parse("headers.exe", raw).map(|pe| pe.opt.data_directory),
        };
        let mut raw = format.image(b".data", IMAGE_DIRECTORY_ENTRY_IMPORT, 0);
        let directories = format.directories();
        let section = directories + IMAGE_NUMBEROF_DIRECTORY_ENTRIES * DIRECTORY_SIZE;
        let end = section + SECTION_HEADER_SZ;
        for len in 0..end {
            assert!(
                parse(&raw[..len]).is_err(),
                "accepted {len} of {end} header bytes"
            );
        }
        assert!(parse(&raw[..end]).is_ok());

        let count = directories - size_of::<u32>();
        put_dwords(&mut raw, count, [u32::MAX]);
        assert!(parse(&raw).is_err());

        // Undeclared directories do not include optional padding or the first section.
        put_dwords(&mut raw, count, [0]);
        raw[directories..section].fill(0xff);
        assert!(
            parse(&raw)
                .unwrap()
                .iter()
                .all(|entry| entry.virtual_address == 0)
        );
        raw.drain(directories..section);
        let fixed_size = (directories - OPTIONAL_HEADER) as u16;
        put(
            &mut raw,
            COFF_HEADER + COFF_OPTIONAL_SIZE,
            &fixed_size.to_le_bytes(),
        );
        assert!(
            parse(&raw)
                .unwrap()
                .iter()
                .all(|entry| entry.virtual_address == 0)
        );
        put_dwords(&mut raw, count, [1]);
        assert!(parse(&raw).is_err());
    }
}

fn section_offset(rva: u32) -> usize {
    HEADERS_SIZE + (rva - SECTION_RVA) as usize
}

fn put(raw: &mut [u8], offset: usize, bytes: &[u8]) {
    raw[offset..offset + bytes.len()].copy_from_slice(bytes);
}

fn put_dwords<const N: usize>(raw: &mut [u8], offset: usize, words: [u32; N]) {
    put(raw, offset, words.map(u32::to_le_bytes).as_flattened());
}

#[derive(Default)]
struct Mock {
    available: bool,
    mem: HashMap<u64, u8>,
    next: u64,
    resolved: HashMap<String, u64>,
    resolved_ordinals: HashMap<(String, u16), u64>,
    ordinal_calls: Vec<(String, u16)>,
    writes: Vec<u64>,
}

impl Mock {
    fn new() -> Self {
        const FIRST_EXPORT_ADDRESS: u64 = 0x7000_0000;
        Self {
            available: true,
            next: FIRST_EXPORT_ADDRESS,
            ..Self::default()
        }
    }

    fn with_ordinals() -> Self {
        let mut mock = Self::new();
        for (ordinal, address) in [(ORDINALS[0], EXPORT_FIRST), (ORDINALS[2], EXPORT_LAST)] {
            mock.resolved_ordinals
                .insert((DLL_NAME.to_owned(), ordinal), address as u64);
        }
        mock
    }

    fn read<const N: usize>(&self, addr: u64) -> [u8; N] {
        array::from_fn(|i| self.mem[&(addr + i as u64)])
    }

    fn check_ordinals<const WIDTH: usize>(&self, iat: u64) {
        assert_eq!(
            self.ordinal_calls,
            ORDINALS.map(|n| (DLL_NAME.to_owned(), n))
        );
        let last = iat + 2 * WIDTH as u64;
        assert_eq!(
            self.writes,
            [iat, last],
            "only resolved IAT slots are writable"
        );
        assert_eq!(self.mem.len(), 2 * WIDTH);
        for (slot, export) in [(iat, EXPORT_FIRST), (last, EXPORT_LAST)] {
            assert_eq!(
                self.read::<WIDTH>(slot),
                (export as u64).to_le_bytes()[..WIDTH]
            );
        }
    }
}

impl PeLoader for Mock {
    fn is_mapped(&self, _addr: u64) -> bool {
        true
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> bool {
        for (i, b) in data.iter().enumerate() {
            self.mem.insert(addr + i as u64, *b);
        }
        true
    }

    fn write_dword(&mut self, addr: u64, val: u32) -> bool {
        self.writes.push(addr);
        self.write_bytes(addr, &val.to_le_bytes())
    }

    fn write_qword(&mut self, addr: u64, val: u64) -> bool {
        self.writes.push(addr);
        self.write_bytes(addr, &val.to_le_bytes())
    }

    fn load_library(&mut self, _libname: &str) -> u64 {
        const MODULE_HANDLE: u64 = 0x1000;
        if self.available { MODULE_HANDLE } else { 0 }
    }

    fn resolve_api_name(&mut self, name: &str) -> u64 {
        self.resolve_api_name_in_module("?", name)
    }

    fn resolve_api_name_in_module(&mut self, _module: &str, name: &str) -> u64 {
        *self.resolved.entry(name.to_owned()).or_insert_with(|| {
            let address = self.next;
            self.next += 1;
            address
        })
    }

    fn resolve_api_ordinal_in_module(&mut self, module: &str, ordinal: u16) -> u64 {
        let key = (module.to_ascii_lowercase(), ordinal);
        self.ordinal_calls.push(key.clone());
        self.resolved_ordinals.get(&key).copied().unwrap_or(0)
    }

    fn search_api_name(&mut self, name: &str) -> (u64, String, String) {
        (
            self.resolve_api_name(name),
            "mock".to_string(),
            name.to_string(),
        )
    }
}

#[test]
fn real_images_bind_only_declared_imports() {
    let mut pe32 = PE32::parse("loader32.exe", LOADER32).expect("valid PE fixture");
    let mut pe64 = PE64::parse("loader64.exe", LOADER64).expect("valid PE fixture");
    let mut mock = Mock::new();
    pe32.iat_binding(LOADER32, &mut mock, REBASED32);
    pe32.delay_load_binding(LOADER32, &mut mock, REBASED32);
    // The PE32 fixture has only the terminating import descriptor.
    assert!(mock.writes.is_empty());
    assert!(pe32.iat_names.is_empty());
    pe32.apply_relocations(LOADER32, &mut mock, REBASED32);

    let base = pe64.opt.image_base + REBASE_DELTA64;
    pe64.iat_binding(LOADER64, &mut mock, base);
    pe64.delay_load_binding(LOADER64, &mut mock, base);
    pe64.apply_relocations(LOADER64, &mut mock, base);
    assert!(!pe64.iat_names.is_empty());
    for (&addr, full) in &pe64.iat_names {
        assert_eq!(
            pe64.import_addr_to_name(addr),
            full.split_once('!').unwrap().1
        );
        assert_eq!(pe64.import_addr_to_dll_and_name(addr), *full);
    }
    assert!(pe64.import_addr_to_name(u64::MAX).is_empty());
}

#[derive(Clone, Copy, PartialEq)]
enum ImportTable {
    InPlace,
    Separate,
    Delay,
}

fn ordinal_image(format: Format, table: ImportTable) -> Vec<u8> {
    let (directory, size) = if table == ImportTable::Delay {
        (IMAGE_DIRECTORY_ENTRY_DELAY_LOAD, DelayLoadDirectory::size())
    } else {
        (IMAGE_DIRECTORY_ENTRY_IMPORT, ImageImportDescriptor::size())
    };
    let mut raw = format.image(b".idata", directory, size);
    let descriptor = section_offset(SECTION_RVA);
    match table {
        ImportTable::Delay => put_dwords(
            &mut raw,
            descriptor,
            [
                0,
                DLL_NAME_RVA,
                DLL_HANDLE_RVA,
                IAT_RVA,
                LOOKUP_RVA,
                0,
                0,
                0,
            ],
        ),
        ImportTable::InPlace | ImportTable::Separate => {
            let lookup = if table == ImportTable::Separate {
                LOOKUP_RVA
            } else {
                0
            };
            put_dwords(&mut raw, descriptor, [lookup, 0, 0, DLL_NAME_RVA, IAT_RVA]);
        }
    }
    // Both the DLL name and the lookup table end in the zero-filled section.
    put(&mut raw, section_offset(DLL_NAME_RVA), DLL_NAME.as_bytes());
    let lookup = if table == ImportTable::InPlace {
        IAT_RVA
    } else {
        LOOKUP_RVA
    };
    let slot = section_offset(lookup);
    match format {
        Format::Pe32 => put_dwords(&mut raw, slot, ORDINALS.map(|n| ORDINAL_FLAG32 | n as u32)),
        Format::Pe64 => {
            let thunks = ORDINALS.map(|n| (ORDINAL_FLAG64 | n as u64).to_le_bytes());
            put(&mut raw, slot, thunks.as_flattened());
        }
    }
    raw
}

fn pe32_imports(table: ImportTable) -> (PE32, Vec<u8>) {
    let raw = ordinal_image(Format::Pe32, table);
    (
        PE32::parse("imports.exe", &raw).expect("valid PE fixture"),
        raw,
    )
}

fn pe64_imports(table: ImportTable) -> (PE64, Vec<u8>) {
    let raw = ordinal_image(Format::Pe64, table);
    (
        PE64::parse("imports.exe", &raw).expect("valid PE fixture"),
        raw,
    )
}

fn check_names(short: [String; 3], full: [String; 3]) {
    assert_eq!(short, ["#7", "#9", "#11"]);
    assert_eq!(
        full,
        ["ordinal.dll!#7", "ordinal.dll!#9", "ordinal.dll!#11"]
    );
}

fn check_delay_descriptor(descriptors: &[DelayLoadDirectory]) {
    let [descriptor] = descriptors else {
        panic!("expected one delay import descriptor")
    };
    assert_eq!(descriptor.name, DLL_NAME);
    assert_eq!(descriptor.address_table, IAT_RVA);
    assert_eq!(descriptor.name_table, LOOKUP_RVA);
    assert_eq!(descriptor.bound_delay_import_table, 0);
}

#[test]
fn pe32_binds_ordinals_from_shared_separate_and_delay_tables() {
    for table in [
        ImportTable::InPlace,
        ImportTable::Separate,
        ImportTable::Delay,
    ] {
        let (mut pe, raw) = pe32_imports(table);
        let mut mock = Mock::with_ordinals();
        if table == ImportTable::Delay {
            check_delay_descriptor(&pe.delay_load_dir);
            pe.delay_load_binding(&raw, &mut mock, REBASED32);
        } else {
            assert_eq!(pe.image_import_descriptor[0].name, DLL_NAME);
            pe.iat_binding(&raw, &mut mock, REBASED32);
        }
        mock.check_ordinals::<{ size_of::<u32>() }>(REBASED32 as u64 + IAT_RVA as u64);
        let keys = [
            EXPORT_FIRST,
            ORDINAL_FLAG32 | ORDINALS[1] as u32,
            EXPORT_LAST,
        ];
        check_names(
            keys.map(|a| pe.import_addr_to_name(a)),
            keys.map(|a| pe.import_addr_to_dll_and_name(a)),
        );
    }
}

#[test]
fn pe64_binds_ordinals_from_shared_separate_and_delay_tables() {
    for table in [
        ImportTable::InPlace,
        ImportTable::Separate,
        ImportTable::Delay,
    ] {
        let (mut pe, raw) = pe64_imports(table);
        let mut mock = Mock::with_ordinals();
        if table == ImportTable::Delay {
            check_delay_descriptor(&pe.delay_load_dir);
            pe.delay_load_binding(&raw, &mut mock, HIGH_LOAD_BASE64);
        } else {
            assert_eq!(pe.image_import_descriptor[0].name, DLL_NAME);
            pe.iat_binding(&raw, &mut mock, HIGH_LOAD_BASE64);
        }
        mock.check_ordinals::<{ size_of::<u64>() }>(HIGH_LOAD_BASE64 + IAT_RVA as u64);
        let keys = [
            EXPORT_FIRST as u64,
            ORDINAL_FLAG64 | ORDINALS[1] as u64,
            EXPORT_LAST as u64,
        ];
        check_names(
            keys.map(|a| pe.import_addr_to_name(a)),
            keys.map(|a| pe.import_addr_to_dll_and_name(a)),
        );
    }
}

#[test]
fn pe64_delay_imports_can_read_ordinals_from_the_iat() {
    let (mut pe, mut raw) = pe64_imports(ImportTable::Delay);
    pe.delay_load_dir[0].name_table = IAT_RVA;
    let lookup = section_offset(LOOKUP_RVA);
    let table_bytes = (ORDINALS.len() + 1) * size_of::<u64>();
    raw.copy_within(lookup..lookup + table_bytes, section_offset(IAT_RVA));
    let mut mock = Mock::with_ordinals();
    pe.delay_load_binding(&raw, &mut mock, HIGH_LOAD_BASE64);
    mock.check_ordinals::<{ size_of::<u64>() }>(HIGH_LOAD_BASE64 + IAT_RVA as u64);
}

#[test]
fn named_imports_in_headers_bind_with_aligned_image_offsets() {
    const PROBE_HINT_NAME: &[u8] = b"\0\0Probe\0";
    const LOWERCASE_PROBE_HINT_NAME: &[u8] = b"\0\0probe\0";
    for pointer_delta in [0, 1] {
        let (mut pe32, mut raw32) = pe32_imports(ImportTable::InPlace);
        let (mut pe64, mut raw64) = pe64_imports(ImportTable::InPlace);
        let headers_end = pe32.opt.size_of_headers.min(pe64.opt.size_of_headers);
        let lowercase_probe_rva = headers_end - LOWERCASE_PROBE_HINT_NAME.len() as u32;
        let probe_rva = lowercase_probe_rva - PROBE_HINT_NAME.len() as u32;
        let thunks = [probe_rva, lowercase_probe_rva, 0];
        let thunk_offset = section_offset(IAT_RVA);

        put_dwords(&mut raw32, thunk_offset, thunks);
        let thunks64 = thunks.map(u64::from).map(u64::to_le_bytes);
        put(&mut raw64, thunk_offset, thunks64.as_flattened());
        for raw in [&mut raw32, &mut raw64] {
            put(raw, probe_rva as usize, PROBE_HINT_NAME);
            put(raw, lowercase_probe_rva as usize, LOWERCASE_PROBE_HINT_NAME);
        }
        pe32.sect_hdr[0].pointer_to_raw_data += pointer_delta;
        pe64.sect_hdr[0].pointer_to_raw_data += pointer_delta;
        let mut mock32 = Mock::new();
        let mut mock64 = Mock::new();
        let base32 = pe32.opt.image_base;
        pe32.iat_binding(&raw32, &mut mock32, base32);
        pe64.iat_binding(&raw64, &mut mock64, HIGH_LOAD_BASE64);
        let iat32 = base32 as u64 + IAT_RVA as u64;
        let iat64 = HIGH_LOAD_BASE64 + IAT_RVA as u64;
        let slots32 = [iat32, iat32 + size_of::<u32>() as u64];
        let slots64 = [iat64, iat64 + size_of::<u64>() as u64];
        assert_eq!(mock32.writes, slots32);
        assert_eq!(mock64.writes, slots64);
        assert_eq!(
            slots32.map(|slot| pe32.import_addr_to_name(u32::from_le_bytes(mock32.read(slot)))),
            ["Probe", "probe"]
        );
        assert_eq!(
            slots64.map(|slot| pe64.import_addr_to_name(u64::from_le_bytes(mock64.read(slot)))),
            ["Probe", "probe"]
        );
        for mock in [&mut mock32, &mut mock64] {
            mock.available = false;
            mock.writes.clear();
        }
        pe32.iat_binding(&raw32, &mut mock32, base32);
        pe64.iat_binding(&raw64, &mut mock64, HIGH_LOAD_BASE64);
        assert!(mock32.writes.is_empty() && mock64.writes.is_empty());
        for (rva, name) in [
            (probe_rva, "ordinal.dll!Probe"),
            (lowercase_probe_rva, "ordinal.dll!probe"),
        ] {
            assert_eq!(pe32.import_addr_to_dll_and_name(rva), name);
            assert_eq!(pe64.import_addr_to_dll_and_name(rva as u64), name);
        }
    }
}

#[test]
fn unavailable_bound_imports_use_the_original_lookup_thunk() {
    let (mut pe32, mut raw32) = pe32_imports(ImportTable::Separate);
    let (mut pe64, mut raw64) = pe64_imports(ImportTable::Separate);
    let mut mock = Mock {
        available: false,
        ..Mock::new()
    };
    let iat = section_offset(IAT_RVA);
    let lookup = section_offset(LOOKUP_RVA);
    let name = pe32.opt.size_of_headers.min(pe64.opt.size_of_headers) - 16;
    for raw in [&mut raw32, &mut raw64] {
        put(raw, name as usize, b"\0\0BoundCall\0");
    }
    put(&mut raw32, lookup, &name.to_le_bytes());
    put(&mut raw64, lookup, &(name as u64).to_le_bytes());
    put(&mut raw32, iat, &0x6600_1234u32.to_le_bytes());
    put(&mut raw64, iat, &0x7ff0_6600_1234u64.to_le_bytes());
    pe32.image_import_descriptor[0].time_date_stamp = 1;
    pe64.image_import_descriptor[0].time_date_stamp = u32::MAX;
    let base = pe32.opt.image_base;
    pe32.iat_binding(&raw32, &mut mock, base);
    pe64.iat_binding(&raw64, &mut mock, HIGH_LOAD_BASE64);
    let thunk32 = u32::from_le_bytes(mock.read(base as u64 + IAT_RVA as u64));
    let thunk64 = u64::from_le_bytes(mock.read(HIGH_LOAD_BASE64 + IAT_RVA as u64));
    assert_eq!(thunk32, name);
    assert_eq!(thunk64, name as u64);
    assert_eq!(
        pe32.import_addr_to_dll_and_name(thunk32),
        "ordinal.dll!BoundCall"
    );
    assert_eq!(
        pe64.import_addr_to_dll_and_name(thunk64),
        "ordinal.dll!BoundCall"
    );
}

#[test]
fn unavailable_dlls_cannot_claim_each_others_ordinal() {
    let (mut pe32, raw32) = pe32_imports(ImportTable::InPlace);
    let (mut pe64, raw64) = pe64_imports(ImportTable::InPlace);
    let mut mock = Mock {
        available: false,
        ..Mock::new()
    };
    let base32 = pe32.opt.image_base;
    pe32.iat_binding(&raw32, &mut mock, base32);
    pe64.iat_binding(&raw64, &mut mock, HIGH_LOAD_BASE64);
    assert_eq!(
        pe32.import_addr_to_dll_and_name(ORDINAL_FLAG32 | ORDINALS[0] as u32),
        "ordinal.dll!#7"
    );
    assert_eq!(
        pe64.import_addr_to_dll_and_name(ORDINAL_FLAG64 | ORDINALS[0] as u64),
        "ordinal.dll!#7"
    );
    for (descriptors, table_bytes) in [
        (
            &mut pe32.image_import_descriptor,
            ((ORDINALS.len() + 1) * size_of::<u32>()) as u32,
        ),
        (
            &mut pe64.image_import_descriptor,
            ((ORDINALS.len() + 1) * size_of::<u64>()) as u32,
        ),
    ] {
        // The extra IATs fit between the import descriptors and the original IAT.
        let mut next_iat = IAT_RVA;
        for module in ["second.dll", "third.dll"] {
            next_iat -= table_bytes;
            descriptors.push(ImageImportDescriptor {
                name: module.to_owned(),
                original_first_thunk: IAT_RVA,
                first_thunk: next_iat,
                ..descriptors[0]
            });
        }
    }
    pe32.iat_binding(&raw32, &mut mock, base32);
    pe64.iat_binding(&raw64, &mut mock, HIGH_LOAD_BASE64);
    assert!(mock.ordinal_calls.is_empty());
    assert!(mock.writes.is_empty());
    assert!(
        pe32.import_addr_to_dll_and_name(ORDINAL_FLAG32 | ORDINALS[0] as u32)
            .is_empty()
    );
    assert!(
        pe64.import_addr_to_dll_and_name(ORDINAL_FLAG64 | ORDINALS[0] as u64)
            .is_empty()
    );
}

const RELOC_HEADER_SIZE: usize = size_of::<[u32; 2]>();
const RELOC_BLOCK_SIZE: usize = RELOC_HEADER_SIZE + size_of::<[u16; 2]>();
const FIXUP_TYPE_SHIFT: u32 = 12;
const RESERVED_FIXUP: u16 = 6 << FIXUP_TYPE_SHIFT;
const LAST_PAGE_OFFSET: u16 = (1 << FIXUP_TYPE_SHIFT) - 1;

const FIXUP_OFFSET: u16 = 0x30;
const FIXUP_RVA: u32 = SECTION_RVA + FIXUP_OFFSET as u32;
const REFERENCED_RVA: u32 = 0x1234;
const RELOC_DIRECTORY_COUNT: u32 = (IMAGE_DIRECTORY_ENTRY_BASERELOC + 1) as u32;

fn put_fixups(raw: &mut [u8], page: u32, entries: [u16; 2]) {
    let block = section_offset(SECTION_RVA);
    put_dwords(raw, block, [page, RELOC_BLOCK_SIZE as u32]);
    put(
        raw,
        block + RELOC_HEADER_SIZE,
        entries.map(u16::to_le_bytes).as_flattened(),
    );
}

fn pe32_relocations() -> (PE32, Vec<u8>) {
    let mut raw = Format::Pe32.image(b".reloc", IMAGE_DIRECTORY_ENTRY_BASERELOC, RELOC_BLOCK_SIZE);
    put_fixups(
        &mut raw,
        SECTION_RVA,
        [
            (IMAGE_REL_BASED_HIGHLOW << FIXUP_TYPE_SHIFT) | FIXUP_OFFSET,
            0,
        ],
    );
    put_dwords(
        &mut raw,
        section_offset(FIXUP_RVA),
        [PREFERRED_BASE32 + REFERENCED_RVA],
    );
    (
        PE32::parse("reloc.exe", &raw).expect("valid PE fixture"),
        raw,
    )
}

#[test]
fn pe32_highlow_patches_only_the_target_at_a_different_base() {
    let (pe, raw) = pe32_relocations();
    let mut mock = Mock::new();
    pe.apply_relocations(&raw, &mut mock, PREFERRED_BASE32);
    assert!(mock.mem.is_empty());
    pe.apply_relocations(&raw, &mut mock, REBASED32);
    let addr = (REBASED32 + FIXUP_RVA) as u64;
    assert_eq!(mock.writes, [addr]);
    assert_eq!(
        u32::from_le_bytes(mock.read(addr)),
        REBASED32 + REFERENCED_RVA
    );
}

#[test]
fn pe32_rebase_distinguishes_fixed_images_no_fixups_and_invalid_tables() {
    let (mut pe, mut raw) = pe32_relocations();
    assert!(pe.can_relocate(&raw));
    let valid = (IMAGE_REL_BASED_HIGHLOW << FIXUP_TYPE_SHIFT) | FIXUP_OFFSET;
    put_fixups(&mut raw, SECTION_RVA, [valid, RESERVED_FIXUP]);
    assert!(
        !pe.can_relocate(&raw),
        "unsupported fixup after a valid one"
    );
    put_fixups(&mut raw, SECTION_RVA, [0, 0]);
    assert!(pe.can_relocate(&raw), "valid no-op block");

    pe.fh.characteristics |= IMAGE_FILE_RELOCS_STRIPPED;
    assert!(!pe.can_relocate(&raw));
    pe.fh.characteristics &= !IMAGE_FILE_RELOCS_STRIPPED;
    for tail in [size_of::<u16>(), size_of::<u32>(), RELOC_HEADER_SIZE * 2] {
        pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size =
            (RELOC_BLOCK_SIZE + tail) as u32;
        assert!(
            !pe.can_relocate(&raw),
            "invalid trailing zero block of {tail} bytes"
        );
    }
    pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = 0;
    assert!(!pe.can_relocate(&raw), "nonzero RVA with zero size");
    pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].virtual_address = 0;
    assert!(pe.can_relocate(&raw), "no fixups required");
    pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = RELOC_BLOCK_SIZE as u32;
    pe.opt.number_of_rva_and_sizes = IMAGE_DIRECTORY_ENTRY_BASERELOC as u32;
    assert!(pe.can_relocate(&raw), "undeclared directory");
}

#[test]
fn sectionless_flat_images_still_require_all_fixed_fields() {
    const SECTION_COUNT: usize = COFF_HEADER + size_of::<u16>();
    const ALIGNMENTS: usize = OPTIONAL_HEADER + 32;
    const FLAT_ALIGNMENT: u32 = 4;
    let format = Format::Pe32;
    let mut raw = format.image(b".text", IMAGE_DIRECTORY_ENTRY_IMPORT, 0);
    put(&mut raw, SECTION_COUNT, &0u16.to_le_bytes());
    put(
        &mut raw,
        COFF_HEADER + COFF_OPTIONAL_SIZE,
        &8u16.to_le_bytes(),
    );
    put_dwords(&mut raw, ALIGNMENTS, [FLAT_ALIGNMENT; 2]);
    let end = format.directories();
    let count = end - size_of::<u32>();
    put_dwords(&mut raw, count, [0]);
    let image = PE32::parse("flat", &raw[..end]).unwrap();
    assert!(image.image_layout().is_flat());
    assert!(image.image_layout().sections.is_empty());
    assert!(PE32::parse("truncated", &raw[..end - 1]).is_err());
    put_dwords(&mut raw, count, [1]);
    assert!(PE32::parse("overdeclared", &raw).is_err());
    put_dwords(&mut raw, count, [0]);
    put_dwords(&mut raw, ALIGNMENTS, [SECTION_ALIGNMENT, FILE_ALIGNMENT]);
    assert!(PE32::parse("not flat", &raw).is_err());
}

#[test]
fn incomplete_optional_headers_cannot_declare_a_position_independent_image() {
    let (mut pe, raw) = pe32_relocations();
    pe.opt.number_of_rva_and_sizes = 0;
    let directories = Format::Pe32.directories();
    assert!(pe.can_relocate(&raw));
    assert!(
        !pe.can_relocate(&raw[..directories - 1]),
        "truncated directory count"
    );
    pe.opt.number_of_rva_and_sizes = RELOC_DIRECTORY_COUNT;
    let entry = directories + IMAGE_DIRECTORY_ENTRY_BASERELOC * DIRECTORY_SIZE;
    assert!(!pe.can_relocate(&raw[..entry]), "missing directory entry");

    let (mut pe, raw) = pe64_imports(ImportTable::InPlace);
    pe.opt.number_of_rva_and_sizes = 0;
    assert!(pe.can_relocate(&raw));
    let fixed_header = (Format::Pe64.directories() - OPTIONAL_HEADER) as u16;
    pe.fh.size_of_optional_header = fixed_header - 1;
    assert!(
        !pe.can_relocate(&raw),
        "directory count outside declared header"
    );
    pe.opt.number_of_rva_and_sizes = RELOC_DIRECTORY_COUNT;
    pe.fh.size_of_optional_header = fixed_header;
    assert!(!pe.can_relocate(&raw), "directory outside declared header");
}

#[test]
fn explicit_rebase_keeps_valid_fixups_after_unsupported_or_unreadable_targets() {
    let highlow = IMAGE_REL_BASED_HIGHLOW << FIXUP_TYPE_SHIFT;
    for invalid in [RESERVED_FIXUP, highlow | LAST_PAGE_OFFSET] {
        let (image, mut raw) = pe32_relocations();
        put_fixups(&mut raw, SECTION_RVA, [invalid, highlow | FIXUP_OFFSET]);
        assert!(!image.can_relocate(&raw));
        let mut mock = Mock::new();
        image.apply_relocations(&raw, &mut mock, REBASED32);
        let addr = (REBASED32 + FIXUP_RVA) as u64;
        assert_eq!(mock.writes, [addr]);
        assert_eq!(
            u32::from_le_bytes(mock.read(addr)),
            REBASED32 + REFERENCED_RVA
        );
    }
}

#[test]
fn pe32_relocation_block_cannot_escape_directory_or_overflow_rva() {
    let (mut pe, mut raw) = pe32_relocations();
    pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = RELOC_HEADER_SIZE as u32;
    let mut mock = Mock::new();
    pe.apply_relocations(&raw, &mut mock, REBASED32);
    assert!(mock.writes.is_empty(), "entries beyond directory");
    pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = RELOC_BLOCK_SIZE as u32;
    put_dwords(&mut raw, section_offset(SECTION_RVA), [u32::MAX]);
    pe.apply_relocations(&raw, &mut mock, REBASED32);
    assert!(mock.writes.is_empty(), "overflowing target RVA");
}

#[test]
fn pe64_optional_header_reads_heap_commit_loader_flags_and_directory_count() {
    const HEAP_COMMIT: u64 = 0x0000_0001_2345_6000;
    const LOADER_FLAGS: u32 = 0x1234;
    let (_, mut raw) = pe64_imports(ImportTable::InPlace);
    let count = Format::Pe64.directories() - size_of::<u32>();
    let flags = count - size_of::<u32>();
    put(
        &mut raw,
        flags - size_of::<u64>(),
        &HEAP_COMMIT.to_le_bytes(),
    );
    put_dwords(&mut raw, flags, [LOADER_FLAGS, RELOC_DIRECTORY_COUNT]);
    let pe = PE64::parse("headers.exe", &raw).expect("valid PE fixture");
    assert_eq!(pe.opt.size_of_heap_commit, HEAP_COMMIT);
    assert_eq!(pe.opt.loader_flags, LOADER_FLAGS);
    assert_eq!(pe.opt.number_of_rva_and_sizes, RELOC_DIRECTORY_COUNT);
}

#[test]
fn pe64_relocations_follow_image_layout_and_directory_bounds() {
    const HEADER_TARGET: u32 = HEADERS_SIZE as u32 - size_of::<u64>() as u32;
    let original = HIGH_LOAD_BASE64 + REFERENCED_RVA as u64;
    for pointer_delta in [0, 1] {
        let mut raw =
            Format::Pe64.image(b".reloc", IMAGE_DIRECTORY_ENTRY_BASERELOC, RELOC_BLOCK_SIZE);
        put_fixups(
            &mut raw,
            0,
            [
                (IMAGE_REL_BASED_DIR64 << FIXUP_TYPE_SHIFT) | HEADER_TARGET as u16,
                0,
            ],
        );
        put(&mut raw, HEADER_TARGET as usize, &original.to_le_bytes());
        let mut pe = PE64::parse("reloc.exe", &raw).expect("valid PE fixture");
        pe.sect_hdr[0].pointer_to_raw_data += pointer_delta;
        let base = pe.opt.image_base + REBASE_DELTA64;
        let mut mock = Mock::new();
        assert!(pe.can_relocate(&raw));
        pe.apply_relocations(&raw, &mut mock, base);
        assert_eq!(
            u64::from_le_bytes(mock.read(base + HEADER_TARGET as u64)),
            original + REBASE_DELTA64
        );
        pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = RELOC_HEADER_SIZE as u32;
        assert!(!pe.can_relocate(&raw));
        mock.writes.clear();
        pe.apply_relocations(&raw, &mut mock, base);
        assert!(mock.writes.is_empty());
        pe.opt.data_directory[IMAGE_DIRECTORY_ENTRY_BASERELOC].size = RELOC_BLOCK_SIZE as u32;
        put_dwords(&mut raw, section_offset(SECTION_RVA), [u32::MAX]);
        pe.apply_relocations(&raw, &mut mock, base);
        assert!(mock.writes.is_empty());
    }
}
