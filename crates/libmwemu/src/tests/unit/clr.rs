use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;

use goblin::pe::header::{
    DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{
    MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
    SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64,
};
use rs_header::pe::shared::IMAGE_DIRECTORY_ENTRY_DOTNET_HDR;
use tempfile::{NamedTempFile, tempdir};

use crate::ApiMode;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::tests::helpers::{
    LOADER32, LOADER64, call_winapi_export as call, invoke_winapi_export, prepare_winapi,
    register_single_export,
};
use crate::winapi::environment_store::Environment;
use crate::windows::constants::errors::ERROR_INVALID_WINDOW_HANDLE;
use crate::windows::constants::memory::LIBS64_MIN;

const NT_HEADER: usize = 0x80;
const CLI: usize = 0x200;
const CLI_SIZE: usize = 72;
const METADATA: usize = 0x300;
const TABLES: usize = 0x80;
const STRINGS: usize = 0x370;
const BLOBS: usize = 0x790;
const METHOD: usize = 0xbe0;
const INIT: usize = METHOD + 64;
const GET: usize = INIT + 64;
const METHOD_TOKEN: u32 = 0x0600_0001;
const IMAGE_SIZE: usize = 0x1000;
const FAT_HEADER: usize = 12;
const LDC_I4_S: u8 = 0x1f;
const RET: u8 = 0x2a;

fn word(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn dword(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[derive(Clone, Copy)]
enum StaticFields {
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
    let strings = b"\0Main\0<Module>\0Program\0.cctor\0Value\0Other\0";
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
    let has_field = !matches!(fields, StaticFields::None);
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
    dword(&mut image, CLI + 16, 1);
    dword(&mut image, CLI + 20, METHOD_TOKEN);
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

fn enter(is64: bool, image: &[u8]) -> Emu {
    enter_with_args(is64, image, "")
}

fn enter_with_args(is64: bool, image: &[u8], arguments: &str) -> Emu {
    let (mut emu, base) = prepare_winapi(is64);
    emu.base = base;
    emu.cfg.arguments = arguments.to_string();
    assert!(emu.maps.write_bytes(base, image));
    emu.set_api_mode(ApiMode::Strict);
    invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
    emu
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
        (CLI + 20, METHOD_TOKEN + 1),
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
    let (mut emu, base) = prepare_winapi(true);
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
    const TYPES: [(&str, &str); 25] = [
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
    ];
    let tables = &mut data[TABLES..STRINGS];
    tables.fill(0);
    tables[4] = 2;
    let mut pos = 24;
    for (id, count) in [
        (0, 1),
        (1, TYPES.len()),
        (2, 2),
        (4, 1),
        (6, 4),
        (10, METHODS.len()),
        (17, 1),
        (27, 1),
        (35, 2),
        (43, 3),
    ] {
        tables[8 + id / 8] |= 1 << (id % 8);
        dword(tables, pos, count as u32);
        pos += 4;
    }
    pos += 10;
    for (namespace, ty) in TYPES {
        word(tables, pos, if namespace == "System.Linq" { 10 } else { 6 });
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
        signature(&[7, 5, 18, 9, 29, 5, 18, 17, 29, 5, 0x11, 53]),
    );
    pos += 2;
    word(tables, pos, signature(&[21, 18, 101, 2, 14, 14]));
    pos += 2;
    for assembly in ["mscorlib", "System.Core"] {
        word(tables, pos + 14, name(assembly));
        pos += 20;
    }
    for argument in [5, 8] {
        word(tables, pos, 25); // MemberRef 12
        word(tables, pos + 2, signature(&[0x0a, 1, argument]));
        pos += 4;
    }
    word(tables, pos, 107); // MemberRef 53
    word(tables, pos + 2, signature(&[10, 2, 14, 14]));
    assert!(strings.len() <= BLOBS - STRINGS);
    data[STRINGS..STRINGS + strings.len()].copy_from_slice(&strings);
    data[BLOBS..BLOBS + blobs.len()].copy_from_slice(&blobs);
    dword(data, 40, strings.len() as u32);
    dword(data, 60, blobs.len() as u32);
    tiny(&mut image, ON_EXIT, &[RET]);
    tiny(&mut image, CONSTRUCT, &[2, 0x28, 51, 0, 0, 10, RET]);
    tiny(&mut image, TRANSFORM, &[3, 3, 3, 0x28, 28, 0, 0, 10, RET]);
    image
}

const ON_EXIT: usize = CLI + 0x50;
const CONSTRUCT: usize = ON_EXIT + 64;
const TRANSFORM: usize = CONSTRUCT + 64;

fn read_guest(is64: bool, operations: &[u8], path: &str, contents: &[u8]) -> Emu {
    let temp = tempdir().unwrap();
    let backing = temp.path().join("backing.dat");
    fs::write(&backing, contents).unwrap();
    let root = temp.path().join("guest");
    fs::create_dir_all(root.join("c/sub")).unwrap();
    fs::write(root.join("c/data.bin"), [99]).unwrap();
    let (mut emu, base) = prepare_winapi(is64);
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
    let (mut emu, base) = prepare_winapi(false);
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
        let (mut emu, base) = prepare_winapi(is64);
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
            let (mut emu, base) = prepare_winapi(is64);
            emu.set_seed(42);
            emu.base = base;
            emu.cfg.arguments = expected.to_string();
            assert!(emu.maps.write_bytes(base, &io_main(is64, code)));
            emu.set_api_mode(ApiMode::Strict);
            invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
            emu
        };
        let (mut reference, addr) = prepare_winapi(is64);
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
    let (mut emu, base) = prepare_winapi(is64);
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
        let child = emu.handle_management.child(0x10000).unwrap();
        assert_eq!(child.pending_image.as_deref(), Some(loader));
        assert_eq!(child.exit_code, None);
        assert_eq!(child.directory, r"C:\work");
        assert_eq!(
            child.command_line,
            r#""C:\work\child.exe" C:\work\child.exe,C:\work,,"#
        );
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
        let (mut emu, base) = prepare_winapi(is64);
        emu.init_file_system(Some(root.join("guest"))).unwrap();
        emu.cfg.arguments = args.into();
        emu.cfg.max_instructions = Some(23);
        emu.base = base;
        assert!(emu.maps.write_bytes(base, &io_main(is64, &wait)));
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert!(emu.api_policy.stopped());
        assert_eq!(emu.cfg.max_instructions, Some(23));
        assert_eq!(
            emu.handle_management.child(0x10000).unwrap().exit_code,
            None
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
fn managed_budget_is_shared_by_the_whole_invocation() {
    // .cctor returns, Main calls Get, Get loads 42 and returns, Main returns.
    let mut bytes = image(false, false, &[0x28, 3, 0, 0, 6, RET]);
    metadata(&mut bytes[METADATA..METHOD], StaticFields::OnProgram);
    tiny(&mut bytes, INIT, &[RET]);
    tiny(&mut bytes, GET, &[LDC_I4_S, 42, RET]);
    for (limit, timeout, success) in [(4, None, false), (5, None, true), (5, Some(0.0), false)] {
        let (mut emu, base) = prepare_winapi(false);
        emu.base = base;
        emu.cfg.max_instructions = Some(limit);
        emu.cfg.timeout_secs = timeout;
        assert!(emu.maps.write_bytes(base, &bytes));
        emu.set_api_mode(ApiMode::Strict);
        invoke_winapi_export(&mut emu, "mscoree.dll", "_CorExeMain");
        assert_eq!(emu.process_terminated, success);
        assert_eq!(emu.api_policy.stopped(), !success);
    }
}
