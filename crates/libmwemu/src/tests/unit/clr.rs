use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
use std::rc::Rc;

use goblin::pe::characteristic::IMAGE_FILE_DLL;
use goblin::pe::header::{
    DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{
    MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
    SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64,
};
use goblin::pe::section_table::{IMAGE_SCN_CNT_INITIALIZED_DATA, IMAGE_SCN_MEM_READ};
use rs_header::pe::IMAGE_FILE_MACHINE_I386;
use rs_header::pe::shared::IMAGE_DIRECTORY_ENTRY_DOTNET_HDR;
use tempfile::{NamedTempFile, tempdir};

use crate::ApiMode;
use crate::arch::Arch;
use crate::clr::{is_il_library, portable_module, run_entry, supports_clr64};
use crate::emu::{Emu, PeTarget};
use crate::hooks::ClrAssemblyEvent;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::tests::helpers::{
    LOADER32, LOADER64, call_winapi_export as call, invoke_winapi_export, prepare_winapi,
    register_single_export,
};
use crate::winapi::environment_store::Environment;
use crate::winapi::registry_store::{self, REG_DWORD, REG_SZ, Value as RegistryValue};
use crate::windows::constants::errors::ERROR_INVALID_WINDOW_HANDLE;
use crate::windows::constants::memory::LIBS64_MIN;

const NT_HEADER: usize = 0x80;
const CLI: usize = 0x200;
const CLI_SIZE: usize = 72;
const CLI_FLAGS: usize = CLI + 16;
const CLI_ENTRY: usize = CLI + 20;
const COFF_CHARACTERISTICS: usize =
    NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER - size_of::<u16>();
const IL_ONLY: u32 = 1;
const REQUIRES_32BIT: u32 = 2;
const NATIVE_ENTRY_POINT: u32 = 0x10;
const PREFERS_32BIT: u32 = 0x0002_0000;
const METADATA: usize = 0x300;
const TABLES: usize = 0x80;
const STRINGS: usize = 0x680;
const BLOBS: usize = 0xf00;
const METHOD: usize = 0x1700;
const INIT: usize = METHOD + 64;
const GET: usize = INIT + 64;
const METHOD_TOKEN: u32 = 0x0600_0001;
const IMAGE_SIZE: usize = 0x2000;
const FAT_HEADER: usize = 12;
const LDC_I4_S: u8 = 0x1f;
const RET: u8 = 0x2a;

#[test]
fn shared_runtime_registration_is_guest_local_and_architecture_specific() {
    let dir = tempdir().unwrap();
    let runtime = dir.path().join("C/runtime");
    fs::create_dir_all(runtime.join("host/fxr")).unwrap();
    for (arch, label) in [
        (Arch::X86, "x86"),
        (Arch::X86_64, "x64"),
        (Arch::Aarch64, "arm64"),
    ] {
        let mut emu = Emu::new(arch);
        emu.init_file_system(Some(dir.path())).unwrap();
        let key = format!(r"HKEY_LOCAL_MACHINE\SOFTWARE\dotnet\Setup\InstalledVersions\{label}");
        assert!(emu.register_dotnet_runtime("runtime").is_err());
        assert!(emu.register_dotnet_runtime(r"C:\missing").is_err());
        assert!(!emu.registry.key_exists(&key));
        fs::create_dir_all(runtime.join("shared")).unwrap();
        emu.register_dotnet_runtime(r"C:\runtime").unwrap();
        assert!(emu.register_dotnet_runtime(r"C:\missing").is_err());
        let installed = emu.registry.get_value(&key, "InstallLocation").unwrap();
        assert_eq!(installed.kind, REG_SZ);
        assert_eq!(installed.data, registry_store::sz(r"C:\runtime").data);
        assert!(!Emu::new(arch).registry.key_exists(&key));
        for other in ["x86", "x64", "arm64"] {
            if other != label {
                assert!(!emu.registry.key_exists(&format!(
                    r"HKEY_LOCAL_MACHINE\SOFTWARE\dotnet\Setup\InstalledVersions\{other}"
                )));
            }
        }
    }
}

fn word(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn dword(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[derive(Clone, Copy)]
enum StaticFields {
    Library,
    None,
    OnProgram,
    OnUnusedType,
}

fn metadata(data: &mut [u8], fields: StaticFields) {
    data.fill(0);
    data[..4].copy_from_slice(b"BSJB");
    dword(data, 12, 4);
    data[16..20].copy_from_slice(b"v4\0\0");
    word(data, 22, 3);
    let mut cursor = 24;
    let strings = b"\0Main\0<Module>\0Program\0.cctor\0Value\0Other\0Companion\0";
    // Signatures for static int(), static void() and a field of type int.
    let blobs = b"\0\x03\x00\x00\x08\x03\x00\x00\x01\x02\x06\x08";
    for (offset, length, name) in [
        (TABLES, STRINGS - TABLES, "#~"),
        (STRINGS, strings.len(), "#Strings"),
        (BLOBS, blobs.len(), "#Blob"),
    ] {
        dword(data, cursor, offset as u32);
        dword(data, cursor + 4, length as u32);
        cursor += 8;
        data[cursor..cursor + name.len()].copy_from_slice(name.as_bytes());
        cursor += (name.len() + 1).next_multiple_of(4);
    }
    data[STRINGS..STRINGS + strings.len()].copy_from_slice(strings);
    data[BLOBS..BLOBS + blobs.len()].copy_from_slice(blobs);
    let tables = &mut data[TABLES..STRINGS];
    const MODULE_ROW: usize = 10;
    const TYPE_ROW: usize = 14;
    const FIELD_ROW: usize = 6;
    const METHOD_ROW: usize = 14;
    const STATIC: u16 = 0x10;
    const PUBLIC: u16 = 6;
    let mut types = vec![("<Module>", 1), ("Program", 1)];
    let mut methods = vec![(METHOD, "Main", 1)];
    let has_field = !matches!(fields, StaticFields::None | StaticFields::Library);
    if matches!(fields, StaticFields::OnUnusedType) {
        types.push(("Other", 2));
    }
    let mut counts = vec![1, types.len()];
    tables[4] = 2;
    tables[8] = (1 << 0) | (1 << 2) | (1 << 6);
    if has_field {
        counts.push(1);
        tables[8] |= 1 << 4;
        methods.extend([(INIT, ".cctor", 5), (GET, "Value", 1)]);
    }
    counts.push(methods.len());
    if matches!(fields, StaticFields::Library) {
        tables[12] |= 1; // Assembly
        counts.push(1);
    }
    let mut row = 24;
    for count in counts {
        dword(tables, row, count as u32);
        row += size_of::<u32>();
    }
    row += MODULE_ROW;
    let name = |s: &str| {
        strings
            .windows(s.len())
            .position(|v| v == s.as_bytes())
            .unwrap() as u16
    };
    for (ty, first_method) in types {
        if ty == "Program" {
            dword(tables, row, 1);
        } // public type
        word(tables, row + 4, name(ty));
        word(tables, row + 10, 1);
        word(tables, row + 12, first_method);
        row += TYPE_ROW;
    }
    if has_field {
        word(tables, row, STATIC);
        word(tables, row + 2, name("Value"));
        word(tables, row + 4, 9);
        row += FIELD_ROW;
    }
    for (rva, method, signature) in methods {
        dword(tables, row, rva as u32);
        word(tables, row + 6, STATIC | PUBLIC);
        word(tables, row + 8, name(method));
        word(tables, row + 10, signature);
        word(tables, row + 12, 1);
        row += METHOD_ROW;
    }
    if matches!(fields, StaticFields::Library) {
        word(tables, row + 18, name("Companion"));
    }
}

fn tiny(image: &mut [u8], rva: usize, code: &[u8]) {
    assert!(code.len() < 64);
    image[rva] = (code.len() as u8) << 2 | 2;
    image[rva + 1..rva + 1 + code.len()].copy_from_slice(code);
}

fn image(is64: bool, fat: bool, code: &[u8]) -> Vec<u8> {
    let mut image = vec![0; IMAGE_SIZE];
    word(&mut image, 0, DOS_MAGIC);
    dword(&mut image, PE_POINTER_OFFSET as usize, NT_HEADER as u32);
    dword(&mut image, NT_HEADER, PE_MAGIC);
    let optional = NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
    let (magic, table) = if is64 {
        (
            MAGIC_64,
            SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64,
        )
    } else {
        (
            MAGIC_32,
            SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32,
        )
    };
    word(&mut image, optional - 4, (table + 16 * 8) as u16);
    word(&mut image, optional, magic);
    dword(&mut image, optional + 56, IMAGE_SIZE as u32);
    dword(&mut image, optional + table - 4, 16);
    let dir = optional + table + IMAGE_DIRECTORY_ENTRY_DOTNET_HDR * 8;
    dword(&mut image, dir, CLI as u32);
    dword(&mut image, dir + 4, CLI_SIZE as u32);
    dword(&mut image, CLI, CLI_SIZE as u32);
    dword(&mut image, CLI + 8, METADATA as u32);
    dword(&mut image, CLI + 12, (METHOD - METADATA) as u32);
    dword(&mut image, CLI_FLAGS, IL_ONLY);
    dword(&mut image, CLI_ENTRY, METHOD_TOKEN);
    metadata(&mut image[METADATA..METHOD], StaticFields::None);
    if fat {
        word(&mut image, METHOD, 0x3003);
        word(&mut image, METHOD + 2, 2);
        dword(&mut image, METHOD + 4, code.len() as u32);
        let body = METHOD + FAT_HEADER;
        image[body..body + code.len()].copy_from_slice(code);
    } else {
        tiny(&mut image, METHOD, code);
    }
    image
}

fn prepare_clr(is64: bool) -> (Emu, u64) {
    let (mut emu, data) = prepare_winapi(is64);
    let base = data + PAGE_SIZE;
    emu.maps
        .create_map(
            "managed_image",
            base,
            (2 * IMAGE_SIZE) as u64 + PAGE_SIZE,
            Permission::READ_WRITE,
        )
        .unwrap();
    (emu, base)
}

fn enter(is64: bool, image: &[u8]) -> Emu {
    enter_with_args(is64, image, "")
}

fn enter_with_args(is64: bool, image: &[u8], arguments: &str) -> Emu {
    let (mut emu, base) = prepare_clr(is64);
    emu.base = base;
    emu.cfg.arguments = arguments.to_string();
    assert!(emu.maps.write_bytes(base, image));
    emu.set_api_mode(ApiMode::Strict);
    invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
    emu
}

#[test]
fn managed_library_attach_leaves_initialization_to_the_runtime() {
    for is64 in [false, true] {
        let (mut emu, base) = prepare_clr(is64);
        let mut dll = image(is64, false, &[RET]);
        dword(&mut dll, CLI_ENTRY, 0);
        word(
            &mut dll,
            NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER - 2,
            IMAGE_FILE_DLL,
        );
        assert!(emu.maps.write_bytes(base, &dll));
        for reason in [1, 0] {
            assert_eq!(
                call(&mut emu, "mscoree.dll", "_CorDllMain", &[base, reason, 0]),
                1
            );
            assert!(!emu.process_terminated);
        }
        dword(&mut dll, CLI_ENTRY, METHOD_TOKEN);
        assert!(emu.maps.write_bytes(base, &dll));
        assert!(!is_il_library(&emu, base));
    }
}

#[test]
fn managed_integer_entry_returns_a_guest_exit_code() {
    const ADD: u8 = 0x58;
    const BRFALSE_S: u8 = 0x2c;
    const LDC_I4_0: u8 = 0x16;
    for is64 in [false, true] {
        for fat in [false, true] {
            let code = [
                LDC_I4_0, BRFALSE_S, 2, LDC_I4_0, RET, LDC_I4_S, 40, LDC_I4_S, 2, ADD, RET,
            ];
            let emu = enter(is64, &image(is64, fat, &code));
            assert!(!emu.api_policy.stopped());
            assert!(emu.process_terminated);
            assert_eq!(emu.current_thread().exit_value, Some(42));
        }
    }
}

#[test]
fn unsupported_or_malformed_managed_entries_keep_the_strict_stop() {
    let valid = image(false, true, &[LDC_I4_S, 42, RET]);
    for (offset, value) in [
        (CLI + 12, u32::MAX),
        (CLI_ENTRY, METHOD_TOKEN + 1),
        (METADATA + 24, u32::MAX),
        (METADATA + TABLES + 32, u32::MAX),
        (METHOD + 4, IMAGE_SIZE as u32),
        (METHOD + 8, 0x1100_0001),
    ] {
        let mut bytes = valid.clone();
        dword(&mut bytes, offset, value);
        let emu = enter(false, &bytes);
        assert!(emu.api_policy.stopped(), "field {offset:#x}");
        assert!(!emu.process_terminated);
    }
    const CALL: u8 = 0x28;
    const BR_S: u8 = 0x2b;
    for code in [
        &[CALL, 0, 0, 0, 0, RET][..],
        &[RET],
        &[LDC_I4_S],
        &[BR_S, 1, LDC_I4_S, 42, RET],
        &[BR_S, 0xfe],
    ] {
        let emu = enter(false, &image(false, false, code));
        assert!(emu.api_policy.stopped(), "{code:x?}");
        assert!(!emu.process_terminated);
    }
}

#[test]
fn pe64_without_a_native_entry_enters_the_clr_on_run() {
    let (mut emu, base) = prepare_clr(true);
    emu.base = base;
    let bytes = image(true, false, &[LDC_I4_S, 42, RET]);
    assert!(emu.maps.write_bytes(base, &bytes));
    emu.maps
        .create_map(
            "mscoree.text",
            LIBS64_MIN,
            PAGE_SIZE,
            Permission::READ_EXECUTE,
        )
        .unwrap();
    register_single_export(&mut emu, "mscoree.dll", LIBS64_MIN, "_CorExeMain");
    emu.set_api_mode(ApiMode::Strict);
    emu.cfg.max_instructions = Some(8);
    emu.install_managed_entry64().unwrap();
    assert!(!emu.process_terminated);
    assert_eq!(emu.current_thread().windows_start_address, Some(emu.pc()));
    emu.run(None).unwrap();
    assert!(emu.process_terminated);
    assert_eq!(emu.current_thread().exit_value, Some(42));
}

#[test]
fn managed_static_initializer_and_calls_share_fields_and_a_step_budget() {
    const FIELD: u32 = 0x0400_0001;
    const STSFLD: u8 = 0x80;
    const LDSFLD: u8 = 0x7e;
    const CALL: u8 = 0x28;
    const ADD: u8 = 0x58;
    let token = |opcode, value: u32| {
        let [a, b, c, d] = value.to_le_bytes();
        [opcode, a, b, c, d]
    };
    let get_value = token(CALL, METHOD_TOKEN + 2);
    let code = [get_value.as_slice(), &get_value, &[ADD, RET]].concat();
    let mut bytes = image(false, false, &code);
    metadata(&mut bytes[METADATA..METHOD], StaticFields::OnProgram);
    let initializer = [&[LDC_I4_S, 21][..], &token(STSFLD, FIELD), &[RET]].concat();
    tiny(&mut bytes, INIT, &initializer);
    tiny(
        &mut bytes,
        GET,
        &[token(LDSFLD, FIELD).as_slice(), &[RET]].concat(),
    );
    assert_eq!(enter(false, &bytes).current_thread().exit_value, Some(42));
    tiny(&mut bytes, GET, &[get_value.as_slice(), &[RET]].concat());
    assert!(enter(false, &bytes).api_policy.stopped());

    // An unsupported initializer on an unrelated type must never run.
    metadata(&mut bytes[METADATA..METHOD], StaticFields::OnUnusedType);
    tiny(&mut bytes, INIT, &[0xff]);
    tiny(&mut bytes, METHOD, &[LDC_I4_S, 42, RET]);
    assert_eq!(enter(false, &bytes).current_thread().exit_value, Some(42));
}

// A static int Main(string[]) with one Int32 local.
fn framed(is64: bool, code: &[u8]) -> Vec<u8> {
    let mut bytes = image(is64, true, code);
    let tables = METADATA + TABLES;
    let blobs = METADATA + BLOBS;
    // Insert the StandAloneSig row count before the Module table.
    let rows = tables + 36;
    let method = rows + 10 + 2 * 14;
    bytes.copy_within(rows..method + 14, rows + 4);
    bytes[tables + 10] = 2;
    dword(&mut bytes, rows, 1);
    word(&mut bytes, method + 4 + 10, 12);
    word(&mut bytes, method + 4 + 14, 18);
    bytes[blobs + 12..blobs + 22].copy_from_slice(&[
        5, 0, 1, 8, 0x1d, 0x0e, // int(string[])
        3, 7, 1, 8, // local int32
    ]);
    dword(&mut bytes, METADATA + 60, 22);
    word(&mut bytes, METHOD, 0x3013);
    dword(&mut bytes, METHOD + 8, 0x1100_0001);
    bytes
}

#[test]
fn managed_entry_uses_argv_and_initialized_locals() {
    const LDARG_0: u8 = 2;
    const LDLEN: u8 = 0x8e;
    const LDLOC_0: u8 = 6;
    const STLOC_S: u8 = 0x13;
    const ADD: u8 = 0x58;
    let code = [
        LDARG_0, LDLEN, LDLOC_0, ADD, LDC_I4_S, 42, ADD, STLOC_S, 0, LDLOC_0, RET,
    ];
    for is64 in [false, true] {
        let bytes = framed(is64, &code);
        assert_eq!(enter(is64, &bytes).current_thread().exit_value, Some(42));
        let emu = enter_with_args(is64, &bytes, r#""a b" c"#);
        assert_eq!(emu.current_thread().exit_value, Some(44));
        let mut uninitialized = bytes.clone();
        word(&mut uninitialized, METHOD, 0x3003);
        assert!(enter(is64, &uninitialized).api_policy.stopped());
        for (offset, bad) in [
            (METADATA + BLOBS + 19, 6),   // field signature
            (METADATA + BLOBS + 20, 2),   // truncated local
            (METHOD + FAT_HEADER + 8, 1), // stloc.s outside the frame
        ] {
            let mut malformed = bytes.clone();
            malformed[offset] = bad;
            assert!(enter(is64, &malformed).api_policy.stopped());
        }
    }
}

#[test]
fn managed_leave_skips_catch_without_suppressing_a_throw() {
    const LEAVE_S: u8 = 0xde;
    const POP: u8 = 0x26;
    const THROW: u8 = 0x7a;
    const OBJECT: u32 = 0x0100_000e; // System.Object in the IO fixture's TypeRef table
    let code = [0x00, 0x00, LEAVE_S, 3, POP, LEAVE_S, 0, LDC_I4_S, 42, RET];
    let section = (METHOD + FAT_HEADER + code.len()).next_multiple_of(4);
    let mut bytes = io_main(false, &code);
    word(&mut bytes, METHOD, 0x301b);
    bytes[section..section + 12].copy_from_slice(&[1, 16, 0, 0, 0, 0, 0, 0, 4, 4, 0, 3]);
    dword(&mut bytes, section + 12, OBJECT);
    assert_eq!(enter(false, &bytes).current_thread().exit_value, Some(42));
    dword(&mut bytes, section + 12, 0);
    assert!(enter(false, &bytes).api_policy.stopped());
    dword(&mut bytes, section + 12, OBJECT);
    bytes[METHOD + FAT_HEADER..][..2].copy_from_slice(&[0x14, THROW]);
    assert!(enter(false, &bytes).api_policy.stopped());
}

#[test]
fn leave_runs_nested_finally_blocks_from_inside_out() {
    const LDLOC_0: u8 = 6;
    const STLOC_0: u8 = 10;
    const LEAVE_S: u8 = 0xde;
    const ENDFINALLY: u8 = 0xdc;
    const ADD: u8 = 0x58;
    const MUL: u8 = 0x5a;
    const FINALLY: u32 = 2;
    let code = [
        0x17, STLOC_0, LEAVE_S, 10, // leave both regions with local = 1
        LDLOC_0, 0x18, ADD, STLOC_0, ENDFINALLY, // inner adds 2
        LDLOC_0, 0x19, MUL, STLOC_0, ENDFINALLY, // outer multiplies by 3
        LDLOC_0, RET,
    ];
    let section = (METHOD + FAT_HEADER + code.len()).next_multiple_of(4);
    let mut bytes = framed(false, &code);
    word(&mut bytes, METHOD, 0x301b);
    dword(&mut bytes, section, 0x3441);
    let clauses = [[FINALLY, 0, 4, 4, 5, 0], [FINALLY, 0, 9, 9, 5, 0]];
    for (i, value) in clauses.into_iter().flatten().enumerate() {
        dword(&mut bytes, section + (i + 1) * size_of::<u32>(), value);
    }
    assert_eq!(enter(false, &bytes).current_thread().exit_value, Some(9));
    // Partially overlapping regions cannot be unwound in a defined order.
    let outer_start = section + size_of_val(&clauses[0]) + 2 * size_of::<u32>();
    dword(&mut bytes, outer_start, 2);
    assert!(enter(false, &bytes).api_policy.stopped());
}

#[test]
fn leave_runs_finally_and_resumes_with_an_empty_stack() {
    const LDLOC_0: u8 = 6;
    const STLOC_0: u8 = 10;
    const LEAVE_S: u8 = 0xde;
    const ENDFINALLY: u8 = 0xdc;
    const ADD: u8 = 0x58;
    let code = [
        LDC_I4_S, 40, STLOC_0, 0x17, LEAVE_S, 6, LDLOC_0, LDC_I4_S, 2, ADD, STLOC_0, ENDFINALLY,
        LDLOC_0, RET,
    ];
    let section = (METHOD + FAT_HEADER + code.len()).next_multiple_of(4);
    for fat in [false, true] {
        let mut bytes = framed(false, &code);
        word(&mut bytes, METHOD, 0x301b);
        if fat {
            dword(&mut bytes, section, 0x1c41);
            for (i, value) in [2, 0, 6, 6, 6, 0].into_iter().enumerate() {
                dword(&mut bytes, section + 4 + i * 4, value);
            }
        } else {
            bytes[section..section + 16]
                .copy_from_slice(&[1, 16, 0, 0, 2, 0, 0, 0, 6, 6, 0, 6, 0, 0, 0, 0]);
        }
        assert_eq!(enter(false, &bytes).current_thread().exit_value, Some(42));
        for (offset, bad) in [
            (section + 1, 0),
            (section + 4, 0),                // invalid size or catch clause
            (METHOD + FAT_HEADER + 4, 0x2b), // branch bypasses finally
            (METHOD + FAT_HEADER + 5, 1),    // leave into handler
            (METHOD + FAT_HEADER + 11, 0),   // missing endfinally
        ] {
            let mut malformed = bytes.clone();
            malformed[offset] = bad;
            let emu = enter(false, &malformed);
            assert!(emu.api_policy.stopped());
            assert!(!emu.process_terminated);
        }
    }
}

#[test]
fn managed_console_imports_require_matching_mappings_and_signatures() {
    const CALL: u8 = 0x28;
    const ADD: u8 = 0x58;
    let code = [
        CALL, 1, 0, 0, 10, // Console.IsOutputRedirected
        CALL, 2, 0, 0, 6, // GetConsoleWindow
        0x16, CALL, 3, 0, 0, 6, // ShowWindow(window, SW_HIDE)
        ADD, LDC_I4_S, 42, ADD, RET,
    ];
    let mut image = image(false, false, &code);
    let data = &mut image[METADATA..METHOD];
    let strings = b"\0<Module>\0Main\0Program\0Console\0System\0get_IsOutputRedirected\0mscorlib\0kernel32.dll\0user32.dll\0GetConsoleWindow\0ShowWindow\0";
    let name = |s: &str| {
        strings
            .windows(s.len() + 1)
            .position(|v| v.starts_with(s.as_bytes()) && v[s.len()] == 0)
            .unwrap() as u16
    };
    data[STRINGS..STRINGS + strings.len()].copy_from_slice(strings);
    dword(data, 40, strings.len() as u32);
    let signatures = [
        0, 3, 0, 0, 8, 3, 0, 0, 2, 3, 0, 0, 0x18, 5, 0, 2, 2, 0x18, 8,
    ];
    data[BLOBS..BLOBS + signatures.len()].copy_from_slice(&signatures);
    dword(data, 60, signatures.len() as u32);

    let tables = &mut data[TABLES..STRINGS];
    tables.fill(0);
    tables[4] = 2;
    let mut pos = 24;
    for (table, count) in [
        (0, 1),
        (1, 1),
        (2, 2),
        (6, 3),
        (10, 1),
        (26, 2),
        (28, 2),
        (35, 1),
    ] {
        tables[8 + table / 8] |= 1 << (table % 8);
        dword(tables, pos, count);
        pos += 4;
    }
    pos += 10;
    word(tables, pos, 6); // AssemblyRef 1
    word(tables, pos + 2, name("Console"));
    word(tables, pos + 4, name("System"));
    pos += 6;
    for ty in ["<Module>", "Program"] {
        word(tables, pos + 4, name(ty));
        word(tables, pos + 10, 1);
        word(tables, pos + 12, 1);
        pos += 14;
    }
    dword(tables, pos, METHOD as u32);
    for (method, sig, flags, implementation) in [
        ("Main", 1, 0x16, 0),
        ("GetConsoleWindow", 9, 0x2011, 0x80),
        ("ShowWindow", 13, 0x2011, 0x80),
    ] {
        word(tables, pos + 4, implementation);
        word(tables, pos + 6, flags);
        word(tables, pos + 8, name(method));
        word(tables, pos + 10, sig);
        word(tables, pos + 12, 1);
        pos += 14;
    }
    word(tables, pos, 9); // TypeRef 1
    word(tables, pos + 2, name("get_IsOutputRedirected"));
    word(tables, pos + 4, 5);
    pos += 6;
    word(tables, pos, name("kernel32.dll"));
    word(tables, pos + 2, name("user32.dll"));
    pos += 4;
    let mapping = METADATA + TABLES + pos;
    for (method, forwarded, module) in [("GetConsoleWindow", 5, 1), ("ShowWindow", 7, 2)] {
        word(tables, pos, 0x100);
        word(tables, pos + 2, forwarded);
        word(tables, pos + 4, name(method));
        word(tables, pos + 6, module);
        pos += 8;
    }
    word(tables, pos + 14, name("mscorlib"));
    let emu = enter(false, &image);
    assert_eq!(emu.current_thread().exit_value, Some(42));
    assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    for (at, bad) in [
        (mapping + 6, 2),
        (mapping + 2, 6),
        (mapping + 9, 2),
        (METADATA + BLOBS + 18, 9),
    ] {
        let mut bytes = image.clone();
        bytes[at] = bad;
        let emu = enter(false, &bytes);
        assert!(emu.api_policy.stopped());
        assert!(!emu.process_terminated);
    }
}

// Main(string[]) opens the first argument. The remaining IL operates on the
// resulting FileStream, with locals for the stream, two arrays and a reader.
fn io_program(is64: bool, operations: &[u8]) -> Vec<u8> {
    let mut code = vec![2, 0x16, 0x9a, 0x28, 1, 0, 0, 10];
    code.extend_from_slice(operations);
    io_main(is64, &code)
}

fn io_main(is64: bool, code: &[u8]) -> Vec<u8> {
    io_image(is64, code, "sample")
}

fn io_image(is64: bool, code: &[u8], resource: &'static str) -> Vec<u8> {
    io_image_with_reference(is64, code, resource, &[])
}

fn io_image_with_reference(
    is64: bool,
    code: &[u8],
    resource: &'static str,
    key_token: &[u8],
) -> Vec<u8> {
    let mut image = image(is64, true, code);
    word(&mut image, METHOD, 0x3013);
    word(&mut image, METHOD + 2, 5);
    dword(&mut image, METHOD + 8, 0x1100_0001);
    let data = &mut image[METADATA..METHOD];
    let mut strings = vec![0];
    let mut names = BTreeMap::new();
    let mut name = |s: &'static str| {
        *names.entry(s).or_insert_with(|| {
            let start = strings.len() as u16;
            strings.extend_from_slice(s.as_bytes());
            strings.push(0);
            start
        })
    };
    let mut blobs = vec![0];
    let mut signatures = BTreeMap::new();
    let mut signature = |s: &[u8]| {
        *signatures.entry(s.to_vec()).or_insert_with(|| {
            let start = blobs.len() as u16;
            blobs.push(s.len() as u8);
            blobs.extend_from_slice(s);
            start
        })
    };
    const TYPES: &[(&str, &str)] = &[
        ("System.IO", "File"),
        ("System.IO", "FileStream"),
        ("System.IO", "Stream"),
        ("System.IO", "BinaryReader"),
        ("System", "Byte"),
        ("System", "IDisposable"),
        ("System", "Array"),
        ("System.Collections.Generic", "IEnumerable`1"),
        ("System.Linq", "Enumerable"),
        ("System.IO", "SeekOrigin"),
        ("System.IO", "Path"),
        ("System", "String"),
        ("System", "Guid"),
        ("System", "Object"),
        ("System.IO", "Directory"),
        ("System.IO", "DirectoryInfo"),
        ("System.IO", "FileSystemInfo"),
        ("System.Diagnostics", "Stopwatch"),
        ("System", "DateTime"),
        ("System.Diagnostics", "ProcessStartInfo"),
        ("System.Diagnostics", "Process"),
        ("System", "AppDomain"),
        ("System", "EventHandler"),
        ("System", "EventArgs"),
        ("System", "Func`2"),
        ("System", "Console"),
        ("System.Reflection", "Assembly"),
        ("System.IO", "MemoryStream"),
        ("System", "IntPtr"),
        ("System.Text", "Encoding"),
        ("System", "RuntimeFieldHandle"),
        ("System.Runtime.CompilerServices", "RuntimeHelpers"),
        ("", "Program"),
        ("System.Threading", "Interlocked"),
        ("System", "ResolveEventArgs"),
        ("System", "ResolveEventHandler"),
        ("System", "Int32"),
        ("System", "Nullable`1"),
        ("System.IO.Compression", "DeflateStream"),
        ("System.IO.Compression", "CompressionMode"),
        ("System.Resources", "ResourceManager"),
        ("System.Reflection", "MethodBase"),
        ("System.Reflection", "MethodInfo"),
        ("System.Reflection", "ParameterInfo"),
        ("System.Text.RegularExpressions", "Regex"),
        ("System.Text.RegularExpressions", "RegexOptions"),
        ("System.Text.RegularExpressions", "Match"),
        ("System.Text.RegularExpressions", "Group"),
        ("System.Text.RegularExpressions", "GroupCollection"),
        ("System.Text.RegularExpressions", "Capture"),
        ("Microsoft.Win32", "Registry"),
        ("Microsoft.Win32", "RegistryKey"),
        ("System", "Char"),
        ("System", "Type"),
        ("System", "RuntimeTypeHandle"),
        (ZIP_NAMESPACE, "InflaterInputStream"),
    ];
    const METHODS: &[(u16, &str, &[u8])] = &[
        (1, "OpenRead", &[0, 1, 18, 9, 14]),
        (4, ".ctor", &[32, 1, 1, 18, 13]),
        (4, "get_BaseStream", &[32, 0, 18, 13]),
        (3, "Read", &[32, 3, 8, 29, 5, 8, 8]),
        (3, "ReadByte", &[32, 0, 8]),
        (6, "Dispose", &[32, 0, 1]),
        (4, "ReadInt32", &[32, 0, 8]),
        (3, "get_Position", &[32, 0, 10]),
        (3, "get_Length", &[32, 0, 10]),
        (7, "Copy", &[0, 3, 1, 18, 29, 18, 29, 8]),
        (7, "Copy", &[0, 5, 1, 18, 29, 8, 18, 29, 8, 8]),
        (
            9,
            "SequenceEqual",
            &[
                0x10, 1, 2, 2, 0x15, 0x12, 33, 1, 0x1e, 0, 0x15, 0x12, 33, 1, 0x1e, 0,
            ],
        ),
        (3, "Seek", &[0x20, 2, 10, 10, 0x11, 41]),
        (11, "GetTempPath", &[0, 0, 14]),
        (12, "op_Equality", &[0, 2, 2, 14, 14]),
        (11, "GetTempPath", &[0, 0, 8]), // wrong return type
        (13, "NewGuid", &[0, 0, 0x11, 53]),
        (14, "ToString", &[0x20, 0, 14]),
        (11, "Combine", &[0, 2, 14, 14, 14]),
        (13, "NewGuid", &[0, 0, 0x11, 57]), // wrong result type
        (15, "Exists", &[0, 1, 2, 14]),
        (15, "CreateDirectory", &[0, 1, 18, 65, 14]),
        (15, "CreateDirectory", &[0, 1, 18, 9, 14]), // incorrect type
        (17, "get_FullName", &[32, 0, 14]),
        (4, "ReadBytes", &[32, 1, 29, 5, 8]),
        (1, "WriteAllBytes", &[0, 2, 1, 14, 29, 5]),
        (11, "GetFileNameWithoutExtension", &[0, 1, 14, 14]),
        (12, "Concat", &[0, 3, 14, 14, 14, 14]),
        (4, "ReadString", &[32, 0, 14]),
        (18, ".ctor", &[32, 0, 1]),
        (18, "Start", &[32, 0, 1]),
        (18, "Stop", &[32, 0, 1]),
        (18, "get_ElapsedMilliseconds", &[32, 0, 10]),
        (18, "get_IsRunning", &[32, 0, 2]),
        (11, "GetDirectoryName", &[0, 1, 14, 14]),
        (12, "IsNullOrWhiteSpace", &[0, 1, 2, 14]),
        (19, "get_Now", &[0, 0, 0x11, 77]),
        (19, "op_LessThan", &[0, 2, 2, 0x11, 77, 0x11, 77]),
        (19, "get_Now", &[0, 0, 0x11, 53]), // wrong type
        (20, ".ctor", &[32, 0, 1]),
        (20, "set_FileName", &[32, 1, 1, 14]),
        (20, "set_WorkingDirectory", &[32, 1, 1, 14]),
        (20, "set_Arguments", &[32, 1, 1, 14]),
        (20, "set_UseShellExecute", &[32, 1, 1, 2]),
        (21, "Start", &[0, 1, 18, 85, 18, 81]),
        (21, "WaitForExit", &[32, 0, 1]),
        (12, "Join", &[0, 2, 14, 14, 29, 14]),
        (22, "get_CurrentDomain", &[0, 0, 18, 89]),
        (23, ".ctor", &[32, 2, 1, 28, 24]),
        (22, "add_ProcessExit", &[32, 1, 1, 18, 93]),
        (14, ".ctor", &[32, 0, 1]),
        (0, ".ctor", &[32, 2, 1, 28, 24]), // TypeSpec Func<string,string>
        (
            9,
            "Select",
            &[
                16, 2, 2, 21, 18, 33, 1, 30, 1, 21, 18, 33, 1, 30, 0, 21, 18, 101, 2, 30, 0, 30, 1,
            ],
        ),
        (12, "Join", &[0, 2, 14, 14, 21, 18, 33, 1, 14]),
        (15, "Delete", &[0, 2, 1, 14, 2]),
        (26, "Write", &[0, 1, 1, 14]),
        (26, "WriteLine", &[0, 1, 1, 14]),
        (26, "WriteLine", &[0, 1, 1, 8]),
        (26, "WriteLine", &[0, 1, 1, 2]),
        (26, "WriteLine", &[0, 0, 1]),
        (12, "Concat", &[0, 2, 14, 14, 14]),
        (12, "Concat", &[0, 4, 14, 14, 14, 14, 14]),
        (27, "GetExecutingAssembly", &[0, 0, 18, 109]),
        (27, "GetManifestResourceStream", &[32, 1, 18, 13, 14]),
        (28, ".ctor", &[32, 0, 1]),
        (3, "CopyTo", &[32, 1, 1, 18, 13]),
        (28, "ToArray", &[32, 0, 29, 5]),
        (29, "get_Size", &[0, 0, 8]),
        (30, "get_Unicode", &[0, 0, 18, 121]),
        (30, "GetBytes", &[32, 1, 29, 5, 14]),
        (32, "InitializeArray", &[0, 2, 1, 18, 29, 17, 125]),
        (33, "Main", &[0, 0, 8]),
        (34, "CompareExchange", &[0, 3, 8, 16, 8, 8, 8]),
        (12, "StartsWith", &[32, 1, 2, 14]),
        (12, "get_Length", &[32, 0, 8]),
        (12, "Substring", &[32, 2, 14, 8, 8]),
        (36, ".ctor", &[32, 2, 1, 28, 24]),
        (22, "add_AssemblyResolve", &[32, 1, 1, 18, 0x80, 145]),
        (35, "get_Name", &[32, 0, 14]),
        (27, "Load", &[0, 1, 18, 109, 29, 5]),
        (22, "GetAssemblies", &[32, 0, 29, 18, 109]),
        (15, "GetFiles", &[0, 2, 29, 14, 14, 14]),
        (39, ".ctor", &[32, 2, 1, 18, 13, 17, 0x80, 161]),
        (41, ".ctor", &[32, 2, 1, 14, 18, 109]),
        (41, "GetObject", &[32, 1, 28, 14]),
        (4, "ReadUInt32", &[32, 0, 9]),
        (27, "get_EntryPoint", &[32, 0, 18, 0x80, 173]),
        (42, "GetParameters", &[32, 0, 29, 18, 0x80, 177]),
        (42, "Invoke", &[32, 2, 28, 28, 29, 28]),
        (45, ".ctor", &[32, 2, 1, 14, 17, 0x80, 185]),
        (45, "Match", &[32, 1, 18, 0x80, 189, 14]),
        (48, "get_Success", &[32, 0, 2]),
        (47, "get_Groups", &[32, 0, 18, 0x80, 197]),
        (49, "get_Item", &[32, 1, 18, 0x80, 193, 14]),
        (50, "get_Value", &[32, 0, 14]),
        (51, "CurrentUser", &[6, 18, 0x80, 209]),
        (52, "OpenSubKey", &[32, 2, 18, 0x80, 209, 14, 2]),
        (52, "GetValue", &[32, 1, 28, 14]),
        (27, "GetManifestResourceNames", &[32, 0, 29, 14]),
        (12, "Format", &[0, 2, 14, 14, 28]),
        (12, "Split", &[32, 1, 29, 14, 29, 3]),
        (12, "Equals", &[32, 1, 2, 14]),
        (37, "Parse", &[0, 1, 8, 14]),
        (33, ".ctor", &[32, 0, 1]),
        (33, "Run", &[0, 1, 1, 28]),
        (33, ".ctor", &[32, 1, 1, 8]),
        (33, "Add", &[32, 1, 8, 8]),
        (
            54,
            "GetTypeFromHandle",
            &[0, 1, 18, 0x80, 217, 17, 0x80, 221],
        ),
        // IEnumerable<Guid> Program.Resources(Type)
        (
            33,
            "Resources",
            &[0, 1, 21, 18, 33, 1, 17, 53, 18, 0x80, 217],
        ),
        (3, "Flush", &[32, 0, 1]),
        (22, "SetData", &[32, 2, 1, 14, 28]),
        (22, "GetData", &[32, 1, 28, 14]),
        (4, "ReadInt64", &[32, 0, 10]),
        (3, "set_Position", &[32, 1, 1, 10]),
        (56, ".ctor", &[32, 1, 1, 18, 13]), // InflaterInputStream(Stream)
    ];
    let tables = &mut data[TABLES..STRINGS];
    tables.fill(0);
    tables[4] = 2;
    let mut pos = 24;
    for (id, count) in [
        (0, 1),
        (1, TYPES.len()),
        (2, 2),
        (4, 3),
        (6, 7),
        (10, METHODS.len()),
        (17, 1),
        (27, 2),
        (29, 1),
        (35, 3),
        (40, 1),
        (42, 1),
        (43, 5),
    ] {
        tables[8 + id / 8] |= 1 << (id % 8);
        dword(tables, pos, count as u32);
        pos += 4;
    }
    pos += 10;
    for &(namespace, ty) in TYPES {
        let scope = match namespace {
            "System.Linq" => 10,
            "" | ZIP_NAMESPACE => 14,
            _ => 6,
        };
        word(tables, pos, scope);
        word(tables, pos + 2, name(ty));
        word(tables, pos + 4, name(namespace));
        pos += 6;
    }
    for ty in ["<Module>", "Program"] {
        word(tables, pos + 4, name(ty));
        if ty == "Program" {
            word(tables, pos + 8, 57);
        } // extends Object
        word(tables, pos + 10, 1);
        word(tables, pos + 12, 1);
        pos += 14;
    }
    word(tables, pos, 0x10); // static System.DateTime LastTime
    word(tables, pos + 2, name("LastTime"));
    word(tables, pos + 4, signature(&[6, 0x11, 77]));
    pos += 6;
    word(tables, pos, 0x110); // static int with FieldRVA
    word(tables, pos + 2, name("Data"));
    word(tables, pos + 4, signature(&[6, 8]));
    pos += 6;
    word(tables, pos, 0x10); // static int Shared
    word(tables, pos + 2, name("Shared"));
    word(tables, pos + 4, signature(&[6, 8]));
    pos += 6;
    dword(tables, pos, METHOD as u32);
    word(tables, pos + 6, 0x16);
    word(tables, pos + 8, name("Main"));
    word(tables, pos + 10, signature(&[0, 1, 8, 29, 14]));
    word(tables, pos + 12, 1);
    pos += 14;
    for (rva, flags, method, sig) in [
        (ON_EXIT, 0x16, "OnExit", &[0, 2, 1, 28, 18, 97][..]),
        (CONSTRUCT, 0x1806, ".ctor", &[32, 0, 1]),
        (TRANSFORM, 6, "Transform", &[32, 1, 14, 14]),
        (
            RESOLVE,
            0x16,
            "Resolve",
            &[0, 2, 18, 109, 28, 18, 0x80, 141],
        ),
        (FILL, 0x16, "Fill", &[0, 1, 1, 16, 29, 5]),
        (CAST, 0x16, "Cast", &[0x10, 1, 1, 0x1e, 0, 28]), // static T Cast<T>(object value)
    ] {
        dword(tables, pos, rva as u32);
        word(tables, pos + 6, flags);
        word(tables, pos + 8, name(method));
        word(tables, pos + 10, signature(sig));
        word(tables, pos + 12, 1);
        pos += 14;
    }
    for &(owner, method, sig) in METHODS {
        word(tables, pos, if owner == 0 { 12 } else { (owner << 3) | 1 });
        word(tables, pos + 2, name(method));
        word(tables, pos + 4, signature(sig));
        pos += 6;
    }
    word(
        tables,
        pos,
        signature(&[
            7, 9, 18, 9, 29, 5, 18, 17, 29, 5, 0x11, 53, 18, 13, 18, 113, 18, 89, 29, 28,
        ]),
    );
    pos += 2;
    word(tables, pos, signature(&[21, 18, 101, 2, 14, 14]));
    pos += 2;
    word(tables, pos, signature(&[0x1e, 0])); // TypeSpec for the first method type parameter
    pos += 2;
    dword(tables, pos, STATIC_DATA as u32);
    word(tables, pos + 4, 2);
    pos += 6;
    for assembly in ["mscorlib", "System.Core", "Companion"] {
        if assembly == "Companion" && !key_token.is_empty() {
            word(tables, pos + 12, signature(key_token));
        }
        word(tables, pos + 14, name(assembly));
        pos += 20;
    }
    word(tables, pos + 8, name(resource));
    pos += 12;
    const CAST_METHOD: u16 = 7;
    word(tables, pos + 4, (CAST_METHOD << 1) | 1); // GenericParam owner is a MethodDef
    word(tables, pos + 6, name("T"));
    pos += 8;
    for argument in [5, 8] {
        word(tables, pos, 25); // MemberRef 12
        word(tables, pos + 2, signature(&[0x0a, 1, argument]));
        pos += 4;
    }
    word(tables, pos, 107); // MemberRef 53
    word(tables, pos + 2, signature(&[10, 2, 14, 14]));
    for ty in [14, 29] {
        pos += 4;
        word(tables, pos, CAST_METHOD << 1);
        let argument = if ty == 14 {
            &[10, 1, 14][..]
        } else {
            &[10, 1, 29, 5]
        };
        word(tables, pos + 2, signature(argument));
    }
    assert!(pos + 4 <= tables.len());
    assert!(strings.len() <= BLOBS - STRINGS);
    assert!(blobs.len() <= data.len() - BLOBS);
    data[STRINGS..STRINGS + strings.len()].copy_from_slice(&strings);
    data[BLOBS..BLOBS + blobs.len()].copy_from_slice(&blobs);
    dword(data, 40, strings.len() as u32);
    dword(data, 60, blobs.len() as u32);
    tiny(&mut image, CAST, &[2, 0xa5, 2, 0, 0, 0x1b, RET]); // unbox.any !!0
    tiny(&mut image, ON_EXIT, &[RET]);
    tiny(&mut image, CONSTRUCT, &[2, 0x28, 51, 0, 0, 10, RET]);
    tiny(&mut image, TRANSFORM, &[3, 3, 3, 0x28, 28, 0, 0, 10, RET]);
    image
}

const STATIC_DATA: usize = IMAGE_SIZE - 16;
const RESOURCE: usize = IMAGE_SIZE - 8;

#[test]
fn managed_compare_exchange_reads_and_conditionally_replaces_a_static_integer() {
    const ADDRESS: [u8; 5] = [0x7f, 3, 0, 0, 4];
    const LOAD: [u8; 5] = [0x7e, 3, 0, 0, 4];
    const COMPARE_EXCHANGE: [u8; 5] = [0x28, 73, 0, 0, 10];
    const ADD: u8 = 0x58;
    let code = [
        &ADDRESS[..],
        &[LDC_I4_S, 21, 0x16],
        &COMPARE_EXCHANGE,
        &ADDRESS,
        &[LDC_I4_S, 99, 0x16],
        &COMPARE_EXCHANGE,
        &[ADD],
        &LOAD,
        &[ADD, RET],
    ]
    .concat();
    let emu = enter(false, &io_main(false, &code));
    assert_eq!(emu.current_thread().exit_value, Some(42));
}

#[test]
fn managed_startup_accepts_domain_and_null_object_array_locals() {
    const DOMAIN: [u8; 5] = [0x28, 48, 0, 0, 10];
    const SAVE_DOMAIN: [u8; 2] = [0x13, 7];
    const LOAD_DOMAIN: [u8; 2] = [0x11, 7];
    let code = [
        &DOMAIN[..],
        &SAVE_DOMAIN,
        &LOAD_DOMAIN,
        &[0x2d, 1, 0x26, LDC_I4_S, 42, RET],
    ]
    .concat();
    let emu = enter(true, &io_main(true, &code));
    assert_eq!(emu.current_thread().exit_value, Some(42));
}

#[test]
fn managed_boxing_and_byref_array_stores_preserve_types_and_lifetimes() {
    const BOX_INT: [u8; 5] = [0x8c, 37, 0, 0, 1];
    const UNBOX_INT: [u8; 5] = [0xa5, 37, 0, 0, 1];
    let code = [&[LDC_I4_S, 42][..], &BOX_INT, &UNBOX_INT, &[RET]].concat();
    assert_eq!(
        enter(true, &io_main(true, &code))
            .current_thread()
            .exit_value,
        Some(42)
    );
    let mut invalid = code.clone();
    invalid[3] = 5; // System.Byte
    assert!(enter(true, &io_main(true, &invalid)).api_policy.stopped());

    let code = [
        0x12, 1, 0x28, 6, 0, 0, 6, // Fill(out local1)
        7, 0x8e, 0x69, RET, // local1.Length
    ];
    let mut image = io_main(false, &code);
    let fill = [2, LDC_I4_S, 42, 0x8d, 5, 0, 0, 1, 0x51, RET];
    tiny(&mut image, FILL, &fill);
    assert_eq!(enter(false, &image).current_thread().exit_value, Some(42));
    image[METHOD + FAT_HEADER + 1] = 0; // FileStream, not byte[]
    assert!(enter(false, &image).api_policy.stopped());
}

#[test]
fn managed_file_search_applies_the_guest_pattern_and_excludes_directories() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("source"), []).unwrap();
    let dir = root.path().join("guest/c/work");
    fs::create_dir_all(dir.join("directory.resources")).unwrap();
    fs::write(dir.join("Data.RESOURCES"), []).unwrap();
    fs::write(dir.join("other.txt"), []).unwrap();
    let code = [
        2, 0x16, 0x9a, 2, 0x17, 0x9a, // args[0], args[1]
        0x28, 82, 0, 0, 10, 0x8e, 0x69, RET,
    ];
    for (pattern, expected) in [("*.resources", 1), ("*.dll", 0), ("*", 2)] {
        let args = format!(r"C:\work {pattern}");
        let emu = run_guest_io(false, &code, &args, root.path());
        assert_eq!(emu.current_thread().exit_value, Some(expected));
    }
}

#[test]
fn managed_byte_array_padding_allows_word_reads_but_not_overwrites_or_invalid_indices() {
    const NEWARR_BYTE: [u8; 5] = [0x8d, 5, 0, 0, 1];
    const LDELEMA_BYTE: [u8; 5] = [0x8f, 5, 0, 0, 1];
    const LDIND_U2: u8 = 0x49;
    const LDIND_I4: u8 = 0x4a;
    const STIND_I4: u8 = 0x54;
    const STORE_THEN_READ: &[u8] = &[
        0x25, 0x20, 0xff, 42, 0, 0, STIND_I4, // store 0x2aff, keeping the address
        0x17, 0x58, LDIND_U2, RET, // read two bytes starting one byte later
    ];
    let run = |is64, size, index, tail: &[u8]| {
        let code = [
            &[LDC_I4_S, size][..],
            &NEWARR_BYTE,
            &[LDC_I4_S, index],
            &LDELEMA_BYTE,
            tail,
        ]
        .concat();
        enter(is64, &io_main(is64, &code))
    };
    for is64 in [false, true] {
        assert_eq!(
            run(is64, 5, 1, STORE_THEN_READ).current_thread().exit_value,
            Some(42)
        );
        assert!(run(is64, 4, 1, STORE_THEN_READ).api_policy.stopped());
        assert!(run(is64, 1, 1, STORE_THEN_READ).api_policy.stopped());
        assert_eq!(
            run(is64, 5, 4, &[LDIND_I4, RET])
                .current_thread()
                .exit_value,
            Some(0)
        );
        assert!(run(is64, 5, 5, &[LDIND_I4, RET]).api_policy.stopped());
    }
}

#[test]
fn any_cpu_selection_distinguishes_library_loads_from_executable_startup() {
    const DOS_HEADER: usize = PE_POINTER_OFFSET as usize + size_of::<u32>();
    let mut image = companion_library();
    let x86 = PeTarget::Fixed(Arch::X86);
    assert!(portable_module(&image));
    assert!(!supports_clr64(&image));
    for bits in [0, IL_ONLY | REQUIRES_32BIT, IL_ONLY | NATIVE_ENTRY_POINT] {
        dword(&mut image, CLI_FLAGS, bits);
        assert!(!portable_module(&image), "DLL flags={bits:#x}");
    }
    dword(&mut image, CLI_FLAGS, IL_ONLY);
    dword(&mut image, CLI_ENTRY, METHOD_TOKEN);
    assert!(!portable_module(&image));
    assert_eq!(PeTarget::detect(&image), Some(x86));
    word(&mut image, COFF_CHARACTERISTICS, 0);
    assert!(portable_module(&image));
    let portable = PeTarget::detect(&image).unwrap();
    assert_eq!(portable, PeTarget::AnyCpu);
    assert_eq!(portable.resolve(None), Ok(Arch::X86_64));
    for arch in [Arch::X86, Arch::X86_64] {
        assert_eq!(portable.resolve(Some(arch)), Ok(arch));
    }
    assert!(portable.resolve(Some(Arch::Aarch64)).is_err());

    let mut compact = image.clone();
    compact.copy_within(NT_HEADER..CLI, DOS_HEADER);
    dword(&mut compact, PE_POINTER_OFFSET as usize, DOS_HEADER as u32);
    assert_eq!(PeTarget::detect(&compact), Some(portable));
    compact[DOS_HEADER] = 0;
    assert_eq!(PeTarget::detect(&compact), None);
    assert_eq!(PeTarget::detect(&image[..CLI]), Some(x86));
    dword(&mut image, CLI_ENTRY, 0);
    assert!(!portable_module(&image));
    assert_eq!(PeTarget::detect(&image), Some(x86));
    dword(&mut image, CLI_ENTRY, METHOD_TOKEN);
    for bits in [
        0,
        IL_ONLY | NATIVE_ENTRY_POINT,
        IL_ONLY | REQUIRES_32BIT,
        IL_ONLY | PREFERS_32BIT,
        IL_ONLY | REQUIRES_32BIT | PREFERS_32BIT,
    ] {
        dword(&mut image, CLI_FLAGS, bits);
        let target = PeTarget::detect(&image).unwrap();
        assert_eq!(target, x86);
        assert_eq!(target.resolve(None), Ok(Arch::X86));
        assert!(target.resolve(Some(Arch::X86_64)).is_err());
    }
}

#[test]
fn managed_regex_returns_named_captures_from_manifest_names() {
    let code = [
        2, 0x16, 0x9a, 0x1b, 0x73, 90, 0, 0, 10, // args[0], IgnoreCase | ExplicitCapture
        0x28, 63, 0, 0, 10, 0x6f, 99, 0, 0, 10, 0x16, 0x9a, // first resource
        0x6f, 91, 0, 0, 10, 0x25, 0x6f, 92, 0, 0, 10, // match.Success
        0x2d, 3, 0x26, 0x16, RET, 0x6f, 93, 0, 0, 10, 2, 0x17, 0x9a, 0x6f, 94, 0, 0,
        10, // Groups[args[1]]
        0x6f, 95, 0, 0, 10, 0x6f, 75, 0, 0, 10, RET, // Value.Length
    ];
    let run = |args| enter_with_args(false, &io_main(false, &code), args);
    assert_eq!(
        run("(?<word>AMP) word").current_thread().exit_value,
        Some(3)
    );
    assert_eq!(
        run("(?<word>OTHER) word").current_thread().exit_value,
        Some(0)
    );
    assert!(run("(?<=a) word").api_policy.stopped());
}

#[test]
fn managed_registry_reads_the_emulated_dword_and_returns_null_for_a_missing_key() {
    let code = [
        0x7e, 96, 0, 0, 10, 2, 0x16, 0x9a, 0x16, 0x6f, 97, 0, 0,
        10, // CurrentUser.OpenSubKey(args[0], false)
        0x25, 0x2d, 3, 0x26, 0x16, RET, 2, 0x17, 0x9a, 0x6f, 98, 0, 0, 10, 0xa5, 37, 0, 0, 1, RET,
    ];
    for (key, expected) in [("Known", 42), ("Absent", 0)] {
        let (mut emu, base) = prepare_clr(true);
        emu.base = base;
        emu.cfg.arguments = format!("{key} number");
        let path = r"HKEY_CURRENT_USER\Known";
        emu.registry.create_key(path).unwrap();
        assert!(emu.registry.set_value(
            path,
            "number",
            RegistryValue {
                kind: REG_DWORD,
                data: 42u32.to_le_bytes().to_vec()
            }
        ));
        assert!(emu.maps.write_bytes(base, &io_main(true, &code)));
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert_eq!(emu.current_thread().exit_value, Some(expected));
    }
}

#[test]
fn managed_integer_comparisons_agree_for_short_and_long_branches() {
    const PREFIX: u8 = 0xfe;
    const CGT: u8 = 2;
    const CLT: u8 = 4;
    for (name, short, long, expected) in [
        ("beq", 0x2e, 0x3b, 0),
        ("bge", 0x2f, 0x3c, 0),
        ("bgt", 0x30, 0x3d, 0),
        ("ble", 0x31, 0x3e, 1),
        ("blt", 0x32, 0x3f, 1),
        ("bne.un", 0x33, 0x40, 1),
    ] {
        // Compare -1 and 1, skipping the false return when the branch is taken.
        for (opcode, offset) in [(short, &[2][..]), (long, &[2, 0, 0, 0][..])] {
            let code = [
                &[LDC_I4_S, 0xff, LDC_I4_S, 1, opcode],
                offset,
                &[0x16, RET, 0x17, RET],
            ]
            .concat();
            let emu = enter(false, &image(false, true, &code));
            assert_eq!(
                emu.current_thread().exit_value,
                Some(expected),
                "{name} {opcode:#x}"
            );
        }
    }
    for (opcode, expected) in [(CGT, 0), (CLT, 1)] {
        let code = [LDC_I4_S, 0xff, LDC_I4_S, 1, PREFIX, opcode, RET];
        let emu = enter(false, &image(false, true, &code));
        assert_eq!(emu.current_thread().exit_value, Some(expected));
    }
}

#[test]
fn managed_arrays_use_the_guest_field_size_and_resource_bounds() {
    const NEWARR_BYTE: [u8; 5] = [0x8d, 5, 0, 0, 1];
    const LOAD_DATA: [u8; 5] = [0xd0, 2, 0, 0, 4];
    const INITIALIZE_ARRAY: [u8; 5] = [0x28, 71, 0, 0, 10];
    const DUP: u8 = 0x25;
    const LDELEM_U1: u8 = 0x91;
    const XOR: u8 = 0x61;
    let code = [
        &[LDC_I4_S, 4][..],
        &NEWARR_BYTE,
        &[DUP],
        &LOAD_DATA,
        &INITIALIZE_ARRAY,
        &[0x19, LDELEM_U1, 0x17, XOR, RET],
    ]
    .concat();
    let mut image = io_main(false, &code);
    dword(&mut image, STATIC_DATA, 0x2b00_0000);
    assert_eq!(enter(false, &image).current_thread().exit_value, Some(42));
    image[METHOD + FAT_HEADER + 1] = 5;
    assert!(enter(false, &image).api_policy.stopped());

    let code = [
        0x73, 65, 0, 0, 10, 0x25, // keep a MemoryStream on the stack
        0x28, 63, 0, 0, 10, 2, 0x16, 0x9a, // executing assembly and args[0]
        0x6f, 64, 0, 0, 10, 0x13, 5, // resource stream
        0x13, 6, 0x11, 5, 0x11, 6, 0x6f, 66, 0, 0, 10, // CopyTo
        0x6f, 67, 0, 0, 10, 0x17, LDELEM_U1, RET, // ToArray()[1]
    ];
    let mut image = io_main(true, &code);
    dword(&mut image, CLI + 24, RESOURCE as u32);
    dword(&mut image, CLI + 28, 8);
    dword(&mut image, RESOURCE, 4);
    image[RESOURCE + 5] = 37;
    let run = |image: &[u8]| enter_with_args(true, image, "sample");
    assert_eq!(run(&image).current_thread().exit_value, Some(37));
    dword(&mut image, RESOURCE, 5);
    assert!(run(&image).api_policy.stopped());
}

#[test]
fn portable_module_maps_metadata_without_running_the_x86_thunk() {
    const IMAGE_BASE: u32 = 0x1000_0000;
    const OPTIONAL: usize = NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
    const SECTION: usize = OPTIONAL + SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32 + 16 * 8;
    const ENTRY_POINT: usize = OPTIONAL + 16;
    const PREFERRED_BASE: usize = OPTIONAL + 28;
    const SECTION_ALIGNMENT: usize = OPTIONAL + 32;
    const FILE_ALIGNMENT: usize = OPTIONAL + 36;
    const HEADERS_SIZE: usize = OPTIONAL + 60;
    const SECTION_FLAGS: usize = SECTION + 36;
    let mut dll = companion_library();
    dword(&mut dll, PREFERRED_BASE, IMAGE_BASE);
    dword(&mut dll, ENTRY_POINT, METHOD as u32);
    for field in [SECTION_ALIGNMENT, FILE_ALIGNMENT, HEADERS_SIZE] {
        dword(&mut dll, field, CLI as u32);
    }
    dll[SECTION..SECTION + 5].copy_from_slice(b".text");
    dword(
        &mut dll,
        SECTION_FLAGS,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
    );
    for arch in [Arch::X86, Arch::X86_64, Arch::Aarch64] {
        let mut emu = Emu::new(arch);
        let pc = emu.pc();
        let host = 0x0040_0000;
        emu.maps
            .create_map("app.pe", host, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let mut app = dll.clone();
        word(&mut app, COFF_CHARACTERISTICS, 0);
        dword(&mut app, CLI_ENTRY, METHOD_TOKEN);
        let base = emu.load_guest_dll(r"C:\runtime\app.dll", app).unwrap();
        assert_eq!(emu.pc(), pc);
        assert_eq!(
            emu.maps.read_dword(base + CLI_ENTRY as u64),
            Some(METHOD_TOKEN)
        );
        assert_eq!(emu.release_guest_dll(base), Some(true));
        assert_eq!(emu.maps.get_mem("app.pe").get_base(), host);
        if !arch.is_64bits() {
            continue;
        }
        let base = emu
            .load_guest_dll(r"C:\runtime\companion.dll", dll.clone())
            .unwrap();
        assert_eq!(emu.pc(), pc);
        assert!(is_il_library(&emu, base));
        assert_eq!(emu.release_guest_dll(base), Some(true));
        assert!(!emu.maps.is_mapped(base));
        let mut x86 = dll.clone();
        dword(&mut x86, CLI_FLAGS, IL_ONLY | REQUIRES_32BIT);
        assert!(
            emu.load_guest_dll(r"C:\runtime\companion.dll", x86)
                .is_err()
        );
    }
}

fn companion_library() -> Vec<u8> {
    let mut dll = image(false, false, &[LDC_I4_S, 42, RET]);
    metadata(&mut dll[METADATA..METHOD], StaticFields::Library);
    let coff = NT_HEADER + SIZEOF_PE_MAGIC;
    word(&mut dll, coff, IMAGE_FILE_MACHINE_I386);
    word(&mut dll, coff + 2, 1);
    word(&mut dll, coff + SIZEOF_COFF_HEADER - 2, IMAGE_FILE_DLL);
    let section =
        coff + SIZEOF_COFF_HEADER + SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32 + 16 * 8;
    let size = (IMAGE_SIZE - CLI) as u32;
    for (offset, value) in [(8, size), (12, CLI as u32), (16, size), (20, CLI as u32)] {
        dword(&mut dll, section + offset, value);
    }
    dword(&mut dll, CLI_ENTRY, 0);
    dll
}

const ZIP_NAMESPACE: &str = "ICSharpCode.SharpZipLib.Zip.Compression.Streams";

enum Companion {
    Counter,
    Stream,
}

// Companion.Program owns an integer field. Its static method returns one Guid per
// resource in the caller's assembly. TypeRef indexes deliberately differ in the two files.
fn object_library(class: Companion) -> Vec<u8> {
    let (namespace, name_of_type, base, ctor) = match class {
        Companion::Counter => ("", "Program", 5, &[32, 1, 1, 8][..]),
        Companion::Stream => (
            ZIP_NAMESPACE,
            "InflaterInputStream",
            25,
            &[32, 1, 1, 18, 25][..],
        ),
    };
    let mut dll = companion_library();
    let data = &mut dll[METADATA..METHOD];
    let (header, rest) = data.split_at_mut(TABLES);
    rest.fill(0);
    let (tables, heaps) = rest.split_at_mut(STRINGS - TABLES);
    let (strings, blobs) = heaps.split_at_mut(BLOBS - STRINGS);
    // Length fields for #Strings and #Blob in the three-stream metadata root.
    dword(header, 40, strings.len() as u32);
    dword(header, 60, blobs.len() as u32);
    let mut next_name = 1;
    let mut name = |s: &str| {
        if s.is_empty() {
            return 0;
        }
        let at = next_name;
        strings[at..at + s.len()].copy_from_slice(s.as_bytes());
        next_name += s.len() + 1;
        at as u16
    };
    let mut next_sig = 1;
    let mut sig = |bytes: &[u8]| {
        let at = next_sig;
        blobs[at] = bytes.len() as u8;
        blobs[at + 1..at + 1 + bytes.len()].copy_from_slice(bytes);
        next_sig += 1 + bytes.len();
        at as u16
    };
    tables[4] = 2;
    let mut pos = 24;
    for (id, count) in [
        (0, 1),
        (1, 6),
        (2, 2),
        (4, 1),
        (6, 3),
        (10, 3),
        (32, 1),
        (35, 1),
    ] {
        tables[8 + id / 8] |= 1 << (id % 8);
        dword(tables, pos, count);
        pos += 4;
    }
    pos += 10;
    for (ns, ty) in [
        ("System", "Object"),
        ("System", "Type"),
        ("System", "Guid"),
        ("System.Collections.Generic", "IEnumerable`1"),
        ("System.Reflection", "Assembly"),
        ("System.IO", "Stream"),
    ] {
        word(tables, pos, 6);
        word(tables, pos + 2, name(ty));
        word(tables, pos + 4, name(ns));
        pos += 6;
    }
    for ty in ["<Module>", name_of_type] {
        if ty == name_of_type {
            dword(tables, pos, 1);
            word(tables, pos + 6, name(namespace));
            word(tables, pos + 8, base);
        }
        word(tables, pos + 4, name(ty));
        word(tables, pos + 10, 1);
        word(tables, pos + 12, 1);
        pos += 14;
    }
    word(tables, pos + 2, name("count"));
    word(tables, pos + 4, sig(&[6, 8]));
    pos += 6;
    for (rva, flags, method, signature) in [
        (METHOD, 0x1806, ".ctor", ctor),
        (INIT, 6, "Add", &[32, 1, 8, 8]),
        (
            GET,
            0x16,
            "Resources",
            &[0, 1, 21, 18, 17, 1, 17, 13, 18, 9],
        ),
    ] {
        dword(tables, pos, rva as u32);
        word(tables, pos + 6, flags);
        word(tables, pos + 8, name(method));
        word(tables, pos + 10, sig(signature));
        word(tables, pos + 12, 1);
        pos += 14;
    }
    for (owner, method, signature) in [
        (1, ".ctor", &[32, 0, 1][..]),
        (2, "get_Assembly", &[32, 0, 18, 21]),
        (5, "GetManifestResourceNames", &[32, 0, 29, 14]),
    ] {
        word(tables, pos, owner * 8 + 1);
        word(tables, pos + 2, name(method));
        word(tables, pos + 4, sig(signature));
        pos += 6;
    }
    word(tables, pos + 18, name("Companion"));
    pos += 22;
    word(tables, pos + 14, name("mscorlib"));
    // base(); this.count = initial
    tiny(
        &mut dll,
        METHOD,
        &[2, 0x28, 1, 0, 0, 10, 2, 3, 0x7d, 1, 0, 0, 4, RET],
    );
    // this.count += amount; return this.count
    tiny(
        &mut dll,
        INIT,
        &[
            2, 2, 0x7b, 1, 0, 0, 4, 3, 0x58, 0x7d, 1, 0, 0, 4, 2, 0x7b, 1, 0, 0, 4, RET,
        ],
    );
    // return new Guid[type.Assembly.GetManifestResourceNames().Length]
    tiny(
        &mut dll,
        GET,
        &[
            2, 0x6f, 2, 0, 0, 10, 0x6f, 3, 0, 0, 10, 0x8e, 0x69, 0x8d, 3, 0, 0, 1, RET,
        ],
    );
    dll
}

#[test]
fn managed_dll_keeps_receiver_state_and_the_callers_type_identity() {
    let dir = tempdir().unwrap();
    let app = dir.path().join("c/app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("Companion.dll"),
        object_library(Companion::Counter),
    )
    .unwrap();
    let run = |is64, code: &[u8]| {
        let (mut emu, base) = prepare_clr(is64);
        emu.init_file_system(Some(dir.path())).unwrap();
        emu.base = base;
        emu.cfg.exe_name = r"app\main.exe".into();
        emu.cfg.arguments = "key".into();
        assert!(emu.maps.write_bytes(base, &io_main(is64, code)));
        run_entry(&mut emu).map(|(value, _)| value)
    };
    let counter = [
        LDC_I4_S, 37, 0x73, 106, 0, 0, 10, // new Program(37)
        0x25, 0x18, 0x6f, 107, 0, 0, 10, 0x26, // Add(2)
        0x19, 0x6f, 107, 0, 0, 10, RET, // Add(3)
    ];
    let separate_receivers = [
        LDC_I4_S, 37, 0x73, 106, 0, 0, 10, // retain the first object
        0x16, 0x73, 106, 0, 0, 10, 0x26, // create and discard a second object
        0x1b, 0x6f, 107, 0, 0, 10, RET, // first.Add(5)
    ];
    let via_domain = [
        0x28, 48, 0, 0, 10, 0x25, // CurrentDomain
        2, 0x16, 0x9a, LDC_I4_S, 37, 0x73, 106, 0, 0, 10, // args[0], new Program(37)
        0x6f, 111, 0, 0, 10, // SetData
        2, 0x16, 0x9a, 0x6f, 112, 0, 0, 10, // GetData
        0x1b, 0x6f, 107, 0, 0, 10, RET, // Add(5)
    ];
    let resources = [
        0xd0, 2, 0, 0, 2, 0x28, 108, 0, 0, 10, // typeof(Program) from the EXE
        0x28, 109, 0, 0, 10, 0x8e, 0x69, RET,
    ];
    for is64 in [false, true] {
        assert_eq!(run(is64, &counter), Ok(42));
        assert_eq!(run(is64, &separate_receivers), Ok(42));
        assert_eq!(run(is64, &via_domain), Ok(42));
        assert_eq!(run(is64, &resources), Ok(1));
        let mut framework_type = resources;
        framework_type[1..5].copy_from_slice(&0x0100_000eu32.to_le_bytes()); // typeof(object)
        assert!(run(is64, &framework_type).is_err());
        assert!(run(is64, &[0x14, 0x17, 0x6f, 107, 0, 0, 10, RET]).is_err());
    }
}

#[test]
fn managed_stream_subclass_requires_a_complete_zlib_member() {
    let dir = tempdir().unwrap();
    let app = dir.path().join("c/app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("Companion.dll"), object_library(Companion::Stream)).unwrap();
    let code = [
        0x28, 63, 0, 0, 10, 2, 0x16, 0x9a, 0x6f, 64, 0, 0,
        10, // GetManifestResourceStream(args[0])
        0x73, 115, 0, 0, 10, // new InflaterInputStream(resource)
        0x73, 65, 0, 0, 10, 0x25, 0x13, 6, 0x6f, 66, 0, 0, 10, // CopyTo a memory stream
        0x11, 6, 0x6f, 67, 0, 0, 10, 0x16, 0x91, RET,
    ];
    let run = |data: &[u8]| {
        let (mut emu, base) = prepare_clr(true);
        emu.init_file_system(Some(dir.path())).unwrap();
        emu.base = base;
        emu.cfg.exe_name = r"app\main.exe".into();
        emu.cfg.arguments = "sample".into();
        assert!(
            emu.maps
                .write_bytes(base, &with_resource(&io_main(true, &code), data))
        );
        run_entry(&mut emu).map(|(value, _)| value)
    };
    // Stored block containing one byte, wrapped in a zlib header and Adler-32.
    let mut block = [0x78, 1, 1, 1, 0, 0xfe, 0xff, 42, 0, 43, 0, 43];
    assert_eq!(run(&block), Ok(42));
    assert!(run(&block[..block.len() - 1]).is_err());
    block[11] ^= 1;
    assert!(run(&block).is_err());
}

#[test]
fn managed_external_calls_check_the_assembly_before_crossing_the_object_boundary() {
    let dir = tempdir().unwrap();
    let app = dir.path().join("c/app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("Companion.dll"), companion_library()).unwrap();
    let run = |code: &[u8], token: &[u8]| {
        let (mut emu, base) = prepare_clr(false);
        emu.init_file_system(Some(dir.path())).unwrap();
        emu.base = base;
        emu.cfg.exe_name = r"app\main.exe".into();
        let image = io_image_with_reference(false, code, "sample", token);
        assert!(emu.maps.write_bytes(base, &image));
        run_entry(&mut emu)
    };
    let construct = [0x73, 104, 0, 0, 10, 0x26, 0x16, RET];
    let pass_object = [0x14, 0x28, 105, 0, 0, 10, 0x16, RET];
    for code in [construct, pass_object] {
        assert_eq!(run(&code, &[42; 7]), Err("invalid public key token"));
        assert_eq!(run(&code, &[42; 8]), Err("assembly identity mismatch"));
        assert_eq!(run(&code, &[]), Err("no matching public method"));
    }
}

#[test]
fn managed_static_calls_use_only_matching_guest_assemblies_and_share_the_budget() {
    const CALL_COMPANION: [u8; 6] = [0x28, 72, 0, 0, 10, RET];
    let mut dll = companion_library();
    let run = |file: Option<&[u8]>, limit| {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("c/app");
        fs::create_dir_all(&directory).unwrap();
        if let Some(bytes) = file {
            fs::write(directory.join("Companion.dll"), bytes).unwrap();
        }
        let (mut emu, base) = prepare_clr(false);
        emu.init_file_system(Some(temp.path())).unwrap();
        emu.base = base;
        emu.cfg.exe_name = r"app\main.exe".into();
        emu.cfg.max_instructions = Some(limit);
        emu.set_api_mode(ApiMode::Strict);
        assert!(emu.maps.write_bytes(base, &io_main(false, &CALL_COMPANION)));
        let observed = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&observed);
        emu.set_hook_on_clr_assembly(move |_, assembly| {
            assert_eq!(assembly.event, ClrAssemblyEvent::LoadedFromFile);
            seen.borrow_mut().extend_from_slice(assembly.bytes);
        });
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert_eq!(observed.borrow().as_slice(), file.unwrap_or_default());
        emu
    };
    assert_eq!(run(Some(&dll), 4).current_thread().exit_value, Some(42));
    assert!(run(Some(&dll), 3).api_policy.stopped());
    assert!(run(None, 4).api_policy.stopped());
    let name = dll
        .windows(b"Companion".len())
        .position(|s| s == b"Companion")
        .unwrap();
    dll[name] = b'X';
    assert!(run(Some(&dll), 4).api_policy.stopped());
}

fn with_resource(image: &[u8], resource: &[u8]) -> Vec<u8> {
    let mut bytes = image.to_vec();
    let data = bytes.len() as u32;
    let size = resource.len() as u32 + 4;
    dword(&mut bytes, CLI + 24, data);
    dword(&mut bytes, CLI + 28, size);
    bytes.extend((resource.len() as u32).to_le_bytes());
    bytes.extend_from_slice(resource);
    let optional = NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
    dword(&mut bytes, optional + 56, data + size);
    bytes
}

#[test]
fn managed_generic_call_checks_the_concrete_return_type() {
    let cast = |spec| {
        let code = [
            2, 0x16, 0x9a, // args[0]
            0x28, spec, 0, 0, 0x2b, // Cast<T>
            0x6f, 75, 0, 0, 10, RET, // string.Length
        ];
        enter_with_args(true, &io_main(true, &code), "hello")
    };
    assert_eq!(cast(4).current_thread().exit_value, Some(5)); // Cast<string>
    assert!(cast(5).api_policy.stopped()); // Cast<byte[]>
}

#[test]
fn managed_binary_reader_tracks_the_resource_cursor_and_rejects_short_reads() {
    let code = [
        0x28, 63, 0, 0, 10, 2, 0x16, 0x9a, 0x6f, 64, 0, 0,
        10, // GetManifestResourceStream(args[0])
        0x73, 2, 0, 0, 10, 0x25, 0x6f, 3, 0, 0, 10, // reader.BaseStream
        0x17, 0x6a, 0x6f, 114, 0, 0, 10, // Position = 1
        0x6f, 113, 0, 0, 10, 0x69, RET, // (int)reader.ReadInt64()
    ];
    let image = io_main(true, &code);
    let read = |data: &[u8]| enter_with_args(true, &with_resource(&image, data), "sample");
    let bytes = [0xff, 42, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(read(&bytes).current_thread().exit_value, Some(42));
    assert!(read(&bytes[..8]).api_policy.stopped());
}

#[test]
fn managed_memory_stream_seek_uses_the_same_cursor_after_flush() {
    let code = [
        0x73, 65, 0, 0, 10, 0x25, 0x6f, 110, 0, 0, 10, // new MemoryStream().Flush()
        0x18, 0x6a, 0x16, 0x6f, 13, 0, 0, 10, 0x69, RET, // Seek(2,Begin)
    ];
    assert_eq!(
        enter(false, &io_main(false, &code))
            .current_thread()
            .exit_value,
        Some(2)
    );
}

#[test]
fn managed_deflate_reads_only_complete_streams_and_honors_the_cursor() {
    let code = [
        0x28, 63, 0, 0, 10, 2, 0x16, 0x9a, 0x6f, 64, 0, 0, 10, // resource named by args[0]
        0x16, 0x73, 83, 0, 0, 10, // DeflateStream in decompression mode
        0x73, 65, 0, 0, 10, 0x25, 0x13, 6, 0x6f, 66, 0, 0, 10, // CopyTo a memory stream
        0x11, 6, 0x6f, 67, 0, 0, 10, 0x16, 0x91, RET,
    ];
    let image = io_main(true, &code);
    let run = |data: &[u8]| enter_with_args(true, &with_resource(&image, data), "sample");
    // A final uncompressed block with one byte of data.
    let block = [1, 1, 0, 0xfe, 0xff, 42];
    assert_eq!(run(&block).current_thread().exit_value, Some(42));
    assert!(run(&block[..block.len() - 1]).api_policy.stopped());
}

#[test]
fn resource_manager_checks_names_offsets_and_byte_array_lengths() {
    let code = [
        2, 0x16, 0x9a, 0x28, 63, 0, 0, 10, 0x73, 84, 0, 0,
        10, // new ResourceManager(args[0], assembly)
        2, 0x17, 0x9a, 0x6f, 85, 0, 0, 10, // GetObject(args[1])
        0x25, 0x2d, 3, 0x26, 0x16, RET, // null => 0
        0x16, 0x91, RET,
    ];
    let image = io_image(false, &code, "strings.resources");
    let run = |set: &[u8], args| enter_with_args(false, &with_resource(&image, set), args);
    let mut set = Vec::new();
    const DATA_OFFSET: u32 = 43;
    for field in [0xbeef_cace_u32, 1, 0, 2, 1, 0, 0, 0, DATA_OFFSET] {
        set.extend(field.to_le_bytes());
    }
    set.extend([2, b'k', 0, 0, 0, 0, 0]); // name k and offset 0
    assert_eq!(set.len(), DATA_OFFSET as usize);
    set.extend([32, 1, 0, 0, 0, 42]); // byte[1]
    assert_eq!(run(&set, "strings k").current_thread().exit_value, Some(42));
    assert_eq!(
        run(&set, "strings missing").current_thread().exit_value,
        Some(0)
    );
    set.pop();
    assert!(run(&set, "strings k").api_policy.stopped());
    dword(&mut set, 32, u32::MAX);
    assert!(run(&set, "strings k").api_policy.stopped());
}

#[test]
fn managed_reflection_invokes_loaded_exe_and_propagates_its_boxed_result() {
    let code = [
        0x28, 63, 0, 0, 10, 2, 0x16, 0x9a, 0x6f, 64, 0, 0, 10, // open manifest resource
        0x73, 65, 0, 0, 10, 0x25, 0x13, 6, 0x6f, 66, 0, 0, 10, // CopyTo
        0x11, 6, 0x6f, 67, 0, 0, 10, 0x28, 80, 0, 0, 10, // Load(bytes)
        0x6f, 87, 0, 0, 10, 0x25, 0x6f, 88, 0, 0, 10,
        0x8e, // EntryPoint.GetParameters().Length
        0x2c, 3, 0x26, 0x15, RET, // expect zero parameters
        0x14, 0x14, 0x6f, 89, 0, 0, 10, 0xa5, 37, 0, 0, 1, RET, // (int)Invoke(null, null)
    ];
    let run = |exe: &[u8], expected: &[ClrAssemblyEvent]| {
        let (mut emu, base) = prepare_clr(false);
        emu.base = base;
        emu.cfg.arguments = "sample".into();
        let image = with_resource(&io_main(false, &code), exe);
        assert!(emu.maps.write_bytes(base, &image));
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&events);
        let original = exe.to_vec();
        emu.set_hook_on_clr_assembly(move |_, assembly| {
            assert_eq!(assembly.name, "Companion");
            assert_eq!(assembly.bytes, original);
            seen.borrow_mut().push(assembly.event);
        });
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert_eq!(*events.borrow(), expected);
        emu
    };
    let mut exe = companion_library();
    let flags = NT_HEADER + SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER - 2;
    word(&mut exe, flags, 0);
    dword(&mut exe, CLI_ENTRY, METHOD_TOKEN);
    let load = ClrAssemblyEvent::LoadedFromBytes;
    let entry = ClrAssemblyEvent::EntryPoint;
    assert_eq!(
        run(&exe, &[load, entry]).current_thread().exit_value,
        Some(42)
    );
    dword(&mut exe, CLI_ENTRY, METHOD_TOKEN + 1);
    assert!(run(&exe, &[load]).api_policy.stopped());
    assert!(run(b"invalid image", &[]).api_policy.stopped());
}

#[test]
fn managed_branch_may_enter_only_at_the_start_of_a_try() {
    const OBJECT: u32 = 0x0100_000e;
    let run = |offset| {
        let code = [
            0x2b, offset, 0x00, 0x00, 0xde, 3, 0x26, 0xde, 0, LDC_I4_S, 42, RET,
        ];
        let section = (METHOD + FAT_HEADER + code.len()).next_multiple_of(4);
        let mut bytes = io_main(false, &code);
        word(&mut bytes, METHOD, 0x301b);
        bytes[section..section + 12].copy_from_slice(&[1, 16, 0, 0, 0, 0, 2, 0, 4, 6, 0, 3]);
        dword(&mut bytes, section + 12, OBJECT);
        enter(false, &bytes)
    };
    assert_eq!(run(0).current_thread().exit_value, Some(42));
    assert!(run(1).api_policy.stopped());
    assert!(run(4).api_policy.stopped());
}

#[test]
fn missing_assembly_invokes_the_guest_resolver_and_checks_the_returned_identity() {
    let code = [
        0x28, 48, 0, 0, 10, // CurrentDomain
        0x14, 0xfe, 6, 5, 0, 0, 6, // static Resolve
        0x73, 77, 0, 0, 10, 0x6f, 78, 0, 0, 10, // register
        0x28, 72, 0, 0, 10, RET, // call Companion.Main()
    ];
    let mut image = io_image(
        false,
        &code,
        "Companion, Version=0.0.0.0, Culture=neutral, PublicKeyToken=null",
    );
    let resolve = [
        0x28, 63, 0, 0, 10, 3, 0x6f, 79, 0, 0, 10, // assembly and requested name
        0x6f, 64, 0, 0, 10, // GetManifestResourceStream
        0x73, 65, 0, 0, 10, 0x25, 0x13, 6, // keep a MemoryStream in local 6
        0x6f, 66, 0, 0, 10, // CopyTo
        0x11, 6, 0x6f, 67, 0, 0, 10, // ToArray
        0x28, 80, 0, 0, 10, RET, // Assembly.Load
    ];
    image.copy_within(METHOD..METHOD + FAT_HEADER, RESOLVE);
    dword(&mut image, RESOLVE + 4, resolve.len() as u32);
    let start = RESOLVE + FAT_HEADER;
    image[start..start + resolve.len()].copy_from_slice(&resolve);
    let mut blob = companion_library();
    let run = |dll: &[u8]| enter(false, &with_resource(&image, dll));
    assert_eq!(run(&blob).current_thread().exit_value, Some(42));
    let name = blob
        .windows(b"Companion".len())
        .position(|s| s == b"Companion")
        .unwrap();
    blob[name] = b'X';
    assert!(run(&blob).api_policy.stopped());
}

const ON_EXIT: usize = CLI + 0x50;
const CONSTRUCT: usize = ON_EXIT + 64;
const TRANSFORM: usize = CONSTRUCT + 64;
const RESOLVE: usize = GET + 64;
const FILL: usize = RESOLVE + 64;
const CAST: usize = FILL + 64;

fn read_guest(is64: bool, operations: &[u8], path: &str, contents: &[u8]) -> Emu {
    let temp = tempdir().unwrap();
    let backing = temp.path().join("backing.dat");
    fs::write(&backing, contents).unwrap();
    let root = temp.path().join("guest");
    fs::create_dir_all(root.join("c/sub")).unwrap();
    fs::write(root.join("c/data.bin"), [99]).unwrap();
    let (mut emu, base) = prepare_clr(is64);
    emu.init_file_system_with_mappings(
        Some(root),
        vec![(r"C:\data.bin".try_into().unwrap(), backing)],
    )
    .unwrap();
    emu.cfg.cwd_path = r"C:\sub".into();
    emu.cfg.arguments = path.to_string();
    emu.base = base;
    assert!(emu.maps.write_bytes(base, &io_program(is64, operations)));
    emu.set_api_mode(ApiMode::Strict);
    invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
    emu
}

#[test]
fn managed_reader_and_base_stream_share_position_on_the_mapped_file() {
    const VIRTUAL: u8 = 0x6f;
    const ADD: u8 = 0x58;
    let code = [
        0x0a, 0x06, 0x73, 2, 0, 0, 10, 0x0c, // reader = new BinaryReader(file)
        0x08, VIRTUAL, 3, 0, 0, 10, // reader.BaseStream
        0x18, 0x8d, 5, 0, 0, 1, 0x25, 0x0b, // new byte[2]
        0x16, 0x18, VIRTUAL, 4, 0, 0, 10, 0x26, // Read(bytes, 0, 2)
        0x07, 0x17, 0x91, // bytes[1]
        0x06, VIRTUAL, 5, 0, 0, 10, ADD, // + file.ReadByte()
        0x08, VIRTUAL, 6, 0, 0, 10, RET, // dispose reader
    ];
    for is64 in [false, true] {
        let emu = read_guest(is64, &code, r"..\DATA.BIN", &[0, 7, 35]);
        assert_eq!(emu.current_thread().exit_value, Some(42));
        let size = [
            0x0a, 0x06, VIRTUAL, 5, 0, 0, 10, 0x26, 0x06, VIRTUAL, 8, 0, 0, 10, 0x69, 0x06,
            VIRTUAL, 9, 0, 0, 10, 0x69, ADD, RET,
        ];
        let emu = read_guest(is64, &size, r"C:\data.bin", &[0; 41]);
        assert_eq!(emu.current_thread().exit_value, Some(42));
    }
}

#[test]
fn managed_file_failures_are_distinct_from_stream_eof() {
    const READ_BYTE: &[u8] = &[0x6f, 5, 0, 0, 10, RET];
    let empty = read_guest(false, READ_BYTE, r"C:\data.bin", &[]);
    assert_eq!(empty.current_thread().exit_value, Some(u64::from(u32::MAX)));
    let reader = &[0x73, 2, 0, 0, 10, 0x6f, 7, 0, 0, 10, RET];
    let success = read_guest(false, reader, r"C:\data.bin", &[42, 0, 0, 0]);
    assert_eq!(success.current_thread().exit_value, Some(42));
    for (path, operations) in [
        (r"C:\missing.bin", READ_BYTE),
        (
            r"C:\data.bin",
            &[0x26, 0x20, 1, 0, 0x40, 0, 0x8d, 5, 0, 0, 1, 0x8e, RET],
        ), // exceeds 4 MiB
        (r"C:\sub", READ_BYTE),
        (r"C:\data.bin", reader.as_slice()), // truncated ReadInt32
        (
            r"C:\data.bin",
            &[0x25, 0x6f, 6, 0, 0, 10, 0x6f, 5, 0, 0, 10, RET],
        ), // disposed
        (
            r"C:\data.bin",
            &[0x17, 0x8d, 5, 0, 0, 1, 0x17, 0x17, 0x6f, 4, 0, 0, 10, RET],
        ), // invalid range
    ] {
        let emu = read_guest(false, operations, path, &[1]);
        assert!(emu.api_policy.stopped(), "{path} {operations:x?}");
        assert!(!emu.process_terminated);
    }
}

#[test]
fn managed_open_requires_an_attached_guest_filesystem() {
    let source = NamedTempFile::new().unwrap();
    let (mut emu, base) = prepare_clr(false);
    emu.cfg.filename = source.path().to_str().unwrap().to_string();
    emu.cfg.exe_name = "managed.exe".into();
    emu.cfg.arguments = r"C:\managed.exe".into();
    emu.base = base;
    let code = [0x26, LDC_I4_S, 42, RET];
    assert!(emu.maps.write_bytes(base, &io_program(false, &code)));
    emu.set_api_mode(ApiMode::Strict);
    invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
    assert!(emu.api_policy.stopped());
    assert!(!emu.process_terminated);
}

#[test]
fn managed_byte_sequences_compare_contents_and_validate_generic_arguments() {
    const CALL: u8 = 0x28;
    const PATH: &str = r"C:\data.bin";
    let setup = [
        0x19, 0x8d, 5, 0, 0, 1, 0x25, 0x0b, // src = new byte[3]
        0x16, 0x19, 0x6f, 4, 0, 0, 10, 0x26, // Read(src,0,3)
        0x19, 0x8d, 5, 0, 0, 1, 0x0d, // dst = new byte[3]
    ];
    let copy = [7, 9, 0x19, CALL, 10, 0, 0, 10];
    let equal = [7, 9, CALL, 1, 0, 0, 43, RET];
    let run = |code: &[u8]| {
        read_guest(
            false,
            &[setup.as_slice(), code].concat(),
            PATH,
            &[11, 42, 99],
        )
    };
    assert_eq!(run(&equal).current_thread().exit_value, Some(0));
    assert_eq!(
        run(&[copy.as_slice(), &equal].concat())
            .current_thread()
            .exit_value,
        Some(1)
    );
    let shorter = [7, 0x18, 0x8d, 5, 0, 0, 1, CALL, 1, 0, 0, 43, RET];
    assert_eq!(run(&shorter).current_thread().exit_value, Some(0));
    for invalid in [2, 3] {
        // wrong type argument or nonexistent MethodSpec
        let mut bad = equal;
        bad[3] = invalid;
        assert!(run(&bad).api_policy.stopped());
    }
    let overlap = [
        7, 0x16, 7, 0x17, 0x18, CALL, 11, 0, 0, 10, // Copy(src,0,src,1,2)
        7, 0x18, 0x91, RET,
    ];
    assert_eq!(run(&overlap).current_thread().exit_value, Some(42));
    for invalid in [0x15, 0x19] {
        // negative or past the destination
        let mut bad = overlap;
        bad[4] = invalid;
        assert!(run(&bad).api_policy.stopped());
    }
}

#[test]
fn managed_seek_uses_signed_offsets_and_returns_the_new_position() {
    let code = [
        0x15, 0x6a, 0x18, 0x6f, 13, 0, 0, 10, // Seek(-1, End)
        0x17, 0x6a, 0x59, 0x69, // (int)(position - 1)
        RET,
    ];
    for is64 in [false, true] {
        let run = |code: &[u8]| read_guest(is64, code, r"C:\data.bin", &[0; 44]);
        assert_eq!(run(&code).current_thread().exit_value, Some(42));
        for invalid in [0x16, 0x19] {
            // before start or invalid origin
            let mut bad = code;
            bad[2] = invalid;
            assert!(run(&bad).api_policy.stopped());
        }
    }
}

#[test]
fn managed_temp_path_uses_guest_environment_without_a_filesystem() {
    // Main(string[] args) returns Path.GetTempPath() == args[0].
    let code = [0x28, 14, 0, 0, 10, 2, 0x16, 0x9a, 0x28, 15, 0, 0, 10, RET];
    let run = |is64, code: &[u8], variables: &[(&str, &str)], expected: &str| {
        let (mut emu, base) = prepare_clr(is64);
        emu.base = base;
        emu.cfg.cwd_path = r"D:\work\sub".into();
        emu.cfg.windows_directory = r"W:\GuestOS".into();
        emu.cfg.arguments = expected.to_string();
        let mut environment = Environment::default();
        for (key, value) in variables {
            environment.set(
                key.encode_utf16().collect(),
                Some(value.encode_utf16().collect()),
            );
        }
        emu.environment = Some(environment);
        assert!(emu.maps.write_bytes(base, &io_main(is64, code)));
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        emu
    };
    let vars = [
        ("tMp", "../scratch/雪"),
        ("TEMP", r"E:\Temp\"),
        ("USERPROFILE", r"F:\name"),
    ];
    for is64 in [false, true] {
        for (first, expected) in [
            r"D:\work\scratch\雪\",
            r"E:\Temp\",
            r"F:\name\",
            r"W:\GuestOS\",
        ]
        .into_iter()
        .enumerate()
        {
            let emu = run(is64, &code, &vars[first..], expected);
            assert_eq!(emu.current_thread().exit_value, Some(1), "{expected}");
        }
    }
    let empty = [("TMP", ""), ("TEMP", "G:/")];
    assert_eq!(
        run(false, &code, &empty, r"G:\")
            .current_thread()
            .exit_value,
        Some(1)
    );
    for (offset, bad) in [(0, 0x6f), (1, 16)] {
        let mut invalid = code;
        invalid[offset] = bad;
        assert!(run(false, &invalid, &empty, r"G:\").api_policy.stopped());
    }
    for value in ["C:\\bad\0path".to_string(), "A".repeat(32768)] {
        let emu = run(false, &code, &[("TMP", &value)], r"W:\GuestOS\");
        assert!(emu.api_policy.stopped());
    }
}

#[test]
fn managed_guid_uses_guest_randomness_and_constrained_object_dispatch() {
    const NEW: &[u8] = &[0x28, 17, 0, 0, 10, 0x13, 4]; // Guid g = Guid.NewGuid()
    const ADDRESS: &[u8] = &[0x12, 4];
    const CHECK: &[u8] = &[
        0xfe, 0x16, 13, 0, 0, 1, 0x6f, 18, 0, 0,
        10, // constrained. Guid callvirt Object.ToString
        2, 0x16, 0x9a, 0x28, 15, 0, 0, 10, RET, // == args[0]
    ];
    for is64 in [false, true] {
        let run = |code: &[u8], expected: &str| {
            let (mut emu, base) = prepare_clr(is64);
            emu.set_seed(42);
            emu.base = base;
            emu.cfg.arguments = expected.to_string();
            assert!(emu.maps.write_bytes(base, &io_main(is64, code)));
            emu.set_api_mode(ApiMode::Strict);
            invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
            emu
        };
        let (mut reference, addr) = prepare_clr(is64);
        reference.set_seed(42);
        let mut next = || {
            assert_eq!(
                call(&mut reference, "ole32.dll", "CoCreateGuid", &[addr]),
                0
            );
            let out = addr + 32;
            assert_eq!(
                call(
                    &mut reference,
                    "ole32.dll",
                    "StringFromGUID2",
                    &[addr, out, 39]
                ),
                39
            );
            reference
                .maps
                .read_wide_string(out)
                .trim_matches(['{', '}'])
                .to_ascii_lowercase()
        };
        let first = next();
        let second = next();
        assert_ne!(first, second);
        let code = [NEW, ADDRESS, CHECK].concat();
        assert_eq!(run(&code, &first).current_thread().exit_value, Some(1));
        assert_eq!(run(&code, &second).current_thread().exit_value, Some(0));
        // A managed pointer denotes the slot, even after another store.
        let replaced = [NEW, ADDRESS, NEW, CHECK].concat();
        assert_eq!(run(&replaced, &second).current_thread().exit_value, Some(1));
        let zero = [ADDRESS, CHECK].concat();
        assert_eq!(
            run(&zero, "00000000-0000-0000-0000-000000000000")
                .current_thread()
                .exit_value,
            Some(1)
        );
        for (index, bad) in [(1, 20), (7, 0x11), (8, 1), (11, 14), (15, 0x28), (16, 15)] {
            let mut invalid = code.clone();
            invalid[index] = bad;
            assert!(run(&invalid, &first).api_policy.stopped(), "offset {index}");
        }
    }
}

#[test]
fn managed_console_formats_values_and_concatenates_arguments_on_both_abis() {
    const ARG0: &[u8] = &[2, 0x16, 0x9a];
    const ARG1: &[u8] = &[2, 0x17, 0x9a];
    const NULL: &[u8] = &[0x14];
    const WRITE: &[u8] = &[0x28, 56, 0, 0, 10];
    const LINE: &[u8] = &[0x28, 57, 0, 0, 10];
    const INTEGER: &[u8] = &[0x28, 58, 0, 0, 10];
    const BOOLEAN: &[u8] = &[0x28, 59, 0, 0, 10];
    const EMPTY: &[u8] = &[0x28, 60, 0, 0, 10];
    const CONCAT_TWO: &[u8] = &[0x28, 61, 0, 0, 10];
    const CONCAT_FOUR: &[u8] = &[0x28, 62, 0, 0, 10];

    let values = [
        ARG0,
        WRITE,
        NULL,
        LINE,
        &[LDC_I4_S, 0xff],
        INTEGER,
        &[0x17],
        BOOLEAN,
        EMPTY,
        &[LDC_I4_S, 42, RET],
    ]
    .concat();
    let strings = [
        ARG0,
        ARG1,
        CONCAT_TWO,
        LINE,
        ARG1,
        NULL,
        ARG0,
        ARG1,
        CONCAT_FOUR,
        LINE,
        &[0x16, RET],
    ]
    .concat();
    for is64 in [false, true] {
        for (code, arguments, expected, exit) in [
            (
                &values,
                "hello\u{1f980}",
                "hello\u{1f980}\r\n-1\r\nTrue\r\n\r\n",
                42,
            ),
            (&strings, "hello !", "hello!\r\n!hello!\r\n", 0),
        ] {
            let emu = enter_with_args(is64, &io_main(is64, code), arguments);
            assert_eq!(
                emu.current_thread().exit_value,
                Some(exit),
                "{arguments} is64={is64}"
            );
            assert_eq!(
                emu.emulated_stdout,
                expected.as_bytes(),
                "{arguments} is64={is64}"
            );
        }
    }
}

#[test]
fn managed_string_equality_is_ordinal_and_integer_parsing_is_checked() {
    let equal = [2, 0x16, 0x9a, 2, 0x17, 0x9a, 0x6f, 102, 0, 0, 10, RET];
    let parse = [2, 0x16, 0x9a, 0x28, 103, 0, 0, 10, RET];
    let run = |code: &[u8], args| enter_with_args(false, &io_main(false, code), args);
    assert_eq!(run(&equal, "abc abc").current_thread().exit_value, Some(1));
    assert_eq!(run(&equal, "abc ABC").current_thread().exit_value, Some(0));
    assert_eq!(run(&parse, "42").current_thread().exit_value, Some(42));
    assert!(run(&parse, "2147483648").api_policy.stopped());
}

#[test]
fn managed_argument_replacement_keeps_its_declared_type() {
    // Split the first argument and replace string[] args with the result.
    let mut code = [
        2, 0x16, 0x9a, 0x17, 0x8d, 53, 0, 0, 1, 0x25, 0x16, LDC_I4_S, b',', 0x9d, 0x6f, 101, 0, 0,
        10, 0x10, 0, 2, 0x8e, 0x69, RET,
    ];
    let run = |code: &[u8]| enter_with_args(false, &io_main(false, code), "a,,b");
    assert_eq!(run(&code).current_thread().exit_value, Some(3));
    code[20] = 1;
    assert!(run(&code).api_policy.stopped());
    assert!(run(&[0x17, 0x10, 0, 0x16, RET]).api_policy.stopped());
}

#[test]
fn managed_format_substitutes_once_and_rejects_bad_placeholders() {
    let code = [
        2, 0x16, 0x9a, 2, 0x17, 0x9a, 0x28, 100, 0, 0, 10, 0x6f, 75, 0, 0, 10, RET,
    ];
    let run = |args| enter_with_args(false, &io_main(false, &code), args);
    assert_eq!(run("{{{0}}} {0}").current_thread().exit_value, Some(5));
    assert!(run("{1} text").api_policy.stopped());
}

#[test]
fn managed_string_prefix_and_slice_use_utf16_positions() {
    const ARG0: [u8; 3] = [2, 0x16, 0x9a];
    const ARG1: [u8; 3] = [2, 0x17, 0x9a];
    const STARTS_WITH: [u8; 5] = [0x6f, 74, 0, 0, 10];
    const LENGTH: [u8; 5] = [0x6f, 75, 0, 0, 10];
    const SUBSTRING: [u8; 5] = [0x6f, 76, 0, 0, 10];
    let prefix = [&ARG0[..], &ARG1, &STARTS_WITH, &[RET]].concat();
    for (args, expected) in [
        ("File File", 1),
        ("File Fi", 1),
        ("File fi", 0),
        ("Fi File", 0),
    ] {
        let emu = enter_with_args(false, &io_main(false, &prefix), args);
        assert_eq!(emu.current_thread().exit_value, Some(expected));
    }
    let take = |start, length| {
        let code = [
            &ARG0[..],
            &[LDC_I4_S, start, LDC_I4_S, length],
            &SUBSTRING,
            &[0x25, 0x28, 56, 0, 0, 10], // Write the substring, then return its length.
            &LENGTH,
            &[RET],
        ]
        .concat();
        enter_with_args(true, &io_main(true, &code), "A🦀Z")
    };
    let emu = take(1, 2);
    assert_eq!(emu.emulated_stdout, "🦀".as_bytes());
    assert_eq!(emu.current_thread().exit_value, Some(2));
    assert_eq!(take(4, 0).current_thread().exit_value, Some(0));
    assert!(take(3, 2).api_policy.stopped());
    assert!(take(0xff, 1).api_policy.stopped());
}

#[test]
fn managed_path_combine_preserves_windows_path_text() {
    let code = [
        2, 0x16, 0x9a, 2, 0x17, 0x9a, 0x28, 19, 0, 0, 10, // Combine(args[0], args[1])
        2, 0x18, 0x9a, 0x28, 15, 0, 0, 10, RET, // == args[2]
    ];
    let image = io_main(false, &code);
    for args in [
        r"C:\tmp 🦀.txt C:\tmp\🦀.txt",
        r"C:\dir child C:\dir\child",
        r"C:\dir\ child C:\dir\child",
        r"C:/dir/ ../child C:/dir/../child",
        r"C: child C:child",
        r"C:\dir D:leaf D:leaf",
        r"C:\dir \root \root",
        r#""" leaf leaf"#,
        r#"dir "" dir"#,
    ] {
        assert_eq!(
            enter_with_args(false, &image, args)
                .current_thread()
                .exit_value,
            Some(1),
            "{args}"
        );
    }
    let null = io_main(false, &[0x14, 0x14, 0x28, 19, 0, 0, 10, 0x26, 0x16, RET]);
    assert!(enter(false, &null).api_policy.stopped());
}

#[test]
fn managed_path_results_bound_generated_strings_and_length() {
    // Drop each result. A loop still consumes the invocation's text allowance.
    let combine = [2, 0x16, 0x9a, 0x25, 0x28, 19, 0, 0, 10, 0x26];
    let run = |n: i32, arg: &str| {
        let mut code = vec![0x20]; // ldc.i4 count
        code.extend(n.to_le_bytes());
        code.extend(combine);
        code.extend([0x17, 0x59, 0x25, 0x2d, 0xf1, 0x26]); // decrement and branch back to combine
        code.extend([LDC_I4_S, 42, RET]);
        enter_with_args(false, &io_main(false, &code), arg)
    };
    assert_eq!(run(128, "a").current_thread().exit_value, Some(42));
    assert!(run(129, "a").api_policy.stopped());
    assert!(run(1, "invalid|name").api_policy.stopped());
    assert!(run(1, &"a".repeat(16384)).api_policy.stopped());
}

fn run_guest_io(is64: bool, code: &[u8], args: &str, root: &Path) -> Emu {
    let (mut emu, base) = prepare_clr(is64);
    emu.init_file_system_with_mappings(
        Some(root.join("guest")),
        vec![(r"C:\mapped.bin".try_into().unwrap(), root.join("source"))],
    )
    .unwrap();
    emu.cfg.cwd_path = r"C:\work".into();
    emu.cfg.arguments = args.to_owned();
    emu.base = base;
    assert!(emu.maps.write_bytes(base, &io_main(is64, code)));
    emu.set_api_mode(ApiMode::Strict);
    invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
    emu
}

#[test]
fn managed_directory_calls_use_the_guest_namespace() {
    const EXISTS: &[u8] = &[2, 0x16, 0x9a, 0x28, 21, 0, 0, 10, RET];
    let create = [&[2, 0x16, 0x9a, 0x28, 22, 0, 0, 10, 0x26][..], EXISTS].concat();
    for is64 in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("source"), b"protected").unwrap();
        let run = |code: &[u8], path: &str| run_guest_io(is64, code, path, root);
        for path in [r"C:\mapped.bin", r"C:\missing", r#""""#] {
            assert_eq!(run(EXISTS, path).current_thread().exit_value, Some(0));
        }
        let null = [0x14, 0x28, 21, 0, 0, 10, RET];
        assert_eq!(run(&null, "").current_thread().exit_value, Some(0));
        for path in [r"sub\deep\", r"C:/WORK/./SUB/deep"] {
            assert_eq!(run(&create, path).current_thread().exit_value, Some(1));
        }
        assert!(root.join("guest/c/work/sub/deep").is_dir());
        let check_name = [
            2, 0x16, 0x9a, 0x28, 22, 0, 0, 10, 0x6f, 24, 0, 0, 10, 2, 0x17, 0x9a, 0x28, 15, 0, 0,
            10, RET,
        ];
        assert_eq!(
            run(&check_name, r"sub/./deep C:\work\sub\deep")
                .current_thread()
                .exit_value,
            Some(1)
        );
        for path in [
            r"C:\mapped.bin",
            r"C:\mapped.bin\child",
            r"C:\aux",
            r"C:\bad:stream",
            r"\\unc\share",
            r"Z:\absent",
            r#""""#,
        ] {
            assert!(run(&create, path).api_policy.stopped(), "{path}");
        }
        let mut bad = create.clone();
        bad[4] = 23;
        assert!(run(&bad, r"C:\invalid").api_policy.stopped());
        assert!(!root.join("guest/c/invalid").exists());
        assert_eq!(fs::read(root.join("source")).unwrap(), b"protected");
        assert!(
            enter_with_args(is64, &io_main(is64, &create), "missing")
                .api_policy
                .stopped()
        );
    }
}

#[test]
fn managed_directory_delete_is_limited_to_guest_created_entries() {
    const CREATE: &[u8] = &[2, 0x16, 0x9a, 0x28, 22, 0, 0, 10, 0x26];
    const WRITE: &[u8] = &[2, 0x17, 0x9a, 0x17, 0x8d, 5, 0, 0, 1, 0x28, 26, 0, 0, 10];
    const DELETE: &[u8] = &[2, 0x18, 0x9a, 0x17, 0x28, 55, 0, 0, 10];
    const EXISTS: &[u8] = &[2, 0x18, 0x9a, 0x28, 21, 0, 0, 10, RET];
    for is64 in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        let parent = root.join("guest/c/work");
        fs::create_dir_all(&parent).unwrap();
        fs::write(root.join("source"), b"mapped").unwrap();
        fs::write(parent.join("keep.txt"), b"original").unwrap();
        let run = |code: &[u8], args: &str| run_guest_io(is64, code, args, root);
        let full = [CREATE, WRITE, DELETE, EXISTS].concat();
        let success = run(&full, r"new\sub new\sub\test.bin NEW");
        assert_eq!(success.current_thread().exit_value, Some(0));
        assert!(!parent.join("new").exists());
        let mut nonrecursive = DELETE.to_vec();
        nonrecursive[3] = 0x16;
        let empty = [CREATE, &nonrecursive, EXISTS].concat();
        assert_eq!(
            run(&empty, "folder none folder")
                .current_thread()
                .exit_value,
            Some(0)
        );
        assert!(!parent.join("folder").exists());
        let populated = [CREATE, WRITE, &nonrecursive, EXISTS].concat();
        assert!(
            run(&populated, r"folder folder\data folder")
                .api_policy
                .stopped()
        );
        assert_eq!(fs::read(parent.join("folder/data")).unwrap(), [0]);
        // A later invocation cannot remove even a known previously created path.
        for args in [
            r"folder folder\other folder",
            r"scratch scratch\data .",
            r"scratch scratch\data ..",
            r"scratch scratch\data C:\mapped.bin",
        ] {
            assert!(run(&full, args).api_policy.stopped());
        }
        assert!(parent.join("folder/data").is_file());
        assert_eq!(fs::read(parent.join("keep.txt")).unwrap(), b"original");
        assert_eq!(fs::read(root.join("source")).unwrap(), b"mapped");
        #[cfg(unix)]
        {
            symlink(root, parent.join("link")).unwrap();
            assert!(
                run(&full, r"link\new link\new\data link\new")
                    .api_policy
                    .stopped()
            );
            assert!(!root.join("new").exists());
        }
    }
}

#[test]
fn managed_reader_returns_short_arrays_and_file_output_stays_in_the_guest() {
    let code = [
        2, 0x17, 0x9a, // target
        2, 0x16, 0x9a, 0x28, 1, 0, 0, 10, 0x73, 2, 0, 0,
        10, // new BinaryReader(File.OpenRead(source))
        LDC_I4_S, 42, 0x6f, 25, 0, 0, 10, 0x25, 0x0b, // ReadBytes(42), keep local copy
        0x28, 26, 0, 0, 10, 7, 0x8e, 0x69, RET, // WriteAllBytes then return bytes.Length
    ];
    for is64 in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("source"), b"a\0bc").unwrap();
        fs::create_dir_all(root.join("guest/c/out")).unwrap();
        let run = |n: u8, target: &str| {
            let mut body = code;
            body[17] = n;
            run_guest_io(is64, &body, &format!(r"C:\mapped.bin {target}"), root)
        };
        let path = root.join("guest/c/out/data.bin");
        for (request, expected) in [(42, 4), (2, 2), (0, 0)] {
            let emu = run(request, r"C:\out\data.bin");
            assert_eq!(emu.current_thread().exit_value, Some(expected));
            assert_eq!(fs::read(&path).unwrap(), &b"a\0bc"[..expected as usize]);
        }
        assert!(run(255, r"C:\out\data.bin").api_policy.stopped()); // -1
        for path in [
            r"C:\mapped.bin",
            r"C:\missing\file",
            r"C:\out",
            r"C:\out\nul",
            r"C:\out\file:stream",
            r"\\host\share\x",
        ] {
            assert!(run(2, path).api_policy.stopped(), "{path}");
        }
        assert_eq!(fs::read(root.join("source")).unwrap(), b"a\0bc");
    }
}

#[test]
fn managed_path_leaf_and_concatenation_follow_string_semantics() {
    // Concat(GetFileNameWithoutExtension(args[0]), null, args[1]) == args[2]
    let code = [
        2, 0x16, 0x9a, 0x28, 27, 0, 0, 10, 0x14, 2, 0x17, 0x9a, 0x28, 28, 0, 0, 10, 2, 0x18, 0x9a,
        0x28, 15, 0, 0, 10, RET,
    ];
    let image = io_main(false, &code);
    for args in [
        r"C:\dir.ext\multi.name.dll -42 multi.name-42",
        "leaf. x leafx",
        ".hidden x x",
        "C:leaf x leafx",
        "dir.ext/ x x",
        "a/b/雪 z 雪z",
    ] {
        assert_eq!(
            enter_with_args(false, &image, args)
                .current_thread()
                .exit_value,
            Some(1),
            "{args}"
        );
    }
}

#[test]
fn managed_reader_decodes_seven_bit_byte_lengths_and_utf8() {
    let code = [
        2, 0x16, 0x9a, 0x28, 1, 0, 0, 10, 0x73, 2, 0, 0, 10, 0x6f, 29, 0, 0, 10, 2, 0x17, 0x9a,
        0x28, 15, 0, 0, 10, RET,
    ];
    let temp = tempdir().unwrap();
    let run = |input: &[u8], expected: &str| {
        fs::write(temp.path().join("source"), input).unwrap();
        run_guest_io(
            false,
            &code,
            &format!(r#"C:\mapped.bin "{expected}""#),
            temp.path(),
        )
    };
    let long = "雪".repeat(43);
    for (bytes, expected) in [
        (vec![0], ""),
        (vec![1, 0xff], "�"),
        ([&[0x81, 1][..], long.as_bytes()].concat(), long.as_str()),
    ] {
        assert_eq!(run(&bytes, expected).current_thread().exit_value, Some(1));
    }
    for invalid in [&[0x80][..], &[0x80; 5], &[0xff; 5], &[3, 1, 2]] {
        assert!(run(invalid, "x").api_policy.stopped(), "{invalid:?}");
    }
}

#[test]
fn managed_stopwatch_uses_instance_state_and_guest_time() {
    const NEW: &[u8] = &[0x73, 30, 0, 0, 10];
    const START: &[u8] = &[0x25, 0x6f, 31, 0, 0, 10];
    const STOP: &[u8] = &[0x25, 0x6f, 32, 0, 0, 10];
    const ELAPSED: &[u8] = &[0x6f, 33, 0, 0, 10, 0x69, RET];
    const RUNNING: &[u8] = &[0x6f, 34, 0, 0, 10, RET];
    for (parts, expected) in [
        (vec![NEW, RUNNING], 0),
        (vec![NEW, START, STOP, STOP, RUNNING], 0),
        (vec![NEW, START, NEW, START, STOP, &[0x26], RUNNING], 1),
        (vec![NEW, START, START, RUNNING], 1),
        (vec![NEW, START, STOP, ELAPSED], 0),
    ] {
        let emu = enter(false, &io_main(false, &parts.concat()));
        assert_eq!(
            emu.current_thread().exit_value,
            Some(expected),
            "{parts:x?}"
        );
    }
    // The guest clock charges a microsecond per instruction. Work while
    // stopped does not count towards elapsed milliseconds.
    // Each iteration costs five IL steps, plus a push and pop for the loop counter.
    let delay = |n| [LDC_I4_S, n, 0, 0x17, 0x59, 0x25, 0x2d, 0xfa, 0x26];
    let timed = [
        NEW,
        START,
        &delay(120),
        STOP,
        &delay(40),
        START,
        &delay(90),
        ELAPSED,
    ]
    .concat();
    let image = io_main(false, &timed);
    assert_eq!(enter(false, &image).current_thread().exit_value, Some(1));
    let paused = [
        NEW,
        START,
        &delay(120),
        STOP,
        &delay(100),
        START,
        &delay(8),
        ELAPSED,
    ]
    .concat();
    assert_eq!(
        enter(false, &io_main(false, &paused))
            .current_thread()
            .exit_value,
        Some(0)
    );
    let invalid = [&[0x14][..], START, RUNNING].concat();
    assert!(enter(false, &io_main(false, &invalid)).api_policy.stopped());
}

#[test]
fn managed_directory_name_distinguishes_a_leaf_from_a_root() {
    const PARENT: &[u8] = &[2, 0x16, 0x9a, 0x28, 35, 0, 0, 10];
    let equals = [PARENT, &[2, 0x17, 0x9a, 0x28, 15, 0, 0, 10, RET]].concat();
    let blank = [PARENT, &[0x28, 36, 0, 0, 10, RET]].concat();
    let null = [PARENT, &[0x14, 0x28, 15, 0, 0, 10, RET]].concat();
    let run = |code: &[u8], args: &str| {
        enter_with_args(false, &io_main(false, code), args)
            .current_thread()
            .exit_value
    };
    for args in [
        r#"leaf """#,
        r"C:\leaf C:\",
        r"dir/sub/leaf dir\sub",
        r"dir\ dir",
        r"C:name C:",
    ] {
        assert_eq!(run(&equals, args), Some(1), "{args}");
    }
    assert_eq!(run(&null, r"C:\"), Some(1));
    assert_eq!(run(&null, "leaf"), Some(0));
    assert_eq!(run(&blank, "leaf"), Some(1));
    assert_eq!(run(&blank, "dir/leaf"), Some(0));
    let white = [2, 0x16, 0x9a, 0x28, 36, 0, 0, 10, RET];
    assert_eq!(run(&white, "\" \t\u{2003}\""), Some(1));
}

#[test]
fn managed_date_time_static_values_advance_with_the_guest_clock() {
    let code = [
        0x28, 37, 0, 0, 10, 0x80, 1, 0, 0, 4, // LastTime = DateTime.Now
        0x7e, 1, 0, 0, 4, 0x28, 37, 0, 0, 10, 0x28, 38, 0, 0, 10,
        RET, // LastTime < DateTime.Now
    ];
    for is64 in [false, true] {
        let run = |op: &[u8]| enter(is64, &io_main(is64, op));
        assert_eq!(run(&code).current_thread().exit_value, Some(1));
        let mut same = code;
        same[15..20].copy_from_slice(&code[10..15]);
        assert_eq!(run(&same).current_thread().exit_value, Some(0));
        let mut wrong = code;
        wrong[1] = 39;
        assert!(run(&wrong).api_policy.stopped());
        assert!(
            run(&[0x16, 0x80, 1, 0, 0, 4, 0x16, RET])
                .api_policy
                .stopped()
        );
    }
}

#[test]
fn managed_process_creation_queues_only_guest_images() {
    let setup = [
        0x73, 40, 0, 0, 10, // new ProcessStartInfo
        0x25, 2, 0x16, 0x9a, 0x6f, 41, 0, 0, 10, // FileName
        0x25, 2, 0x17, 0x9a, 0x6f, 42, 0, 0, 10, // WorkingDirectory
        0x25, 2, 0x18, 0x9a, 2, 0x28, 47, 0, 0, 10, 0x6f, 43, 0, 0, 10, // Arguments
        0x25, 0x16, 0x6f, 44, 0, 0, 10, // UseShellExecute = false
        0x28, 45, 0, 0, 10, // Process.Start(info)
    ];
    let code = [setup.as_slice(), &[0x26, LDC_I4_S, 42, RET]].concat();
    for is64 in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("source"), b"invalid").unwrap();
        fs::create_dir_all(root.join("guest/c/work")).unwrap();
        let loader = if is64 { LOADER64 } else { LOADER32 };
        fs::write(root.join("guest/c/work/child.exe"), loader).unwrap();
        let args = r"C:\work\child.exe C:\work ,";
        let emu = run_guest_io(is64, &code, args, root);
        assert_eq!(emu.current_thread().exit_value, Some(42));
        assert!(emu.handle_management.child(0x10000).is_none());
        for bad in [
            r"C:\mapped.bin C:\work ,",
            r"C:\work\child.exe C:\missing ,",
            r"C:\missing.exe C:\work ,",
        ] {
            let failed = run_guest_io(is64, &code, bad, root);
            assert!(failed.api_policy.stopped());
            assert!(failed.handle_management.child(0x10000).is_none());
        }
        // Exactly enough managed steps to enter WaitForExit. No instructions
        // remain for the child, and a pending image cannot report an exit.
        let wait = [setup.as_slice(), &[0x6f, 46, 0, 0, 10, LDC_I4_S, 42, RET]].concat();
        let (mut emu, base) = prepare_clr(is64);
        emu.init_file_system(Some(root.join("guest"))).unwrap();
        emu.cfg.arguments = args.into();
        emu.cfg.max_instructions = Some(23);
        emu.base = base;
        assert!(emu.maps.write_bytes(base, &io_main(is64, &wait)));
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert!(emu.api_policy.stopped());
        assert_eq!(emu.cfg.max_instructions, Some(23));
        let child = emu.handle_management.child(0x10000).unwrap();
        assert_eq!(child.pending_image.as_deref(), Some(loader));
        assert_eq!(child.exit_code, None);
        assert_eq!(child.directory, r"C:\work");
        assert_eq!(
            child.command_line,
            r#""C:\work\child.exe" C:\work\child.exe,C:\work,,"#
        );
    }
}

#[test]
fn managed_exit_handlers_receive_the_domain_and_event_args() {
    let code = [
        0x28, 48, 0, 0, 10, 0x14, 0xfe, 6, 2, 0, 0, 6, 0x73, 49, 0, 0, 10, 0x6f, 50, 0, 0, 10,
        LDC_I4_S, 42, RET,
    ];
    for is64 in [false, true] {
        let mut data = io_main(is64, &code);
        // Reject null arguments and a null sender. Both branches reach an invalid pop.
        tiny(
            &mut data,
            ON_EXIT,
            &[2, 0x2c, 4, 3, 0x2c, 1, RET, 0x26, RET],
        );
        let ok = enter(is64, &data);
        assert_eq!(ok.current_thread().exit_value, Some(42));
        tiny(&mut data, ON_EXIT, &[0x26, RET]);
        assert!(enter(is64, &data).api_policy.stopped());
        tiny(&mut data, ON_EXIT, &[0x2b, 0xfe]);
        assert!(enter(is64, &data).api_policy.stopped());
    }
}

#[test]
fn managed_select_invokes_a_bound_guest_method_during_join() {
    let code = [
        0x14, 2, 0x73, 3, 0, 0, 6, 0xfe, 6, 4, 0, 0, 6, 0x73, 52, 0, 0, 10, 0x28, 3, 0, 0, 43,
        0x28, 54, 0, 0, 10, 2, 0x16, 0x9a, 0x25, 0x25, 0x28, 28, 0, 0, 10, 0x28, 15, 0, 0, 10, RET,
    ];
    for is64 in [false, true] {
        let mut data = io_main(is64, &code);
        let ok = enter_with_args(is64, &data, "example");
        assert_eq!(ok.current_thread().exit_value, Some(1));
        let other = enter_with_args(is64, &data, "example more");
        assert_eq!(other.current_thread().exit_value, Some(0));
        tiny(&mut data, TRANSFORM, &[0x26, RET]);
        assert!(enter_with_args(is64, &data, "example").api_policy.stopped());
        // Constructing and dropping the projection must leave the selector unevaluated.
        let mut lazy = code[..23].to_vec();
        lazy.extend_from_slice(&[0x26, 0x26, 0x17, RET]);
        let mut data = io_main(is64, &lazy);
        tiny(&mut data, TRANSFORM, &[0x26, RET]);
        assert_eq!(
            enter_with_args(is64, &data, "example")
                .current_thread()
                .exit_value,
            Some(1)
        );
        tiny(&mut data, CONSTRUCT, &[0x26, RET]);
        assert!(enter_with_args(is64, &data, "example").api_policy.stopped());
    }
}

#[test]
fn managed_execution_shares_instruction_and_time_limits_across_the_invocation() {
    const LDC_I4: u8 = 0x20;
    const LDC_I4_1: u8 = 0x17;
    const SUB: u8 = 0x59;
    const DUP: u8 = 0x25;
    const BRTRUE_S: u8 = 0x2d;
    let countdown = |iterations: u32| {
        let mut code = vec![LDC_I4];
        code.extend(iterations.to_le_bytes());
        // Decrement until zero, then return the remaining counter.
        code.extend([LDC_I4_1, SUB, DUP, BRTRUE_S, (-5i8) as u8, RET]);
        image(true, false, &code)
    };
    let run = |is64, bytes: &[u8], limit, timeout, success: bool| {
        let (mut emu, base) = prepare_clr(is64);
        emu.base = base;
        emu.cfg.max_instructions = limit;
        emu.cfg.timeout_secs = timeout;
        emu.set_api_mode(ApiMode::Strict);
        assert!(emu.maps.write_bytes(base, bytes));
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert_eq!(
            emu.process_terminated, success,
            "limit={limit:?} timeout={timeout:?}"
        );
        assert_eq!(emu.api_policy.stopped(), !success);
        emu.current_thread().exit_value
    };
    for (count, limit, finished) in [
        (80_000, None, true),
        (80_000, Some(8192), false),
        (200_000, None, false),
    ] {
        let exit = run(true, &countdown(count), limit, None, finished);
        assert_eq!(
            exit,
            finished.then_some(0),
            "iterations={count} limit={limit:?}"
        );
    }

    // .cctor returns, Main calls Get, Get loads 42 and returns, Main returns.
    let mut bytes = image(false, false, &[0x28, 3, 0, 0, 6, RET]);
    metadata(&mut bytes[METADATA..METHOD], StaticFields::OnProgram);
    tiny(&mut bytes, INIT, &[RET]);
    tiny(&mut bytes, GET, &[LDC_I4_S, 42, RET]);
    for (limit, timeout, success) in [(4, None, false), (5, None, true), (5, Some(0.0), false)] {
        let exit = run(false, &bytes, Some(limit), timeout, success);
        assert_eq!(exit, success.then_some(42));
    }
}
