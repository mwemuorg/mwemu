use std::{fs, process, slice};

use goblin::pe::header::{COFF_MACHINE_X86, COFF_MACHINE_X86_64};
use itertools::iproduct;
use minidump::format::VS_FFI_SIGNATURE;
use rs_header::pe::export_index::{ExportIndexData, ExportTarget, NamedExport};
use tempfile::{Builder, tempdir};

use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::emu::object_handle::FileHandle;
use crate::maps::mem64::Permission;
use crate::tests::helpers::{
    self, call_winapi_export as call, call_winapi_import, prepare_winapi as prepare,
    roundtrip_snapshot,
};
use crate::threading::scheduler::ThreadScheduler;
use crate::winapi::common::guest_files::{self, GuestFileRead};
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::common::strings::{self, encode_text};
use crate::winapi::common::wait;
use crate::winapi::policy::{ApiDisposition, ApiMode, ApiStopReason};
use crate::winapi::{helper, registry_store};
use crate::windows::constants::controls::{
    BI_RLE4, BI_RLE8, BITMAPINFOHEADER, PM_REMOVE, USER_TIMER_MINIMUM, WM_APP, WM_COMMAND,
    WM_INITDIALOG, WM_NEXTDLGCTL, WM_QUIT, WM_TIMER,
};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::memory::{PAGE_READONLY, SEC_COMMIT};
use crate::windows::constants::nls::{CP_IBM437, CP_UTF8, CP_WINDOWS_1252, EN_US_LOCALE};
use crate::windows::constants::process::*;
use crate::windows::constants::security::{DELETE, GENERIC_READ, GENERIC_WRITE, SYNCHRONIZE};
use crate::windows::constants::shell::*;
use crate::windows::structures::{VS_FIXEDFILEINFO, VS_VERSIONINFO};
use crate::{emu_aarch64, emu32, emu64};

const MARKER: u32 = 0xcccc_cccc;

const FILE_EXPORT_BASE: u64 = 0x0500_0000;
const FILE_PROVIDER_CODE: u64 = 0x0510_0000;
const FILE_EXPORT_NAMES: [&str; 8] = [
    "NtOpenFile",
    "NtQueryInformationFile",
    "NtReadFile",
    "NtWriteFile",
    "NtCreateSection",
    "NtMapViewOfSection",
    "NtUnmapViewOfSection",
    "NtClose",
];
const FILE_API_STRIDE: u64 = 32;
const FILE_CONTENT: &[u8] = b"data from the guest file provider";
const FILE_TOKEN: u64 = 0xdead;
const SECTION_TOKEN: u64 = 0xbeef;

#[derive(Clone, Copy, PartialEq)]
enum FileProvider {
    Complete,
    InterruptRead,
    NoDataSection,
    AccessDenied,
    Empty,
    MissingSize,
}

fn file_provider(is64: bool, mode: FileProvider, expected_share: u32) -> (Emu, u64) {
    let (mut emu, data) = prepare(is64);
    for (name, base) in [
        ("ntdll.text", FILE_EXPORT_BASE),
        ("file_provider", FILE_PROVIDER_CODE),
    ] {
        emu.maps
            .create_map(name, base, 4096, Permission::READ_WRITE_EXECUTE)
            .unwrap();
    }
    let mut exports = ExportIndexData {
        export_base: 1,
        number_of_functions: FILE_EXPORT_NAMES.len() as u32,
        ordinal_targets: Vec::new(),
        named_exports: Vec::new(),
    };
    for (i, name) in FILE_EXPORT_NAMES.iter().enumerate() {
        let rva = FILE_API_STRIDE * (i + 1) as u64;
        let export = FILE_EXPORT_BASE + rva;
        let callback = FILE_PROVIDER_CODE + rva;
        // Each export jumps to a guest callback. The test supplies its result before RET.
        emu.maps.write_byte(export, 0xe9);
        emu.maps
            .write_dword(export + 1, (callback - (export + 5)) as u32);
        emu.maps.write_byte(callback, 0xc3);
        exports
            .ordinal_targets
            .push(Some(ExportTarget::Direct { rva: rva as u32 }));
        exports.named_exports.push(NamedExport {
            name: (*name).into(),
            ordinal_index: i as u32,
        });
    }
    helpers::register_export_module(&mut emu, "ntdll.dll", FILE_EXPORT_BASE, exports);
    let original_pc = FILE_PROVIDER_CODE + 1024;
    emu.regs_mut().rip = original_pc;
    emu.maps.write_byte(original_pc, 0x90);
    emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
        let Some(i) = pc
            .checked_sub(FILE_PROVIDER_CODE)
            .and_then(|rva| rva.checked_div(FILE_API_STRIDE))
            .and_then(|i| i.checked_sub(1))
        else {
            return true;
        };
        let Some(api) = FILE_EXPORT_NAMES.get(i as usize) else {
            return true;
        };
        let arg = |index: usize| {
            if is64 && index < 4 {
                [emu.regs().rcx, emu.regs().rdx, emu.regs().r8, emu.regs().r9][index]
            } else {
                read_pointer(emu, emu.sp() + (index as u64 + 1) * pointer_size(emu)).unwrap()
            }
        };
        match *api {
            "NtOpenFile" => {
                let (file, object, share) = (arg(0), arg(2), arg(4));
                assert_eq!(share, u64::from(expected_share));
                let width = pointer_size(emu);
                let descriptor = read_pointer(emu, object + 2 * width).unwrap();
                let name = read_pointer(emu, descriptor + width).unwrap();
                assert_eq!(emu.maps.read_wide_string(name), r"\??\C:\test.bin");
                assert!(write_pointer(emu, file, FILE_TOKEN));
            }
            "NtQueryInformationFile" => {
                let (file, output, size, class) = (arg(0), arg(2), arg(3), arg(4));
                assert_eq!((file, size, class), (FILE_TOKEN, 24, 5));
                if mode != FileProvider::MissingSize {
                    let size = if mode == FileProvider::Empty {
                        0
                    } else {
                        FILE_CONTENT.len()
                    };
                    assert!(emu.maps.write_qword(output + 8, size as u64));
                }
            }
            "NtWriteFile" => {
                let (file, io, buffer, length) = (arg(0), arg(4), arg(5), arg(6));
                assert_eq!(file, FILE_TOKEN);
                assert_eq!((arg(1), arg(2), arg(3), arg(7), arg(8)), (0, 0, 0, 0, 0));
                assert_eq!(emu.maps.read_dword(buffer), Some(MARKER));
                let written = length.min(3);
                assert!(write_pointer(emu, io + pointer_size(emu), written));
                emu.maps.write_dword(data + 16, written as u32);
            }
            "NtReadFile" => {
                let (file, io, buffer, length, offset) = (arg(0), arg(4), arg(5), arg(6), arg(7));
                assert_eq!(file, FILE_TOKEN);
                if mode == FileProvider::InterruptRead {
                    emu.regs_mut().rbx = FILE_TOKEN;
                    emu.stop();
                    return false;
                }
                let offset = emu.maps.read_qword(offset).unwrap() as usize;
                // A successful short read must advance the offset and request the remainder.
                let n = (length as usize).min(7);
                assert!(
                    emu.maps
                        .write_bytes(buffer, &FILE_CONTENT[offset..offset + n])
                );
                assert!(write_pointer(emu, io + pointer_size(emu), n as u64));
                let reads = emu.maps.read_dword(data).unwrap();
                emu.maps.write_dword(data, reads + 1);
            }
            "NtCreateSection" => {
                let (output, kind, file) = (arg(0), arg(5), arg(6));
                assert_eq!((kind, file), (u64::from(SEC_COMMIT), FILE_TOKEN));
                match mode {
                    FileProvider::NoDataSection => {
                        emu.regs_mut().rax = STATUS_INVALID_PARAMETER;
                        return true;
                    }
                    FileProvider::AccessDenied => {
                        emu.regs_mut().rax = STATUS_ACCESS_DENIED;
                        return true;
                    }
                    _ => assert!(write_pointer(emu, output, SECTION_TOKEN)),
                }
            }
            "NtMapViewOfSection" => {
                let (section, base, size) = (arg(0), arg(2), arg(6));
                assert_eq!(section, SECTION_TOKEN);
                assert!(emu.maps.write_bytes(data + 256, FILE_CONTENT));
                assert!(write_pointer(emu, base, data + 256));
                assert!(write_pointer(emu, size, 512));
            }
            "NtUnmapViewOfSection" => {
                assert_eq!(arg(1), data + 256);
                emu.maps.write_dword(data + 4, 1);
            }
            "NtClose" => {
                let offset = match arg(0) {
                    FILE_TOKEN => 8,
                    SECTION_TOKEN => 12,
                    other => panic!("unexpected handle {other:#x}"),
                };
                let closes = emu.maps.read_dword(data + offset).unwrap();
                emu.maps.write_dword(data + offset, closes + 1);
            }
            _ => unreachable!(),
        }
        emu.regs_mut().rbx = 0x5678;
        emu.regs_mut().rax = STATUS_SUCCESS;
        true
    });
    (emu, data)
}

#[test]
fn write_file_accepts_a_guest_provider_handle_and_preserves_a_short_write() {
    for is64 in [false, true] {
        let (mut emu, data) = file_provider(is64, FileProvider::Complete, FILE_SHARE_READ);
        let (pc, sp) = (emu.pc(), emu.sp());
        let buffer = data + 32;
        let count = data + 48;
        emu.maps.write_dword(buffer, MARKER);
        emu.maps.write_dword(count, MARKER);
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "WriteFile",
                &[FILE_TOKEN, buffer, 4, count, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(count), Some(3));
        assert_eq!(emu.maps.read_dword(data + 16), Some(3));
        assert_eq!((emu.pc(), emu.sp()), (pc, sp));
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "WriteFile",
                &[FILE_TOKEN, 0, 4, count, 0]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(count), Some(0));
    }
}

#[test]
fn virtual_image_can_fall_back_to_file_reads_when_the_provider_rejects_data_sections() {
    for (is64, mode) in iproduct!(
        [false, true],
        [FileProvider::NoDataSection, FileProvider::AccessDenied]
    ) {
        let (mut emu, data) = file_provider(is64, mode, FILE_SHARE_READ);
        let result = guest_files::read_image_file(&mut emu, r"C:\test.bin", FILE_SHARE_READ);
        if mode == FileProvider::AccessDenied {
            assert!(matches!(
                result,
                GuestFileRead::Failed(STATUS_ACCESS_DENIED)
            ));
            assert_eq!(emu.maps.read_dword(data), Some(0));
        } else {
            assert!(matches!(result, GuestFileRead::File(bytes) if bytes == FILE_CONTENT));
            assert_ne!(emu.maps.read_dword(data), Some(0));
        }
        assert_eq!(emu.maps.read_dword(data + 8), Some(1));
        assert_eq!(emu.maps.read_dword(data + 12), Some(0));
    }
}

#[test]
fn redirected_nt_file_reads_preserve_the_caller_and_close_guest_objects() {
    for (is64, use_section) in iproduct!([false, true], [false, true]) {
        let (mut emu, data) = file_provider(is64, FileProvider::Complete, FILE_SHARE_READ);
        let pc = emu.pc();
        let sp = emu.sp();
        emu.regs_mut().rbx = 0x1234;
        let read = if use_section {
            guest_files::read_image_file
        } else {
            guest_files::read_file
        };
        let path = if is64 {
            r"\\.\C:\test.bin"
        } else {
            r"C:\test.bin"
        };
        let result = read(&mut emu, path, FILE_SHARE_READ);
        assert!(matches!(result, GuestFileRead::File(bytes) if bytes == FILE_CONTENT));
        assert_eq!((emu.pc(), emu.sp(), emu.regs().rbx), (pc, sp, 0x1234));
        assert_eq!(
            emu.maps.read_dword(data),
            Some(if use_section {
                0
            } else {
                FILE_CONTENT.len().div_ceil(7) as u32
            })
        );
        assert_eq!(emu.maps.read_dword(data + 4), Some(u32::from(use_section)));
        assert_eq!(emu.maps.read_dword(data + 8), Some(1));
        assert_eq!(emu.maps.read_dword(data + 12), Some(u32::from(use_section)));
    }
}

#[test]
fn object_type_queries_size_and_write_the_guest_string() {
    let dll = "ntdll.dll";
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let file = FileHandle::from_guest_bytes(
            r"C:\type-query".into(),
            b"guest".to_vec(),
            GENERIC_READ,
            0,
            FILE_SHARE_READ,
        );
        let handle = u64::from(emu.handle_management.insert_file_handle(file));
        let width = pointer_size(&emu);
        let header = if is64 { 104 } else { 96 };
        let required = if is64 { 120 } else { 112 };
        let returned = data + 192;
        emu.maps.write_dword(data, MARKER);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "NtQueryObject",
                &[handle, OBJECT_TYPE_INFORMATION as u64, 0, 0, returned]
            ),
            STATUS_INFO_LENGTH_MISMATCH
        );
        assert_eq!(emu.maps.read_dword(returned), Some(required as u32));
        assert_eq!(
            call(
                &mut emu,
                dll,
                "NtQueryObject",
                &[
                    handle,
                    OBJECT_TYPE_INFORMATION as u64,
                    data,
                    required - 1,
                    returned
                ]
            ),
            STATUS_INFO_LENGTH_MISMATCH
        );
        assert_eq!(emu.maps.read_dword(data), Some(MARKER));
        assert_eq!(
            call(
                &mut emu,
                dll,
                "ZwQueryObject",
                &[
                    handle,
                    OBJECT_TYPE_INFORMATION as u64,
                    data,
                    required,
                    returned
                ]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_word(data), Some(8));
        assert_eq!(emu.maps.read_word(data + 2), Some(10));
        assert_eq!(read_pointer(&emu, data + width), Some(data + header));
        assert_eq!(emu.maps.read_wide_string(data + header), "File");
        assert_eq!(
            emu.maps.read_dword(returned),
            Some(if is64 { 120 } else { 106 })
        );
        assert_eq!(call(&mut emu, dll, "NtClose", &[handle]), STATUS_SUCCESS);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "NtQueryObject",
                &[
                    handle,
                    OBJECT_TYPE_INFORMATION as u64,
                    data,
                    required,
                    returned
                ]
            ),
            STATUS_INVALID_HANDLE
        );
        let anonymous = if is64 {
            INVALID_HANDLE_VALUE_64
        } else {
            INVALID_HANDLE_VALUE_32
        };
        let section = call(
            &mut emu,
            "kernel32.dll",
            "CreateFileMappingW",
            &[anonymous, 0, 4, 0, 4096, 0],
        );
        assert_ne!(section, 0);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "NtQueryObject",
                &[section, OBJECT_TYPE_INFORMATION as u64, data, required, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_wide_string(data + header), "Section");
    }
}

#[test]
fn native_nt_file_queries_and_reads_use_the_open_handle() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let file = FileHandle::from_guest_bytes(
            r"C:\sample.bin".into(),
            b"abcde".to_vec(),
            GENERIC_READ,
            0,
            FILE_SHARE_READ,
        );
        let handle = u64::from(emu.handle_management.insert_file_handle(file));
        let (io, output, offset, buffer) = (data, data + 64, data + 128, data + 160);
        let width = pointer_size(&emu);
        let query = |emu: &mut Emu, handle, length| {
            call(
                emu,
                "ntdll.dll",
                "NtQueryInformationFile",
                &[
                    handle,
                    io,
                    output,
                    length,
                    u64::from(FILE_STANDARD_INFORMATION),
                ],
            )
        };
        assert!(write_pointer(&mut emu, io + width, u64::from(MARKER)));
        assert_eq!(query(&mut emu, handle, 23), STATUS_INFO_LENGTH_MISMATCH);
        assert_eq!(query(&mut emu, 0, 24), STATUS_INVALID_HANDLE);
        assert_eq!(read_pointer(&emu, io + width), Some(u64::from(MARKER)));
        assert_eq!(query(&mut emu, handle, 24), STATUS_SUCCESS);
        assert_eq!(read_pointer(&emu, io + width), Some(24));
        assert_eq!(emu.maps.read_qword(output + 8), Some(5));
        assert_eq!(emu.maps.read_dword(output + 16), Some(1));
        let read = |emu: &mut Emu, position| {
            call(
                emu,
                "ntdll.dll",
                "NtReadFile",
                &[handle, 0, 0, 0, io, buffer, 2, position, 0],
            )
        };
        let position = [
            handle,
            io,
            output,
            size_of::<u64>() as u64,
            FILE_POSITION_INFORMATION as u64,
        ];
        let beyond_4g = (u32::MAX as u64) + 32;
        emu.maps.write_qword(output, beyond_4g);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtSetInformationFile", &position),
            STATUS_SUCCESS
        );
        assert_eq!(read_pointer(&emu, io + width), Some(0));
        emu.maps.write_qword(output, 0);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtQueryInformationFile", &position),
            STATUS_SUCCESS
        );
        assert_eq!(
            read_pointer(&emu, io + width),
            Some(size_of::<u64>() as u64)
        );
        assert_eq!(emu.maps.read_qword(output), Some(beyond_4g));
        emu.maps.write_qword(offset, 2);
        assert_eq!(read(&mut emu, offset), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_word(buffer), Some(u16::from_le_bytes(*b"cd")));
        assert_eq!(read_pointer(&emu, io + width), Some(2));
        emu.maps.write_qword(offset, 99);
        assert_eq!(read(&mut emu, offset), STATUS_END_OF_FILE);
        assert_eq!(read_pointer(&emu, io + width), Some(0));
        emu.maps.write_qword(offset, (-2i64) as u64);
        assert_eq!(read(&mut emu, offset), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_byte(buffer), Some(b'e'));
        assert_eq!(read_pointer(&emu, io + width), Some(1));
        assert_eq!(read(&mut emu, 0), STATUS_END_OF_FILE);
        emu.maps.write_qword(offset, u64::MAX);
        assert_eq!(read(&mut emu, offset), STATUS_INVALID_PARAMETER);
        assert_eq!(read_pointer(&emu, io), Some(STATUS_END_OF_FILE));
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[handle]),
            STATUS_SUCCESS
        );
        assert_eq!(query(&mut emu, handle, 24), STATUS_INVALID_HANDLE);
    }
}

#[test]
fn nt_file_queries_distinguish_empty_files_from_missing_output() {
    for (is64, mode) in iproduct!(
        [false, true],
        [FileProvider::Empty, FileProvider::MissingSize]
    ) {
        let (mut emu, data) = file_provider(is64, mode, FILE_SHARE_READ);
        let result = guest_files::read_file(&mut emu, r"C:\test.bin", FILE_SHARE_READ);
        if mode == FileProvider::Empty {
            assert!(matches!(result, GuestFileRead::File(bytes) if bytes.is_empty()));
        } else {
            assert!(matches!(result, GuestFileRead::Failed(STATUS_FILE_INVALID)));
        }
        assert_eq!(emu.maps.read_dword(data), Some(0));
        assert_eq!(emu.maps.read_dword(data + 8), Some(1));
    }
}

#[test]
fn stopped_nt_file_callback_preserves_the_guest_frame() {
    for is64 in [false, true] {
        let (mut emu, data) = file_provider(is64, FileProvider::InterruptRead, FILE_SHARE_READ);
        let original_pc = emu.pc();
        let original_sp = emu.sp();
        assert!(matches!(
            guest_files::read_file(&mut emu, r"C:\test.bin", FILE_SHARE_READ),
            GuestFileRead::Stopped
        ));
        assert_ne!(emu.pc(), original_pc);
        assert_ne!(emu.sp(), original_sp);
        assert_eq!(emu.regs().rbx, FILE_TOKEN);
        assert!(emu.process_terminated);
        assert_eq!(emu.maps.read_dword(data + 8), Some(0));
    }
}

#[test]
fn win32_file_and_loader_ask_the_guest_provider_for_the_same_path() {
    for is64 in [false, true] {
        let (mut emu, data) = file_provider(is64, FileProvider::Complete, FILE_SHARE_READ);
        let path = data + 1024;
        let buffer = data + 512;
        let count = data + 128;
        emu.maps.write_wide_string(path, r"C:\test.bin");
        let file = call(
            &mut emu,
            "kernel32.dll",
            "CreateFileW",
            &[
                path,
                u64::from(GENERIC_READ),
                u64::from(FILE_SHARE_READ),
                0,
                OPEN_EXISTING as u64,
                FILE_ATTRIBUTE_NORMAL as u64,
                0,
            ],
        );
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "ReadFile",
                &[file, buffer, FILE_CONTENT.len() as u64, count, 0]
            ),
            1
        );
        assert_eq!(
            emu.maps
                .try_read_bytes(buffer, FILE_CONTENT.len())
                .unwrap()
                .as_ref(),
            FILE_CONTENT
        );
        assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[file]), 1);

        let (mut emu, data) = file_provider(
            is64,
            FileProvider::Complete,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
        );
        let path = data + 1024;
        emu.maps.write_wide_string(path, r"C:\test.bin");
        assert_eq!(call(&mut emu, "kernel32.dll", "LoadLibraryW", &[path]), 0);
        // The guest file exists, but its contents are not a PE image.
        assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
        assert_eq!(emu.maps.read_dword(data + 4), Some(1));
        assert_eq!(emu.maps.read_dword(data + 12), Some(1));
    }
}

#[test]
fn read_file_limits_temporary_storage_and_returns_short_reads_at_eof() {
    const CHUNK: u64 = 128;
    let contents = vec![0x42; CHUNK as usize + 7];
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let buffer = data + 256;
        let file = FileHandle::from_guest_bytes(
            r"C:\private\data.bin".into(),
            contents.clone(),
            GENERIC_READ,
            FILE_ATTRIBUTE_NORMAL as u32,
            FILE_SHARE_READ,
        );
        let handle = emu.handle_management.insert_file_handle(file) as u64;
        emu.maps.memset(buffer, 0x55, 2 * CHUNK as usize);
        emu.maps.max_alloc_size = CHUNK;
        for expected in [contents.len() as u32, 0] {
            assert_eq!(
                call(
                    &mut emu,
                    "kernel32.dll",
                    "ReadFile",
                    &[handle, buffer, 2 * CHUNK, data, 0]
                ),
                1
            );
            assert_eq!(emu.maps.read_dword(data), Some(expected));
            assert_eq!(
                emu.maps.read_bytes(buffer, contents.len()).as_ref(),
                contents.as_slice()
            );
            assert_eq!(
                emu.maps.read_byte(buffer + contents.len() as u64),
                Some(0x55)
            );
        }
    }
}

#[test]
fn read_only_guest_file_shares_bytes_with_section_without_moving_the_cursor() {
    let library = "kernel32.dll";
    let contents = b"mapped file data";
    for is64 in [false, true] {
        let (mut emu, buffer) = prepare(is64);
        let count = buffer + 64;
        let file = FileHandle::from_guest_bytes(
            r"C:\private\data.bin".into(),
            contents.to_vec(),
            GENERIC_READ,
            FILE_ATTRIBUTE_NORMAL as u32,
            FILE_SHARE_READ,
        );
        let handle = u64::from(emu.handle_management.insert_file_handle(file));
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 3, count, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(count), Some(3));
        assert_eq!(
            emu.maps.try_read_bytes(buffer, 3).unwrap().as_ref(),
            &contents[..3]
        );

        let section = call(
            &mut emu,
            library,
            "CreateFileMappingW",
            &[handle, 0, PAGE_READONLY as u64, 0, 0, 0],
        );
        const HANDLE_TAG_MASK: u64 = 3;
        assert_eq!(handle & HANDLE_TAG_MASK, 0);
        assert_eq!(section & HANDLE_TAG_MASK, 0);
        assert_ne!(handle & !HANDLE_TAG_MASK, section & !HANDLE_TAG_MASK);
        assert_ne!(section, 0);
        let view = call(
            &mut emu,
            library,
            "MapViewOfFile",
            &[section, u64::from(FILE_MAP_READ), 0, 0, 0],
        );
        assert_ne!(view, 0);
        assert_eq!(
            emu.maps
                .try_read_bytes(view, contents.len())
                .unwrap()
                .as_ref(),
            contents
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 32, count, 0]
            ),
            1
        );
        assert_eq!(
            emu.maps.read_dword(count),
            Some((contents.len() - 3) as u32)
        );
        assert_eq!(
            emu.maps
                .try_read_bytes(buffer, contents.len() - 3)
                .unwrap()
                .as_ref(),
            &contents[3..]
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 32, count, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(count), Some(0));
        assert_eq!(call(&mut emu, library, "CloseHandle", &[handle]), 1);
        assert_eq!(call(&mut emu, library, "CloseHandle", &[section]), 1);
        assert_eq!(emu.maps.read_byte(view), Some(contents[0]));
        assert_eq!(call(&mut emu, library, "UnmapViewOfFile", &[view]), 1);
    }
}

#[test]
fn guest_roots_and_read_only_mappings_are_private_to_each_emulator() {
    const MODULE: &str = r"C:\image.exe";
    const LOCAL: &str = r"C:\local.bin";
    let kernel = "kernel32.dll";
    for is64 in [false, true] {
        let sandbox = tempdir().unwrap();
        let mut guests = [prepare(is64), prepare(is64)];
        for (i, (emu, _)) in guests.iter_mut().enumerate() {
            let root = sandbox.path().join(format!("guest-{i}"));
            fs::create_dir_all(root.join("c")).unwrap();
            fs::write(root.join("c/local.bin"), [i as u8]).unwrap();
            let image = sandbox.path().join(format!("image-{i}"));
            fs::write(&image, [i as u8 + 10]).unwrap();
            emu.init_file_system_with_mappings(
                Some(root),
                vec![(MODULE.try_into().unwrap(), image)],
            )
            .unwrap();
        }
        for (i, (emu, data)) in guests.into_iter().enumerate() {
            let mut emu = emu;
            let open = |emu: &mut Emu, access: u32, disposition: usize| {
                call(
                    emu,
                    kernel,
                    "CreateFileA",
                    &[data, access as u64, 0, 0, disposition as u64, 0, 0],
                )
            };
            for (name, expected) in [(LOCAL, i as u8), (MODULE, i as u8 + 10)] {
                emu.maps.write_string(data, name);
                let handle = open(&mut emu, GENERIC_READ, OPEN_EXISTING);
                assert_ne!(handle as u32, u32::MAX);
                assert_eq!(
                    call(
                        &mut emu,
                        kernel,
                        "ReadFile",
                        &[handle, data + 128, 1, data + 160, 0]
                    ),
                    1
                );
                assert_eq!(emu.maps.read_byte(data + 128), Some(expected));
                assert_eq!(call(&mut emu, kernel, "CloseHandle", &[handle]), 1);
            }
            for (access, disposition) in [
                (GENERIC_WRITE, OPEN_EXISTING),
                (GENERIC_READ, CREATE_ALWAYS),
            ] {
                assert_eq!(open(&mut emu, access, disposition) as u32, u32::MAX);
                assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            }
            assert_eq!(call(&mut emu, kernel, "DeleteFileA", &[data]), 0);
            assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            assert_eq!(
                fs::read(sandbox.path().join(format!("image-{i}"))).unwrap(),
                [i as u8 + 10]
            );
            let mut restored = roundtrip_snapshot(&emu);
            for name in [MODULE, LOCAL] {
                restored.maps.write_string(data, name);
                assert_eq!(
                    open(&mut restored, GENERIC_READ, OPEN_EXISTING) as u32,
                    u32::MAX
                );
                assert_eq!(restored.get_last_error(), ERROR_FILE_NOT_FOUND);
            }
        }
    }
}

#[test]
fn file_queries_agree_on_existing_and_missing_guest_paths() {
    let sandbox = tempdir().unwrap();
    let directory = sandbox.path().join("c/attribute-queries");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("data.bin"), b"1234567").unwrap();
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let out = data + 256;
        let names = if wide {
            [
                "GetFileAttributesW",
                "GetFileAttributesExW",
                "PathFileExistsW",
            ]
        } else {
            [
                "GetFileAttributesA",
                "GetFileAttributesExA",
                "PathFileExistsA",
            ]
        };
        for (path, found, directory, error) in [
            (r"C:\attribute-queries\data.bin", true, false, 0),
            (r"C:\attribute-queries", true, true, 0),
            (
                r"C:\attribute-queries\absent",
                false,
                false,
                ERROR_FILE_NOT_FOUND,
            ),
            (
                r"C:\attribute-queries\absent\child",
                false,
                false,
                ERROR_PATH_NOT_FOUND,
            ),
            ("", false, false, ERROR_PATH_NOT_FOUND),
        ] {
            if wide {
                emu.maps.write_wide_string(data, path);
            } else {
                emu.maps.write_string(data, path);
            }
            let expected_error = if found { u64::from(MARKER) } else { error };
            if wide {
                emu.maps.write_bytes(out, &[0xa5; 40]);
                emu.set_last_error(u64::from(MARKER));
                let ok = call(
                    &mut emu,
                    "kernelbase.dll",
                    "GetFileAttributesExFromAppW",
                    &[data, u64::from(GET_FILEEX_INFO_STANDARD), out],
                );
                assert_eq!(ok, u64::from(found));
                assert_eq!(
                    emu.get_last_error(),
                    if found { ERROR_SUCCESS } else { error }
                );
                if found && !directory {
                    assert_eq!(emu.maps.read_dword(out + 32), Some(7));
                } else if !found {
                    assert_eq!(emu.maps.read_dword(out), Some(0xa5a5_a5a5));
                }
                assert_eq!(emu.maps.read_dword(out + 36), Some(0xa5a5_a5a5));
            }
            for library in ["kernel32.dll", "kernelbase.dll"] {
                emu.set_last_error(u64::from(MARKER));
                let attributes = call(&mut emu, library, names[0], &[data]);
                assert_eq!(emu.get_last_error(), expected_error);
                assert_eq!(attributes != u64::from(INVALID_FILE_ATTRIBUTES), found);
                emu.maps.write_bytes(out, &[0xa5; 40]);
                let ok = call(
                    &mut emu,
                    library,
                    names[1],
                    &[data, u64::from(GET_FILEEX_INFO_STANDARD), out],
                );
                assert_eq!(ok, u64::from(found));
                assert_eq!(emu.get_last_error(), expected_error);
                assert_eq!(emu.maps.read_dword(out + 36), Some(0xa5a5_a5a5));
                if found {
                    assert_eq!(emu.maps.read_dword(out), Some(attributes as u32));
                    assert_eq!(attributes & FILE_ATTRIBUTE_DIRECTORY as u64 != 0, directory);
                    if !directory {
                        assert_eq!(emu.maps.read_dword(out + 28), Some(0));
                        assert_eq!(emu.maps.read_dword(out + 32), Some(7));
                    }
                } else {
                    assert_eq!(emu.maps.read_dword(out), Some(0xa5a5_a5a5));
                }
            }
            emu.set_last_error(u64::from(MARKER));
            assert_eq!(
                call(&mut emu, "shlwapi.dll", names[2], &[data]),
                u64::from(found)
            );
            assert_eq!(emu.get_last_error(), expected_error);
        }
        emu.maps.write_bytes(out, &[0xa5; 40]);
        assert_eq!(call(&mut emu, "kernel32.dll", names[1], &[0, 1, out]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(emu.maps.read_dword(out), Some(0xa5a5_a5a5));
        emu.set_last_error(u64::from(MARKER));
        assert_eq!(call(&mut emu, "shlwapi.dll", names[2], &[0]), 0);
        assert_eq!(emu.get_last_error(), u64::from(MARKER));
    }
}

#[test]
fn file_apis_share_handles_data_positions_and_dword_output_counts() {
    let sandbox = tempdir().unwrap();
    let host_dir = sandbox.path().join("c/api-contracts");
    fs::create_dir_all(&host_dir).unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let filename = format!("file-{is64}-{library}-{wide}.bin");
        let host = host_dir.join(&filename);
        fs::write(&host, b"abc").unwrap();
        let guest = format!("C:\\api-contracts\\{filename}");
        let create = if wide {
            emu.maps.write_wide_string(data, &guest);
            "CreateFileW"
        } else {
            emu.maps.write_string(data, &guest);
            "CreateFileA"
        };
        let handle = call(
            &mut emu,
            library,
            create,
            &[
                data,
                (GENERIC_READ | GENERIC_WRITE) as u64,
                (FILE_SHARE_READ | FILE_SHARE_WRITE) as u64,
                0,
                OPEN_EXISTING as u64,
                0,
                0,
            ],
        );
        assert_ne!(handle as u32, u32::MAX);
        let output = data + 0x200;
        let buffer = data + 0x300;
        let legacy = "GetFileInformationByHandle";
        let extended = "GetFileInformationByHandleEx";
        emu.maps.memset(buffer, 0xa5, 64);
        emu.set_last_error(MARKER as u64);
        assert_eq!(call(&mut emu, library, legacy, &[handle, buffer]), 1);
        let attributes = emu.maps.read_dword(buffer).unwrap();
        assert_eq!(emu.maps.read_dword(buffer + 32), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + 36), Some(3));
        assert_eq!(emu.maps.read_dword(buffer + 40), Some(1));
        assert_ne!(emu.maps.read_qword(buffer + 44), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + 52), Some(0xa5a5_a5a5));
        assert_eq!(emu.get_last_error(), MARKER as u64);
        let basic = FILE_BASIC_INFO_CLASS as u64;
        let basic_size = 40;
        let times = [buffer + 4, buffer + 12, buffer + 20].map(|p| emu.maps.read_qword(p).unwrap());
        emu.maps.memset(buffer, 0xa5, 64);
        assert_eq!(
            call(
                &mut emu,
                library,
                extended,
                &[handle, basic, buffer, basic_size - 1]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
        assert_eq!(emu.maps.read_dword(buffer), Some(0xa5a5_a5a5));
        assert_eq!(
            call(
                &mut emu,
                library,
                extended,
                &[handle, basic, buffer, basic_size]
            ),
            1
        );
        assert_eq!(
            [buffer, buffer + 8, buffer + 16].map(|p| emu.maps.read_qword(p).unwrap()),
            times
        );
        assert_ne!(emu.maps.read_qword(buffer + 24), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + 32), Some(attributes));
        assert_eq!(emu.maps.read_dword(buffer + 36), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + basic_size), Some(0xa5a5_a5a5));
        let class = FILE_ATTRIBUTE_TAG_INFO_CLASS as u64;
        let tag_size = 2 * size_of::<u32>() as u64;
        emu.maps.memset(buffer, 0xa5, 64);
        assert_eq!(
            call(
                &mut emu,
                library,
                extended,
                &[handle, class, buffer, tag_size - 1]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
        assert_eq!(emu.maps.read_dword(buffer), Some(0xa5a5_a5a5));
        assert_eq!(
            call(
                &mut emu,
                library,
                extended,
                &[handle, class, buffer, tag_size + 8]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(buffer), Some(attributes));
        assert_eq!(emu.maps.read_dword(buffer + 4), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + tag_size), Some(0xa5a5_a5a5));
        assert_eq!(
            call(
                &mut emu,
                library,
                extended,
                &[u32::MAX as u64, class, buffer, tag_size]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        let last_write = 132_400_000_000_000_000;
        emu.maps.write_qword(output, last_write);
        emu.set_last_error(MARKER as u64);
        assert_eq!(
            call(&mut emu, library, "SetFileTime", &[handle, 0, 0, output]),
            1
        );
        emu.maps.write_qword(output, 0);
        assert_eq!(
            call(&mut emu, library, "GetFileTime", &[handle, 0, 0, output]),
            1
        );
        assert_eq!(emu.maps.read_qword(output), Some(last_write));
        assert_eq!(emu.get_last_error(), MARKER as u64);
        // Validate every output before writing the first FILETIME.
        emu.maps.write_qword(output, 99);
        assert_eq!(
            call(&mut emu, library, "GetFileTime", &[handle, output, 1, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.maps.read_qword(output), Some(99));
        emu.maps.write_qword(output, i64::MIN as u64);
        assert_eq!(
            call(&mut emu, library, "SetFileTime", &[handle, 0, 0, output]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(
            call(&mut emu, library, "SetFileTime", &[handle, 0, 0, 1]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(call(&mut emu, library, "GetFileSize", &[handle, output]), 3);
        assert_eq!(emu.maps.read_dword(output), Some(0));
        assert_eq!(
            call(&mut emu, library, "GetFileSizeEx", &[handle, output]),
            1
        );
        assert_eq!(emu.maps.read_qword(output), Some(3));
        emu.maps.memset(buffer, 0xcc, 8);
        emu.maps.write_dword(output + 4, MARKER);
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 8, output, 0]
            ),
            1
        );
        assert_eq!(
            emu.maps.read_bytes(buffer, 8).as_ref(),
            b"abc\xcc\xcc\xcc\xcc\xcc"
        );
        assert_eq!(emu.maps.read_dword(output), Some(3));
        assert_eq!(emu.maps.read_dword(output + 4), Some(MARKER));
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 8, output, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(output), Some(0));
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[handle, -1i64 as u64, 0, FILE_END as u64]
            ),
            2
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "WriteFile",
                &[handle, buffer, 3, output, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(output), Some(3));
        assert_eq!(emu.maps.read_dword(output + 4), Some(MARKER));
        assert_eq!(call(&mut emu, library, "GetFileSize", &[handle, 0]), 5);
        assert_eq!(fs::read(&host).unwrap(), b"ababc");
        let seek_args = if is64 {
            vec![handle, -2i64 as u64, output, FILE_CURRENT as u64]
        } else {
            vec![
                handle,
                -2i32 as u32 as u64,
                u32::MAX as u64,
                output,
                FILE_CURRENT as u64,
            ]
        };
        assert_eq!(call(&mut emu, library, "SetFilePointerEx", &seek_args), 1);
        assert_eq!(emu.maps.read_qword(output), Some(3));
        assert_eq!(call(&mut emu, library, "SetEndOfFile", &[handle]), 1);
        assert_eq!(call(&mut emu, library, "FlushFileBuffers", &[handle]), 1);
        assert_eq!(fs::read(&host).unwrap(), b"aba");
        assert_eq!(call(&mut emu, library, "GetFileSize", &[handle, 0]), 3);
        // Failure must not move the file pointer or modify output memory.
        emu.maps.write_dword(output, MARKER);
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[handle, -4i64 as u64, 0, FILE_CURRENT as u64]
            ),
            u32::MAX as u64
        );
        assert_eq!(emu.get_last_error(), ERROR_NEGATIVE_SEEK);
        let overlapped = data + 0x400;
        let width = pointer_size(&emu);
        let offset = overlapped + 2 * width;
        assert!(emu.maps.write_bytes(overlapped, &[0; 32]));
        assert!(emu.maps.write_qword(offset, 1));
        let read = [handle, buffer, 8, output, overlapped];
        assert_eq!(call(&mut emu, library, "ReadFile", &read), 1);
        assert_eq!(emu.maps.read_bytes(buffer, 2).as_ref(), b"ba");
        assert_eq!(emu.maps.read_dword(output), Some(2));
        assert_eq!(read_pointer(&emu, overlapped), Some(STATUS_SUCCESS));
        assert_eq!(read_pointer(&emu, overlapped + width), Some(2));
        assert_eq!(emu.maps.read_qword(offset), Some(1));

        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 1, 0, overlapped]
            ),
            1
        );
        assert_eq!(read_pointer(&emu, overlapped + width), Some(1));
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[handle, 0, 0, FILE_CURRENT as u64]
            ),
            2
        );
        // A nonzero OffsetHigh must not wrap a read back into this small file.
        emu.maps.write_qword(offset, 1 << u32::BITS);
        assert_eq!(call(&mut emu, library, "ReadFile", &read), 0);
        assert_eq!(emu.get_last_error(), ERROR_HANDLE_EOF);
        assert_eq!(emu.maps.read_dword(output), Some(0));
        assert_eq!(read_pointer(&emu, overlapped), Some(STATUS_END_OF_FILE));
        assert_eq!(read_pointer(&emu, overlapped + width), Some(0));
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[handle, 0, 0, FILE_CURRENT as u64]
            ),
            2
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 1, output, 1]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(call(&mut emu, library, "GetFileSizeEx", &[handle, 0]), 0);
        // A valid low DWORD equal to the error sentinel must clear LastError.
        emu.maps.write_dword(output, 0);
        emu.set_last_error(MARKER as u64);
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[handle, u32::MAX as u64, output, FILE_BEGIN as u64]
            ),
            u32::MAX as u64
        );
        assert_eq!(emu.get_last_error(), ERROR_SUCCESS);
        assert_eq!(call(&mut emu, library, "CloseHandle", &[handle]), 1);
        emu.maps.write_dword(output, MARKER);
        assert_eq!(
            call(&mut emu, library, "GetFileSize", &[handle, output]),
            u32::MAX as u64
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(emu.maps.read_dword(output), Some(MARKER));
        assert_eq!(
            call(&mut emu, library, "GetFileSizeEx", &[handle, output]),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "ReadFile",
                &[handle, buffer, 1, output, 0]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(output), Some(0));
        assert_eq!(call(&mut emu, library, "FlushFileBuffers", &[handle]), 0);
        assert_eq!(call(&mut emu, library, "SetEndOfFile", &[handle]), 0);
        let read_only = call(
            &mut emu,
            library,
            create,
            &[
                data,
                GENERIC_READ as u64,
                (FILE_SHARE_READ | FILE_SHARE_WRITE) as u64,
                0,
                OPEN_EXISTING as u64,
                0,
                0,
            ],
        );
        assert_eq!(
            call(&mut emu, library, "SetFileTime", &[read_only, 0, 0, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        let metadata_only = call(
            &mut emu,
            library,
            create,
            &[
                data,
                FILE_WRITE_ATTRIBUTES as u64,
                (FILE_SHARE_READ | FILE_SHARE_WRITE) as u64,
                0,
                OPEN_EXISTING as u64,
                0,
                0,
            ],
        );
        assert_ne!(metadata_only as u32, u32::MAX);
        emu.maps.write_qword(output, last_write);
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFileTime",
                &[metadata_only, 0, 0, output]
            ),
            1
        );
        assert_eq!(call(&mut emu, library, "CloseHandle", &[metadata_only]), 1);
        for api in ["GetFileTime", "SetFileTime"] {
            assert_eq!(call(&mut emu, library, api, &[u32::MAX as u64, 0, 0, 0]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
        assert_eq!(
            call(
                &mut emu,
                library,
                "WriteFile",
                &[read_only, buffer, 1, output, 0]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, library, "SetEndOfFile", &[read_only]), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        call(&mut emu, library, "CloseHandle", &[read_only]);
        fs::remove_file(host).unwrap();
        assert_eq!(
            call(
                &mut emu,
                library,
                create,
                &[
                    data,
                    GENERIC_READ as u64,
                    FILE_SHARE_READ as u64,
                    0,
                    OPEN_EXISTING as u64,
                    0,
                    0
                ]
            ) as u32,
            u32::MAX
        );
        assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
    }
}

#[test]
fn write_file_accepts_stdout_handles_and_preserves_the_adjacent_dword() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        emu.maps.write_bytes(data, b"ok");
        emu.maps.write_dword(data + 8, MARKER);
        let handle = call(
            &mut emu,
            "kernel32.dll",
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        for library in ["kernel32.dll", "kernelbase.dll"] {
            assert_eq!(
                call(
                    &mut emu,
                    library,
                    "WriteFile",
                    &[handle, data, 2, data + 4, 0]
                ),
                1
            );
            assert_eq!(emu.maps.read_dword(data + 4), Some(2));
            assert_eq!(emu.maps.read_dword(data + 8), Some(MARKER));
        }
    }
}

#[test]
fn write_file_32() {
    helpers::setup();
    let mut emu = emu32();

    // BOOL WriteFile(hFile, lpBuffer, nBytes, lpNumberOfBytesWritten, lpOverlapped)
    let buf_addr = 0x20000u64;
    emu.maps
        .create_map("buffer", buf_addr, 0x2000, Permission::READ_WRITE)
        .unwrap(); // covers written_ptr too
    let written_ptr = 0x21000u64;
    let stdout = call(
        &mut emu,
        "kernel32.dll",
        "GetStdHandle",
        &[STD_OUTPUT_HANDLE as u64],
    );

    let ret = helpers::call_winapi_export(
        &mut emu,
        "kernel32.dll",
        "WriteFile",
        &[stdout, buf_addr, 100, written_ptr, 0],
    );
    assert_eq!(ret, 1, "WriteFile 32-bit failed");

    // Check bytes written
    let bytes = emu
        .maps
        .read_dword(written_ptr)
        .expect("Cannot read bytes written");
    assert_eq!(bytes, 100);
}

#[test]
fn write_file() {
    helpers::setup();
    let mut emu = emu64();

    // Setup buffer
    let buff_addr = 0x100000;
    emu.maps
        .create_map("buffer", buff_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(buff_addr, "Hello WinAPI");

    let written_ptr = 0x200000;
    emu.maps
        .create_map("written", written_ptr, 0x1000, Permission::READ_WRITE)
        .unwrap();

    let stdout = call(
        &mut emu,
        "kernel32.dll",
        "GetStdHandle",
        &[STD_OUTPUT_HANDLE as u64],
    );

    // BOOL WriteFile(hFile, lpBuffer, nBytes, lpNumberOfBytesWritten, lpOverlapped)
    // The 5th argument (lpOverlapped = NULL) is passed on the stack at rsp+0x20.
    let ret = helpers::call_winapi_export(
        &mut emu,
        "kernel32.dll",
        "WriteFile",
        &[stdout, buff_addr, 12, written_ptr, 0],
    );

    // RAX should be 1 (TRUE)
    assert_eq!(ret, 1, "WriteFile failed (returned 0)");

    // Read bytes written
    let bytes = emu.maps.read_dword(written_ptr).unwrap();
    assert_eq!(bytes, 12);
}

#[test]
fn file_changes_are_visible_through_both_libraries() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let sandbox = tempdir().unwrap();
        let drive = sandbox.path().join("c");
        fs::create_dir_all(&drive).unwrap();
        let name = format!("File-Changes-{}-{library}-{is64}-{wide}", process::id());
        let temp = Builder::new()
            .prefix(&name)
            .rand_bytes(0)
            .tempdir_in(&drive)
            .unwrap();
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        emu.cfg.cwd_path = format!(r"C:\{}", temp.path().file_name().unwrap().to_str().unwrap());
        let src = data + 256;
        let dst = data + 512;
        let moved = data + 768;
        let suffix = if wide { "W" } else { "A" };
        for (address, path) in [
            (data, "sub"),
            (src, "source"),
            (dst, r"sub\copy"),
            (moved, r"sub\moved"),
        ] {
            if wide {
                emu.maps.write_wide_string(address, path);
            } else {
                emu.maps.write_string(address, path);
            }
        }
        let mut invoke =
            |name: &str, args: &[u64]| call(&mut emu, library, &format!("{name}{suffix}"), args);
        fs::write(temp.path().join("Source"), b"content").unwrap();
        assert_eq!(invoke("CreateDirectory", &[data, 0]), 1);
        assert_eq!(invoke("CreateDirectory", &[data, 0]), 0);
        assert_eq!(invoke("CopyFile", &[src, dst, 1]), 1);
        assert_eq!(invoke("CopyFile", &[src, dst, 1]), 0);
        assert_eq!(invoke("DeleteFile", &[src]), 1);
        assert!(!temp.path().join("Source").exists());
        assert_eq!(invoke("MoveFile", &[dst, moved]), 1);
        assert_eq!(
            invoke(
                "MoveFileEx",
                &[moved, 0, MOVEFILE_DELAY_UNTIL_REBOOT as u64]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        let mut invoke =
            |name: &str, args: &[u64]| call(&mut emu, library, &format!("{name}{suffix}"), args);
        assert_eq!(fs::read(temp.path().join("sub/moved")).unwrap(), b"content");
        assert_eq!(invoke("RemoveDirectory", &[data]), 0);
        assert_eq!(invoke("DeleteFile", &[moved]), 1);
        assert_eq!(invoke("DeleteFile", &[moved]), 0);
        assert_eq!(invoke("RemoveDirectory", &[data]), 1);
        assert!(!temp.path().join("sub").exists());
    }
}

#[test]
fn disk_geometry_writes_all_four_dword_outputs_including_the_stack_argument() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let api = if wide {
            "GetDiskFreeSpaceW"
        } else {
            "GetDiskFreeSpaceA"
        };
        let outputs = [data, data + 16, data + 32, data + 48];
        for address in outputs {
            emu.maps.write_dword(address, MARKER);
            emu.maps.write_dword(address + 4, MARKER);
        }
        assert_eq!(
            call(
                &mut emu,
                library,
                api,
                &[0, outputs[0], outputs[1], outputs[2], outputs[3]]
            ),
            1
        );
        let values = outputs.map(|address| {
            assert_eq!(emu.maps.read_dword(address + 4), Some(MARKER));
            let value = emu.maps.read_dword(address).unwrap();
            assert_ne!(value, MARKER);
            assert!(value > 0);
            value
        });
        assert!(values[0].is_power_of_two());
        assert!(values[1].is_power_of_two());
        assert!(values[2] <= values[3]);
        for address in outputs {
            emu.maps.write_dword(address, MARKER);
        }
        assert_eq!(
            call(
                &mut emu,
                library,
                api,
                &[0, outputs[0], outputs[1], outputs[2], data + 0x2000]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        for address in outputs {
            assert_eq!(emu.maps.read_dword(address), Some(MARKER));
        }
    }
}

#[test]
fn current_directory_variants_update_the_same_guest_state() {
    let sandbox = tempdir().unwrap();
    fs::create_dir_all(sandbox.path().join("c/guest-data")).unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let path = r"C:\guest-data";
        let api = if wide {
            emu.maps.write_wide_string(data, path);
            "SetCurrentDirectoryW"
        } else {
            emu.maps.write_string(data, path);
            "SetCurrentDirectoryA"
        };
        assert_eq!(call(&mut emu, library, api, &[data]), 1);
        assert_eq!(emu.cfg.cwd_path, path);
        emu.maps.write_word(data, 0);
        assert_eq!(call(&mut emu, library, api, &[data]), 0);
        assert_eq!(emu.cfg.cwd_path, path);
    }
}

#[test]
fn create_file_a_missing_path_returns_invalid_handle() {
    helpers::setup();
    let mut emu = emu64();

    let buf = 0x30000u64;
    emu.maps
        .create_map("file_buf", buf, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(buf, "C:\\test.txt");

    let ret = helpers::call_winapi_export(
        &mut emu,
        "kernel32.dll",
        "CreateFileA",
        &[buf, GENERIC_READ as u64, 0, 0, OPEN_EXISTING as u64, 0, 0],
    );
    assert_eq!(
        ret, INVALID_HANDLE_VALUE_64,
        "CreateFileA with a missing path should return INVALID_HANDLE_VALUE"
    );
}

#[test]
fn create_file_w_missing_path_returns_invalid_handle() {
    helpers::setup();
    let mut emu = emu64();

    let buf = 0x30000u64;
    emu.maps
        .create_map("file_buf", buf, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_wide_string(buf, "C:\\test.txt");

    let ret = helpers::call_winapi_export(
        &mut emu,
        "kernel32.dll",
        "CreateFileW",
        &[buf, GENERIC_READ as u64, 0, 0, OPEN_EXISTING as u64, 0, 0],
    );
    assert_eq!(
        ret, INVALID_HANDLE_VALUE_64,
        "CreateFileW with a missing path should return INVALID_HANDLE_VALUE"
    );
}

#[test]
fn standard_handles_are_shared_and_usable_by_write_file() {
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = prepare(is64);
        for selector in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            emu.set_last_error(MARKER as u64);
            let handle = call(&mut emu, library, "GetStdHandle", &[selector as u64]);
            assert_ne!(handle, 0);
            assert_ne!(handle as u32, u32::MAX);
            assert_eq!(emu.get_last_error(), MARKER as u64);
            assert_eq!(
                call(
                    &mut emu,
                    "kernel32.dll",
                    "GetStdHandle",
                    &[selector as i32 as i64 as u64]
                ),
                handle
            );
            if selector != STD_INPUT_HANDLE {
                emu.maps.write_bytes(data, b"abc");
                emu.maps.write_dword(data + 0x104, MARKER);
                assert_eq!(
                    call(
                        &mut emu,
                        library,
                        "WriteFile",
                        &[handle, data, 3, data + 0x100, 0]
                    ),
                    1
                );
                // Only stdout contributes to the emulated program's captured output.
                assert_eq!(emu.emulated_stdout, b"abc");
                assert_eq!(emu.maps.read_dword(data + 0x100), Some(3));
                assert_eq!(emu.maps.read_dword(data + 0x104), Some(MARKER));
            }
        }
        let invalid = if is64 {
            INVALID_HANDLE_VALUE_64
        } else {
            INVALID_HANDLE_VALUE_32
        };
        assert_eq!(call(&mut emu, library, "GetStdHandle", &[42]), invalid);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn directory_paths_respect_capacity_and_count_encoded_characters() {
    const SENTINEL: u8 = 0xcc;
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let component = if wide { "dir-😀" } else { "dir-ascii" };
        emu.cfg.windows_directory = format!(r"D:\{component}\Windows");
        emu.cfg.system_directory = format!(r"D:\{component}\Windows\System32");
        emu.cfg.temp_path = format!(r"D:\{component}\Temp");
        emu.cfg.cwd_path = format!(r"D:\{component}\Working");
        let cases = [
            (
                "GetWindowsDirectory",
                emu.cfg.windows_directory.clone(),
                false,
            ),
            (
                "GetSystemWindowsDirectory",
                emu.cfg.windows_directory.clone(),
                false,
            ),
            (
                "GetSystemDirectory",
                emu.cfg.system_directory.clone(),
                false,
            ),
            ("GetTempPath", format!("{}\\", emu.cfg.temp_path), true),
            ("GetCurrentDirectory", emu.cfg.cwd_path.clone(), true),
        ];
        for (name, path, size_first) in cases {
            let api = format!("{name}{}", if wide { 'W' } else { 'A' });
            let encoded: Vec<u8> = if wide {
                path.encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect()
            } else {
                path.bytes().chain([0]).collect()
            };
            let length = if wide {
                encoded.len() / size_of::<u16>() - 1
            } else {
                encoded.len() - 1
            };
            let args = |capacity: u64, buffer: u64| {
                if size_first {
                    [capacity, buffer]
                } else {
                    [buffer, capacity]
                }
            };
            for capacity in [0, length, length + 1, length + 8] {
                emu.maps.memset(data, SENTINEL, 256);
                emu.set_last_error(MARKER as u64);
                let written = capacity > length;
                let expected = if written { length } else { length + 1 } as u64;
                assert_eq!(
                    call(&mut emu, library, &api, &args(capacity as u64, data)),
                    expected,
                    "{library}!{api}, capacity={capacity}"
                );
                assert_eq!(emu.get_last_error(), MARKER as u64);
                if written {
                    assert_eq!(emu.maps.read_bytes(data, encoded.len()), encoded);
                }
                let untouched = if written { encoded.len() } else { 0 };
                assert_eq!(
                    emu.maps
                        .read_bytes(data + untouched as u64, 256 - untouched),
                    vec![SENTINEL; 256 - untouched]
                );
            }
            assert_eq!(
                call(&mut emu, library, &api, &args(0, 0)),
                (length + 1) as u64
            );
            if is64 {
                assert_eq!(
                    call(&mut emu, library, &api, &args(1 << u32::BITS | 1, data)),
                    (length + 1) as u64
                );
            }
        }
    }
}

#[test]
fn directory_paths_reject_unwritable_outputs_without_partial_writes() {
    const SENTINEL: u8 = 0xcc;
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let readonly = data + 0x2000;
        emu.maps
            .create_map("readonly_directory", readonly, 0x1000, Permission::READ)
            .unwrap();
        let boundary = data + 0x1000 - 2;
        for (name, size_first) in [
            ("GetWindowsDirectory", false),
            ("GetSystemWindowsDirectory", false),
            ("GetSystemDirectory", false),
            ("GetTempPath", true),
            ("GetCurrentDirectory", true),
        ] {
            let api = format!("{name}{}", if wide { 'W' } else { 'A' });
            for buffer in [0, boundary, readonly] {
                emu.maps.memset(boundary, SENTINEL, 2);
                let args = if size_first {
                    [256, buffer]
                } else {
                    [buffer, 256]
                };
                assert_eq!(call(&mut emu, library, &api, &args), 0, "{library}!{api}");
                assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
                assert_eq!(emu.maps.read_bytes(boundary, 2).as_ref(), &[SENTINEL; 2]);
                assert_eq!(emu.maps.read_byte(readonly), Some(0));
            }
        }
    }
}

#[test]
fn paired_dos_device_exports_return_encoded_multisz() {
    for (is64, library, (name, wide)) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [("QueryDosDeviceA", false), ("QueryDosDeviceW", true)]
    ) {
        let (mut emu, data) = prepare(is64);
        emu.maps.memset(data, 0xa5, 64);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, name, &[0, data, 3]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
        assert_eq!(emu.maps.read_byte(data), Some(0xa5));
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, name, &[0, data, 4]),
            4
        );
        assert_eq!(
            if wide {
                emu.maps.read_wide_string(data)
            } else {
                emu.maps.read_string(data)
            },
            "C:"
        );
        let width = if wide { 2 } else { 1 };
        assert_eq!(emu.maps.read_byte(data + 3 * width), Some(0));
        assert_eq!(emu.maps.read_byte(data + 4 * width), Some(0xa5));
    }
}

#[test]
fn suffix_array_exports_return_a_pointer_into_the_original_string() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let array = data + 128;
        let wrong = data + 160;
        let matching = data + 192;
        let stride = pointer_size(&emu);
        assert!(write_pointer(&mut emu, array, wrong));
        assert!(write_pointer(&mut emu, array + stride, matching));
        for (name, wide) in [
            ("PathFindSuffixArrayA", false),
            ("PathFindSuffixArrayW", true),
        ] {
            let source_prefix = if wide {
                emu.maps.write_wide_string(data, "🪶sample.txt");
                emu.maps.write_wide_string(wrong, ".TXT");
                emu.maps.write_wide_string(matching, ".txt");
                "🪶sample".encode_utf16().count() * size_of::<u16>()
            } else {
                emu.maps.write_bytes(data, b"\xe9sample.txt\0");
                emu.maps.write_string(wrong, ".TXT");
                emu.maps.write_string(matching, ".txt");
                b"\xe9sample".len()
            };
            for (count, expected) in [(0, 0), (1, 0), (2, data + source_prefix as u64)] {
                assert_eq!(
                    helpers::call_winapi_export(
                        &mut emu,
                        "shlwapi.dll",
                        name,
                        &[data, array, count]
                    ),
                    expected,
                );
            }
        }
    }
}

#[test]
fn paired_content_type_exports_consult_the_guest_registry() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let key = "HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\.mwemu_content_type_test";
        emu.registry.create_key(key).unwrap();
        assert!(
            emu.registry
                .set_value(key, "Content Type", registry_store::sz("text/plain"))
        );
        for (name, wide) in [("PathIsContentTypeA", false), ("PathIsContentTypeW", true)] {
            if wide {
                emu.maps
                    .write_wide_string(data, "file.mwemu_content_type_test");
                emu.maps.write_wide_string(data + 128, "TEXT/PLAIN");
            } else {
                emu.maps.write_string(data, "file.mwemu_content_type_test");
                emu.maps.write_string(data + 128, "TEXT/PLAIN");
            }
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "shlwapi.dll", name, &[data, data + 128]),
                1
            );
            if wide {
                emu.maps
                    .write_wide_string(data + 128, "application/octet-stream");
            } else {
                emu.maps
                    .write_string(data + 128, "application/octet-stream");
            }
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "shlwapi.dll", name, &[data, data + 128]),
                0
            );
        }
        assert!(emu.registry.delete_key(key, false).is_ok());
    }
}

#[test]
fn reparse_query_on_an_ordinary_file_returns_the_filesystem_error() {
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = prepare(is64);
        let file = FileHandle::from_guest_bytes(
            r"C:\ordinary.exe".into(),
            Vec::new(),
            0,
            FILE_FLAG_OPEN_REPARSE_POINT as u32,
            FILE_SHARE_READ,
        );
        let handle = emu.handle_management.insert_file_handle(file) as u64;
        let output = data + 16;
        let mut args = [
            handle,
            FSCTL_GET_REPARSE_POINT as u64,
            0,
            0,
            output,
            512,
            data,
            0,
        ];
        emu.maps.write_dword(data, MARKER);
        emu.maps.write_dword(output, MARKER);
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOT_A_REPARSE_POINT);
        assert_eq!(emu.maps.read_dword(data), Some(0));
        assert_eq!(emu.maps.read_dword(output), Some(MARKER));

        args[6] = 0;
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        args[6] = 1;
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
    }
}

#[test]
fn device_io_control_checks_handles_and_preserves_unknown_control_outputs() {
    for (wide, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = prepare(wide);
        let console = call(
            &mut emu,
            library,
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        let returned = data + 0x100;
        let mut args = [console, 0, data, 16, data + 0x200, 32, returned, 0];
        emu.set_api_mode(ApiMode::SimulateFail);
        emu.maps.write_dword(returned, MARKER);
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_CALL_NOT_IMPLEMENTED);
        assert_eq!(emu.maps.read_dword(returned), Some(MARKER));
        args[0] = 0;
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        args[0] = console;
        args[6] = 1;
        assert_eq!(call(&mut emu, library, "DeviceIoControl", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
    }
}

#[test]
fn shell_folder_queries_share_encodings_architectures_and_dll_routes() {
    const MARKER: u8 = 0xcc;
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        for (library, wide, (folder, expected)) in iproduct!(
            ["shell32.dll", "shfolder.dll"],
            [false, true],
            [
                (CSIDL_WINDOWS, r"C:\Windows"),
                (CSIDL_MYPICTURES, r"C:\Users\User\Pictures"),
                (CSIDL_PROFILE, r"C:\Users\User"),
                (CSIDL_PROGRAM_FILES_COMMON, r"C:\Program Files\Common Files")
            ]
        ) {
            for flags in [0, CSIDL_FLAG_CREATE | CSIDL_FLAG_DONT_VERIFY] {
                assert!(emu.maps.write_bytes(output, &[MARKER; MAX_PATH * 2 + 1]));
                emu.set_last_error(MARKER as u64);
                let api = if wide {
                    "SHGetFolderPathW"
                } else {
                    "SHGetFolderPathA"
                };
                assert_eq!(
                    helpers::call_winapi_export(
                        &mut emu,
                        library,
                        api,
                        &[
                            0,
                            (folder | flags) as u64,
                            0,
                            SHGFP_TYPE_CURRENT as u64,
                            output
                        ]
                    ),
                    S_OK,
                    "{library}!{api}, is64={is64}, folder={folder}"
                );
                assert_eq!(strings::read_text(&emu, output, wide), expected);
                assert_eq!(emu.get_last_error(), MARKER as u64);
                let end = (expected.len() + 1) * if wide { 2 } else { 1 };
                assert_eq!(emu.maps.read_byte(output + end as u64), Some(MARKER));
            }
        }
    }
}

#[test]
fn shell_folder_queries_clear_failed_outputs_and_keep_boolean_results() {
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        let api = if wide {
            "SHGetFolderPathW"
        } else {
            "SHGetFolderPathA"
        };
        for (folder, token, kind, expected) in [
            (CSIDL_WINDOWS, 0, 2, HRESULT_E_INVALID_ARG),
            (CSIDL_WINDOWS, 123, SHGFP_TYPE_CURRENT, E_NOTIMPL),
            (CSIDL_CONTROLS, 0, SHGFP_TYPE_CURRENT, S_FALSE),
            (0x7f, 0, SHGFP_TYPE_CURRENT, HRESULT_E_INVALID_ARG),
        ] {
            assert!(emu.maps.write_bytes(output, &[0xcc; MAX_PATH * 2]));
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    "shell32.dll",
                    api,
                    &[0, folder as u64, token, kind as u64, output]
                ),
                expected
            );
            assert_eq!(strings::read_text(&emu, output, wide), "");
            assert_eq!(
                emu.maps.read_byte(output + if wide { 2 } else { 1 }),
                Some(0xcc)
            );
        }
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "shell32.dll",
                api,
                &[
                    0,
                    CSIDL_PROFILE as u64,
                    u64::MAX,
                    SHGFP_TYPE_DEFAULT as u64,
                    output
                ]
            ),
            S_OK
        );
        assert_eq!(strings::read_text(&emu, output, wide), r"C:\Users\Default");
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "shell32.dll",
                api,
                &[0, CSIDL_WINDOWS as u64, 0, 0, 0]
            ),
            E_POINTER
        );
        let special = if wide {
            "SHGetSpecialFolderPathW"
        } else {
            "SHGetSpecialFolderPathA"
        };
        for (folder, result) in [(CSIDL_WINDOWS, 1), (CSIDL_CONTROLS, 0), (0x7f, 0)] {
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    "shell32.dll",
                    special,
                    &[0, output, folder as u64, 0]
                ),
                result
            );
        }
    }
}

const RESOURCE_RVA: u64 = 0x1000;
const RESOURCE_DATA_ENTRY: u64 = 0x60;
const RESOURCE_PAYLOAD: u64 = 0x2100;
const RESOURCE_TYPE_ID: u64 = 10;
const RESOURCE_NAME_ID: u64 = 300;
const RESOURCE_SUBDIRECTORY: u32 = 1 << 31;

fn prepare_resource_image(is64: bool, named: bool) -> (Emu, u64, u64) {
    let (mut emu, data) = prepare(is64);
    let base = if is64 { 0x1_4000_0000 } else { 0x400000 };
    emu.base = base;
    let original = if is64 {
        helpers::LOADER64
    } else {
        helpers::LOADER32
    };
    let mut image = vec![0; 0x3000];
    image[..0x400].copy_from_slice(&original[..0x400]);
    let nt = u32::from_le_bytes(image[0x3c..0x40].try_into().unwrap()) as usize;
    let optional = nt + 24;
    let directory = optional + if is64 { 112 } else { 96 };
    image[directory..directory + 16 * 8].fill(0);
    for (offset, value) in [
        (optional + 56, image.len() as u32),
        (directory + 2 * 8, RESOURCE_RVA as u32),
        (directory + 2 * 8 + 4, 0xc0),
    ] {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    emu.maps
        .create_map(
            "resource_image",
            base,
            image.len() as u64,
            Permission::READ_WRITE,
        )
        .unwrap();
    emu.maps.write_bytes(base, &image);
    for (offset, id, target) in [
        (0, RESOURCE_TYPE_ID, 0x20),
        (0x20, RESOURCE_NAME_ID, 0x40),
        (0x40, EN_US_LOCALE as u64, RESOURCE_DATA_ENTRY),
    ] {
        let address = base + RESOURCE_RVA + offset;
        let is_name = named && offset < 0x40;
        emu.maps
            .write_word(address + if is_name { 12 } else { 14 }, 1);
        emu.maps.write_dword(
            address + 16,
            if is_name {
                RESOURCE_SUBDIRECTORY | (0x80 + offset) as u32
            } else {
                id as u32
            },
        );
        emu.maps.write_dword(
            address + 20,
            target as u32
                | if offset < 0x40 {
                    RESOURCE_SUBDIRECTORY
                } else {
                    0
                },
        );
    }
    for (offset, name) in [(0x80, "CUSTOMTYPE"), (0xa0, "CUSTOMNAME")] {
        let address = base + RESOURCE_RVA + offset;
        emu.maps.write_word(address, name.len() as u16);
        for (index, unit) in name.encode_utf16().enumerate() {
            emu.maps.write_word(address + 2 + index as u64 * 2, unit);
        }
    }
    emu.maps.write_dword(
        base + RESOURCE_RVA + RESOURCE_DATA_ENTRY,
        RESOURCE_PAYLOAD as u32,
    );
    emu.maps
        .write_dword(base + RESOURCE_RVA + RESOURCE_DATA_ENTRY + 4, 4);
    emu.maps.write_bytes(base + RESOURCE_PAYLOAD, b"DATA");
    (emu, base, data)
}

#[test]
fn shared_icons_resolve_names_across_ansi_and_wide_callers() {
    const RT_ICON: u32 = 3;
    const RT_GROUP_ICON: u32 = 14;
    const ID_COUNT: u64 = 14;
    const NAME_COUNT: u64 = 12;
    const ENTRY: u64 = 16;
    const IMAGE_DIRECTORY: u64 = 0x20;
    const GROUP_DIRECTORY: u64 = 0x70;
    const LANGUAGE_DIRECTORY: u32 = 0x40;
    const GROUP_NAME: u32 = 0xa0;

    for is64 in [false, true] {
        let (mut emu, base, name) = prepare_resource_image(is64, false);
        let root = base + RESOURCE_RVA;
        // A numeric image and a named icon group share a language entry in this fixture.
        emu.maps.write_word(root + ID_COUNT, 2);
        emu.maps.write_dword(root + ENTRY, RT_ICON);
        emu.maps.write_dword(root + ENTRY + 8, RT_GROUP_ICON);
        emu.maps.write_dword(
            root + ENTRY + 12,
            RESOURCE_SUBDIRECTORY | GROUP_DIRECTORY as u32,
        );
        emu.maps.write_word(root + GROUP_DIRECTORY + NAME_COUNT, 1);
        emu.maps.write_dword(
            root + GROUP_DIRECTORY + ENTRY,
            RESOURCE_SUBDIRECTORY | GROUP_NAME,
        );
        emu.maps.write_dword(
            root + GROUP_DIRECTORY + ENTRY + 4,
            RESOURCE_SUBDIRECTORY | LANGUAGE_DIRECTORY,
        );
        let id = emu.maps.read_word(root + IMAGE_DIRECTORY + ENTRY).unwrap();
        let group = base + RESOURCE_PAYLOAD;
        emu.maps.write_dword(root + RESOURCE_DATA_ENTRY + 4, 20);
        emu.maps.write_word(group, 0);
        emu.maps.write_word(group + 2, 1);
        emu.maps.write_word(group + 4, 1);
        emu.maps.write_word(group + 18, id);
        emu.maps.write_string(name, "customname");
        let icon = call(&mut emu, "user32.dll", "LoadIconA", &[base, name]);
        assert_ne!(icon, 0);
        let wide = name + 128;
        emu.maps.write_wide_string(wide, "CUSTOMNAME");
        assert_eq!(
            call(&mut emu, "user32.dll", "LoadIconW", &[base, wide]),
            icon
        );
        emu.maps.write_string(name, "missing");
        assert_eq!(call(&mut emu, "user32.dll", "LoadIconA", &[base, name]), 0);
        assert_eq!(emu.get_last_error(), ERROR_RESOURCE_NAME_NOT_FOUND);
    }
}

#[test]
fn menus_load_only_from_valid_menu_resources() {
    const RT_MENU: u32 = 4;
    const MF_END: u16 = 0x80;
    const RESOURCE_ENTRY: u64 = 16;
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        let load = if wide { "LoadMenuW" } else { "LoadMenuA" };
        assert_eq!(call(&mut emu, "user32.dll", load, &[0, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_RESOURCE_TYPE_NOT_FOUND);
        let directory = base + RESOURCE_RVA;
        emu.maps.write_dword(directory + RESOURCE_ENTRY, RT_MENU);
        assert_eq!(
            call(&mut emu, "user32.dll", load, &[base, RESOURCE_NAME_ID]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);

        // A standard menu containing one final item with command ID 1.
        let words = [0, 0, MF_END, 1, b'X' as u16, 0];
        let menu = words
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        emu.maps.write_bytes(base + RESOURCE_PAYLOAD, &menu);
        emu.maps
            .write_dword(directory + RESOURCE_DATA_ENTRY + 4, menu.len() as u32);
        let name = format!("#{RESOURCE_NAME_ID}");
        strings::write_string(&mut emu, data, &name, wide);
        for id in [RESOURCE_NAME_ID, data] {
            let handle = call(&mut emu, "user32.dll", load, &[base, id]);
            assert_ne!(handle, 0);
            assert_eq!(call(&mut emu, "user32.dll", "DestroyMenu", &[handle]), 1);
        }
    }
}

#[test]
fn shell_file_info_initializes_only_the_requested_guest_fields() {
    let root = tempdir().unwrap();
    fs::create_dir(root.path().join("c")).unwrap();
    fs::write(root.path().join("c/one.txt"), b"").unwrap();
    for (is64, (api, wide)) in iproduct!(
        [false, true],
        [
            ("SHGetFileInfo", false),
            ("SHGetFileInfoA", false),
            ("SHGetFileInfoW", true)
        ]
    ) {
        let (mut emu, path) = helpers::prepare_file_api(is64, root.path());
        let output = path + 1024;
        let width = if wide { 2 } else { 1 };
        let display = output + pointer_size(&emu) + 8;
        let kind = display + width * MAX_PATH as u64;
        let size = kind + width * 80 - output;
        let query = |emu: &mut Emu, bytes, flags| {
            call(emu, "shell32.dll", api, &[path, 0, output, bytes, flags])
        };
        strings::write_string(&mut emu, path, r"C:\one.txt", wide);
        emu.maps.memset(output, 0xcc, size as usize + 1);
        assert_eq!(query(&mut emu, size - 1, 0), 0);
        assert_eq!(emu.maps.read_byte(output), Some(0xcc));
        assert_eq!(query(&mut emu, size, 0), 1);
        assert_eq!(read_pointer(&emu, output), Some(0));
        assert_eq!(emu.maps.read_dword(display - 4), Some(MARKER));
        for field in [display, kind] {
            assert_eq!(strings::read_text(&emu, field, wide), "");
            assert_eq!(emu.maps.read_byte(field + width), Some(0xcc));
        }
        strings::write_string(&mut emu, path, r"C:\missing.txt", wide);
        assert_eq!(query(&mut emu, size, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
        let flags = SHGFI_USEFILEATTRIBUTES | SHGFI_DISPLAYNAME;
        assert_eq!(query(&mut emu, size, flags as u64), 1);
        assert_eq!(strings::read_text(&emu, display, wide), "missing.txt");
        assert_eq!(emu.maps.read_byte(output + size), Some(0xcc));
    }
}

#[test]
fn activation_context_rejects_invalid_requests_and_missing_module_manifests() {
    let flags = ACTCTX_FLAG_HMODULE_VALID
        | ACTCTX_FLAG_SET_PROCESS_DEFAULT
        | ACTCTX_FLAG_RESOURCE_NAME_VALID
        | ACTCTX_FLAG_LANGID_VALID;
    for (is64, (dll, api)) in iproduct!(
        [false, true],
        [
            ("kernel32.dll", "CreateActCtxA"),
            ("kernel32.dll", "CreateActCtxW"),
            ("kernelbase.dll", "CreateActCtxW")
        ]
    ) {
        let (mut emu, base, actctx) = prepare_resource_image(is64, false);
        let (size, resource, module) = if is64 { (56, 32, 48) } else { (32, 20, 28) };
        let invalid_handle = if is64 {
            INVALID_HANDLE_VALUE_64
        } else {
            INVALID_HANDLE_VALUE_32
        };
        let source = actctx + 128;
        if api.ends_with('W') {
            emu.maps.write_wide_string(source, r"C:\fixture.exe");
        } else {
            emu.maps.write_string(source, r"C:\fixture.exe");
        }
        write_pointer(&mut emu, actctx + 8, source);
        write_pointer(&mut emu, actctx + module, base);
        for (size, flags, id, error) in [
            (size, flags, 0, ERROR_INVALID_PARAMETER),
            (size - 1, flags, 1, ERROR_INVALID_PARAMETER),
            (size, flags | 0x100, 1, ERROR_INVALID_PARAMETER),
            (size, flags, 1, ERROR_RESOURCE_TYPE_NOT_FOUND),
        ] {
            emu.maps.write_dword(actctx, size);
            emu.maps.write_dword(actctx + 4, flags);
            write_pointer(&mut emu, actctx + resource, id);
            assert_eq!(call(&mut emu, dll, api, &[actctx]), invalid_handle);
            assert_eq!(emu.get_last_error(), error);
        }
        emu.maps.write_dword(base + RESOURCE_RVA + 16, RT_MANIFEST);
        assert_eq!(call(&mut emu, dll, api, &[actctx]), invalid_handle);
        assert_eq!(emu.get_last_error(), ERROR_RESOURCE_NAME_NOT_FOUND);
    }
}

#[test]
fn resource_apis_share_loaded_image_metadata_and_payload_addresses() {
    for (is64, named) in iproduct!([false, true], [false, true]) {
        let (mut emu, base, data) = prepare_resource_image(is64, named);
        let expected = base + RESOURCE_RVA + RESOURCE_DATA_ENTRY;
        for (library, wide) in iproduct!(["kernel32.dll", "kernelbase.dll"], [false, true]) {
            let write_name = |emu: &mut Emu, address, text: &str| {
                let bytes = strings::encode_text(&format!("{text}\0"), wide);
                assert!(emu.maps.write_bytes(address, &bytes));
            };
            write_name(&mut emu, data, if named { "customname" } else { "#300" });
            write_name(
                &mut emu,
                data + 0x100,
                if named { "CustomType" } else { "#10" },
            );
            let mut keys = vec![(data, data + 0x100)];
            if !named {
                keys.push((RESOURCE_NAME_ID, RESOURCE_TYPE_ID));
            }
            for (name, kind) in keys {
                emu.set_last_error(MARKER as u64);
                assert_eq!(
                    call(
                        &mut emu,
                        library,
                        if wide {
                            "FindResourceW"
                        } else {
                            "FindResourceA"
                        },
                        &[0, name, kind]
                    ),
                    expected
                );
                for language in [0, EN_US_LOCALE as u64] {
                    assert_eq!(
                        call(
                            &mut emu,
                            library,
                            if wide {
                                "FindResourceExW"
                            } else {
                                "FindResourceExA"
                            },
                            &[base, kind, name, language]
                        ),
                        expected
                    );
                }
                assert_eq!(
                    call(&mut emu, library, "SizeofResource", &[base, expected]),
                    4
                );
                let loaded = call(&mut emu, library, "LoadResource", &[base, expected]);
                assert_eq!(loaded, base + RESOURCE_PAYLOAD);
                assert_eq!(call(&mut emu, library, "LockResource", &[loaded]), loaded);
                assert_eq!(
                    emu.maps.read_bytes_option(loaded, 4).unwrap().as_ref(),
                    b"DATA"
                );
                assert_eq!(call(&mut emu, library, "FreeResource", &[loaded]), 0);
                assert_eq!(
                    call(&mut emu, library, "SizeofResource", &[base, expected]),
                    4
                );
                assert_eq!(emu.get_last_error(), MARKER as u64);
            }
        }
        // An explicit module handle selects that image rather than emu.base.
        let other = base + 0x10000;
        let image = emu
            .maps
            .read_bytes_option(base, 0x3000)
            .unwrap()
            .into_owned();
        emu.maps
            .create_map("resource_dll", other, 0x3000, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_bytes(other, &image);
        let name = if named { data } else { RESOURCE_NAME_ID };
        let kind = if named {
            data + 0x100
        } else {
            RESOURCE_TYPE_ID
        };
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "FindResourceW",
                &[other, name, kind]
            ),
            other + RESOURCE_RVA + RESOURCE_DATA_ENTRY
        );
    }
}

#[test]
fn resource_apis_reject_missing_keys_invalid_ranges_and_fabricated_handles() {
    for is64 in [false, true] {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        let resource = base + RESOURCE_RVA + RESOURCE_DATA_ENTRY;
        let sentinel = emu
            .maps
            .read_bytes_option(base, 0x3000)
            .unwrap()
            .into_owned();
        for library in ["kernel32.dll", "kernelbase.dll"] {
            for (name, kind, language, error) in [
                (RESOURCE_NAME_ID, 99, 0, ERROR_RESOURCE_TYPE_NOT_FOUND),
                (99, RESOURCE_TYPE_ID, 0, ERROR_RESOURCE_NAME_NOT_FOUND),
                (
                    RESOURCE_NAME_ID,
                    RESOURCE_TYPE_ID,
                    1031,
                    ERROR_RESOURCE_LANG_NOT_FOUND,
                ),
                (data + 0x1000, RESOURCE_TYPE_ID, 0, ERROR_NOACCESS),
            ] {
                assert_eq!(
                    call(
                        &mut emu,
                        library,
                        "FindResourceExW",
                        &[base, kind, name, language]
                    ),
                    0
                );
                assert_eq!(emu.get_last_error(), error);
            }
            for api in ["LoadResource", "SizeofResource"] {
                assert_eq!(call(&mut emu, library, api, &[base, base - 4]), 0);
                assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
            }
            for api in ["FindResourceA", "FindResourceW"] {
                assert_eq!(
                    call(
                        &mut emu,
                        library,
                        api,
                        &[data, RESOURCE_NAME_ID, RESOURCE_TYPE_ID]
                    ),
                    0
                );
                assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
            }
            assert_eq!(call(&mut emu, library, "LockResource", &[0]), 0);
            assert_eq!(
                emu.maps.read_bytes_option(base, 0x3000).unwrap().as_ref(),
                sentinel
            );
            emu.maps.write_dword(resource, u32::MAX);
            assert_eq!(
                call(
                    &mut emu,
                    library,
                    "FindResourceA",
                    &[base, RESOURCE_NAME_ID, RESOURCE_TYPE_ID]
                ),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
            assert_eq!(
                call(&mut emu, library, "LoadResource", &[base, resource]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
            emu.maps.write_dword(resource, RESOURCE_PAYLOAD as u32);
        }
    }
}

#[test]
fn version_queries_return_views_in_the_callers_resource_block() {
    fn node(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 6];
        let count = if text { value.len() / 2 } else { value.len() };
        bytes[2..4].copy_from_slice(&(count as u16).to_le_bytes());
        bytes[4..6].copy_from_slice(&(text as u16).to_le_bytes());
        bytes.extend(strings::encode_text(&format!("{key}\0"), true));
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes.extend_from_slice(value);
        for child in children {
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes.extend_from_slice(child);
        }
        let len = bytes.len() as u16;
        bytes[..2].copy_from_slice(&len.to_le_bytes());
        bytes
    }

    let title = "Café";
    let company = node(
        "CompanyName",
        true,
        &strings::encode_text(&format!("{title}\0"), true),
        &[],
    );
    let table = node("040904e4", true, &[], &[company]);
    let names = node("StringFileInfo", true, &[], &[table]);
    let mut fixed = vec![0; VS_FIXEDFILEINFO::size()];
    fixed[..4].copy_from_slice(&VS_FFI_SIGNATURE.to_le_bytes());
    let root = node(VS_VERSIONINFO::KEY, false, &fixed, slice::from_ref(&names));

    for is64 in [false, true] {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        emu.cfg.exe_name = "sample.exe".into();
        emu.maps.write_dword(base + RESOURCE_RVA + 16, RT_VERSION);
        emu.maps.write_dword(base + RESOURCE_RVA + 0x20 + 16, 1);
        emu.maps.write_dword(
            base + RESOURCE_RVA + RESOURCE_DATA_ENTRY + 4,
            root.len() as u32,
        );
        assert!(emu.maps.write_bytes(base + RESOURCE_PAYLOAD, &root));
        // Store the resource directory and payload at different raw offsets from their RVAs.
        let filename = format!("version-resource-{}.dll", if is64 { 64 } else { 32 });
        let file_path = format!("C:\\{filename}");
        let mut file = vec![0u8; 0xc00];
        let headers = emu.maps.read_bytes(base, 0x400);
        file[..headers.len()].copy_from_slice(&headers);
        let pe = u32::from_le_bytes(file[0x3c..0x40].try_into().unwrap()) as usize;
        let optional_size = u16::from_le_bytes(file[pe + 20..pe + 22].try_into().unwrap()) as usize;
        file[pe + 6..pe + 8].copy_from_slice(&2u16.to_le_bytes());
        let first = pe + 24 + optional_size;
        for (index, rva, raw) in [(0, RESOURCE_RVA, 0x400u32), (1, RESOURCE_PAYLOAD, 0x800u32)] {
            let section = &mut file[first + 40 * index..][..40];
            section.fill(0);
            section[..5].copy_from_slice(b".rsrc");
            section[8..12].copy_from_slice(&0x400u32.to_le_bytes());
            section[12..16].copy_from_slice(&(rva as u32).to_le_bytes());
            section[16..20].copy_from_slice(&0x400u32.to_le_bytes());
            section[20..24].copy_from_slice(&raw.to_le_bytes());
        }
        file[0x400..0x4c0].copy_from_slice(&emu.maps.read_bytes(base + RESOURCE_RVA, 0xc0));
        file[0x800..0x800 + root.len()].copy_from_slice(&root);
        let sandbox = tempdir().unwrap();
        emu.init_file_system(Some(sandbox.path())).unwrap();
        let directory = sandbox.path().join("c");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(&filename), &file).unwrap();
        let mui_dir = directory.join("en-US");
        fs::create_dir_all(&mui_dir).unwrap();
        let mut sidecar = file.clone();
        let pos = sidecar
            .windows(fixed.len())
            .position(|bytes| bytes == fixed)
            .unwrap();
        sidecar[pos + 8..pos + 12].copy_from_slice(&0x12345678_u32.to_le_bytes());
        let mui = mui_dir.join(format!("{filename}.mui"));
        fs::write(&mui, sidecar).unwrap();
        let block = data + 0x400;
        let output = data + 0x200;
        let length = data + 0x210;
        for (library, wide, image) in iproduct!(
            ["version.dll", "kernelbase.dll"],
            [false, true],
            ["sample.exe", file_path.as_str()]
        ) {
            let (size_api, get_api, query_api) = if wide {
                (
                    "GetFileVersionInfoSizeW",
                    "GetFileVersionInfoW",
                    "VerQueryValueW",
                )
            } else {
                (
                    "GetFileVersionInfoSizeA",
                    "GetFileVersionInfoA",
                    "VerQueryValueA",
                )
            };
            assert!(
                emu.maps
                    .write_bytes(data, &strings::encode_text(&format!("{image}\0"), wide))
            );
            emu.maps.write_qword(length, u64::MAX);
            let size_ex = size_api.replace("Size", "SizeEx");
            let get_ex = get_api.replace("Info", "InfoEx");
            for flags in [0, 1, 2] {
                let required = call(&mut emu, library, &size_ex, &[flags, data, length]);
                assert!(required >= root.len() as u64);
                assert_eq!(
                    call(
                        &mut emu,
                        library,
                        &get_ex,
                        &[flags, data, 0, required, block]
                    ),
                    1
                );
                let offset = (6 + ((VS_VERSIONINFO::KEY.encode_utf16().count() + 1) * 2))
                    .next_multiple_of(4);
                let expected = if flags == 1 && image == file_path {
                    0x12345678
                } else {
                    0
                };
                assert_eq!(
                    emu.maps.read_dword(block + offset as u64 + 8),
                    Some(expected)
                );
            }
            let size = call(&mut emu, library, size_api, &[data, length]);
            assert!(size >= root.len() as u64);
            assert_eq!(emu.maps.read_qword(length), Some(u64::MAX << 32));
            assert_eq!(call(&mut emu, library, get_api, &[data, 0, size, block]), 1);
            for path in ["\\", "\\StringFileInfo\\040904E4\\companyname"] {
                assert!(
                    emu.maps
                        .write_bytes(data, &strings::encode_text(&format!("{path}\0"), wide))
                );
                emu.maps.write_qword(output, u64::MAX);
                assert_eq!(
                    call(&mut emu, library, query_api, &[block, data, output, length]),
                    1
                );
                let ptr = if is64 {
                    emu.maps.read_qword(output).unwrap()
                } else {
                    assert_eq!(emu.maps.read_dword(output + 4), Some(u32::MAX));
                    emu.maps.read_dword(output).unwrap() as u64
                };
                assert!((block..block + size).contains(&ptr));
                let count = emu.maps.read_dword(length).unwrap();
                if path == "\\" {
                    assert_eq!(emu.maps.read_dword(ptr), Some(VS_FFI_SIGNATURE));
                    assert_eq!(count, fixed.len() as u32);
                } else if wide {
                    assert_eq!(emu.maps.read_wide_string(ptr), title);
                    assert_eq!(count, 5);
                } else {
                    assert_eq!(
                        emu.maps.read_bytes(ptr, count as usize).as_ref(),
                        b"Caf\xe9\0"
                    );
                }
            }
            assert!(
                emu.maps
                    .write_bytes(data, &strings::encode_text("\\missing\0", wide))
            );
            assert_eq!(
                call(&mut emu, library, query_api, &[block, data, output, length]),
                0
            );
            assert_eq!(emu.maps.read_dword(length), Some(0));
            // A declared child cannot extend beyond the caller's version block.
            assert!(
                emu.maps
                    .write_bytes(data, &strings::encode_text("\\StringFileInfo\0", wide))
            );
            let first_child = (root.len() - names.len()) as u64;
            emu.maps.write_word(block + first_child, u16::MAX);
            emu.maps.write_qword(output, u64::MAX);
            assert_eq!(
                call(&mut emu, library, query_api, &[block, data, output, length]),
                0
            );
            assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));

            assert!(
                emu.maps
                    .write_bytes(data, &strings::encode_text(&format!("{image}\0"), wide))
            );
            emu.maps.write_dword(block + 8, MARKER);
            assert_eq!(call(&mut emu, library, get_api, &[data, 0, 8, block]), 1);
            assert_eq!(emu.maps.read_dword(block + 8), Some(MARKER));
            assert!(
                emu.maps
                    .write_bytes(data, &strings::encode_text("C:\\other\\sample.exe\0", wide))
            );
            assert_eq!(call(&mut emu, library, size_api, &[data, 0]), 0);
            assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
        }
        fs::remove_file(mui).unwrap();
    }
}

#[test]
fn filename_code_page_applies_across_dlls_to_paths_and_open_files() {
    let sandbox = tempdir().unwrap();
    fs::create_dir_all(sandbox.path().join("c/café")).unwrap();
    let dir = sandbox.path().join("c/api-code-page");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("café.txt"), b"file").unwrap();
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let input = data;
        let output = data + 0x200;
        assert_eq!(call(&mut emu, "kernel32.dll", "AreFileApisANSI", &[]), 1);
        for (setter, ansi, accent) in [
            ("SetFileApisToOEM", false, 0x82),
            ("SetFileApisToANSI", true, 0xe9),
        ] {
            emu.set_last_error(MARKER as u64);
            call(&mut emu, "kernelbase.dll", setter, &[]);
            assert_eq!(
                call(&mut emu, "kernel32.dll", "AreFileApisANSI", &[]),
                u64::from(ansi)
            );
            assert_eq!(emu.get_last_error(), MARKER as u64);
            let mut raw = b"C:\\api-code-page\\caf".to_vec();
            raw.push(accent);
            raw.extend_from_slice(b".txt\0");
            emu.maps.write_bytes(input, &raw);
            let h = call(
                &mut emu,
                "kernel32.dll",
                "CreateFileA",
                &[
                    input,
                    GENERIC_READ as u64,
                    FILE_SHARE_READ as u64,
                    0,
                    OPEN_EXISTING as u64,
                    0,
                    0,
                ],
            );
            assert_ne!(h as u32, u32::MAX);
            assert_eq!(call(&mut emu, "kernel32.dll", "GetFileSize", &[h, 0]), 4);
            call(&mut emu, "kernel32.dll", "CloseHandle", &[h]);
            emu.maps.write_wide_string(input, "C:\\café");
            assert_eq!(
                call(&mut emu, "kernel32.dll", "SetCurrentDirectoryW", &[input]),
                1
            );
            assert_eq!(
                call(
                    &mut emu,
                    "kernelbase.dll",
                    "GetCurrentDirectoryA",
                    &[16, output]
                ),
                7
            );
            assert_eq!(emu.maps.read_byte(output + 6), Some(accent));
        }
    }
}

#[test]
fn full_paths_count_encoded_units_and_point_to_the_filename() {
    for (is64, dll, wide) in iproduct!(
        [false, true],
        ["kernelbase.dll", "kernel32.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let output = data + 0x200;
        let part = data + 0x500;
        emu.cfg.cwd_path = "C:\\work".to_string();
        let (api, expected, offset, width) = if wide {
            emu.maps.write_wide_string(data, "old\\..\\😀\\leaf");
            ("GetFullPathNameW", 15, 11, 2)
        } else {
            emu.maps.write_string(data, "old\\..\\sub\\leaf");
            ("GetFullPathNameA", 16, 12, 1)
        };
        emu.maps.memset(output, 0xcc, 64);
        emu.maps.memset(part, 0xcc, 8);
        assert_eq!(
            call(&mut emu, dll, api, &[data, expected, output, part]),
            expected + 1
        );
        assert_eq!(emu.maps.read_dword(output), Some(MARKER));
        assert_eq!(emu.maps.read_dword(part), Some(MARKER));
        assert_eq!(
            call(&mut emu, dll, api, &[data, expected + 1, output, part]),
            expected
        );
        let ptr = read_pointer(&emu, part).unwrap();
        assert_eq!(ptr, output + offset * width);
        assert_eq!(strings::read_text(&emu, ptr, wide), "leaf");
        if !is64 {
            assert_eq!(emu.maps.read_dword(part + 4), Some(MARKER));
        }
    }
}

#[test]
fn extended_open_path_and_length_share_the_file_handle() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/extended-open");
    fs::create_dir_all(&dir).unwrap();
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let output = data + 512;
        let params = data + 256;
        let name = format!("open-{is64}-{library}");
        fs::write(dir.join(&name), b"abc").unwrap();
        emu.cfg.cwd_path = r"C:\extended-open".to_owned();
        emu.maps.write_wide_string(data, &name);
        let open = [
            data,
            u64::from(GENERIC_READ | GENERIC_WRITE),
            0,
            OPEN_ALWAYS as u64,
            params,
        ];
        let invalid_handle = if is64 {
            INVALID_HANDLE_VALUE_64
        } else {
            INVALID_HANDLE_VALUE_32
        };
        emu.maps.write_dword(params, 1);
        assert_eq!(
            call(&mut emu, library, "CreateFile2", &open),
            invalid_handle
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        emu.maps.write_dword(params, if is64 { 32 } else { 24 });
        let h = call(&mut emu, library, "CreateFile2", &open);
        assert_ne!(h, invalid_handle);
        assert_eq!(emu.get_last_error(), ERROR_ALREADY_EXISTS);
        emu.cfg.cwd_path = r"C:\Windows".to_owned();
        for (api, wide) in [
            ("GetFinalPathNameByHandleA", false),
            ("GetFinalPathNameByHandleW", true),
        ] {
            let expected = format!(r"\\?\C:\extended-open\{name}");
            let needed = call(&mut emu, library, api, &[h, 0, 0, 0]);
            assert_eq!(needed, expected.len() as u64 + 1);
            emu.maps.write_dword(output, MARKER);
            assert_eq!(
                call(&mut emu, library, api, &[h, output, needed - 1, 0]),
                needed
            );
            assert_eq!(emu.maps.read_dword(output), Some(MARKER));
            assert_eq!(
                call(&mut emu, library, api, &[h, output, needed, 0]),
                needed - 1
            );
            let path = if wide {
                emu.maps.read_wide_string(output)
            } else {
                emu.maps.read_string(output)
            };
            assert_eq!(path, expected);
        }
        emu.maps.write_qword(output, 8);
        let set_length = [h, u64::from(FILE_END_OF_FILE_INFO_CLASS), output, 8];
        assert_eq!(
            call(&mut emu, library, "SetFileInformationByHandle", &set_length),
            1
        );
        assert_eq!(call(&mut emu, library, "GetFileSize", &[h, 0]), 8);
        assert_eq!(
            call(
                &mut emu,
                library,
                "SetFilePointer",
                &[h, 0, 0, u64::from(FILE_CURRENT)]
            ),
            0
        );
        assert_eq!(call(&mut emu, library, "CloseHandle", &[h]), 1);
        assert_eq!(
            call(
                &mut emu,
                library,
                "GetFinalPathNameByHandleW",
                &[h, output, 64, 0]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        emu.maps
            .write_wide_string(data, r"C:\extended-open\missing-parent\new.bin");
        assert_eq!(
            call(&mut emu, library, "CreateFile2", &open),
            invalid_handle
        );
        assert_eq!(emu.get_last_error(), ERROR_PATH_NOT_FOUND);
        assert!(!dir.join("missing-parent").exists());
    }
}

#[test]
fn file_search_walks_guest_entries_and_keeps_each_cursor() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/search-family");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("first.bin"), b"one").unwrap();
    fs::write(dir.join("second.bin"), b"twice").unwrap();
    fs::write(dir.join("ignored.txt"), b"").unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        emu.cfg.cwd_path = r"C:\search-family".to_owned();
        let out = data + 512;
        let (first, next) = if wide {
            ("FindFirstFileExW", "FindNextFileW")
        } else {
            ("FindFirstFileExA", "FindNextFileA")
        };
        if wide {
            emu.maps.write_wide_string(data, "*.BIN");
        } else {
            emu.maps.write_string(data, "*.BIN");
        }
        let args = [data, 1, out, 0, 0, 0];
        let a = call(&mut emu, library, first, &args);
        let b = call(&mut emu, library, first, &args);
        assert_ne!(a, b);
        let name = |emu: &Emu| {
            if wide {
                emu.maps.read_wide_string(out + 44)
            } else {
                emu.maps.read_string(out + 44)
            }
        };
        assert_eq!(
            (name(&emu), emu.maps.read_dword(out + 32)),
            ("first.bin".to_owned(), Some(3))
        );
        assert_eq!(call(&mut emu, library, next, &[a, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        for h in [a, b] {
            assert_eq!(call(&mut emu, library, next, &[h, out]), 1);
            assert_eq!(
                (name(&emu), emu.maps.read_dword(out + 32)),
                ("second.bin".to_owned(), Some(5))
            );
            assert_eq!(call(&mut emu, library, next, &[h, out]), 0);
            assert_eq!(emu.get_last_error(), ERROR_NO_MORE_FILES);
            assert_eq!(call(&mut emu, library, "FindClose", &[h]), 1);
            assert_eq!(call(&mut emu, library, "FindClose", &[h]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
    }
}

#[test]
fn disk_and_volume_queries_agree_on_drive_geometry_and_output_width() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let api = |name: &str| format!("{name}{}", if wide { "W" } else { "A" });
        assert_eq!(call(&mut emu, library, "GetLogicalDrives", &[]), 4);
        assert_eq!(
            call(&mut emu, library, &api("GetLogicalDriveStrings"), &[0, 0]),
            5
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                &api("GetLogicalDriveStrings"),
                &[5, data]
            ),
            4
        );
        assert_eq!(call(&mut emu, library, &api("GetDriveType"), &[data]), 3);
        let a = data + 64;
        assert_eq!(
            call(
                &mut emu,
                library,
                &api("GetDiskFreeSpace"),
                &[data, a, a + 8, a + 16, a + 24]
            ),
            1
        );
        let cluster = u64::from(emu.maps.read_dword(a).unwrap())
            * u64::from(emu.maps.read_dword(a + 8).unwrap());
        let free = cluster * u64::from(emu.maps.read_dword(a + 16).unwrap());
        let total = cluster * u64::from(emu.maps.read_dword(a + 24).unwrap());
        assert_eq!(
            call(
                &mut emu,
                library,
                &api("GetDiskFreeSpaceEx"),
                &[data, a, a + 8, a + 16]
            ),
            1
        );
        assert_eq!(
            [a, a + 8, a + 16].map(|p| emu.maps.read_qword(p)),
            [Some(free), Some(total), Some(free)]
        );
        emu.maps.write_dword(a, MARKER);
        assert_eq!(
            call(
                &mut emu,
                library,
                &api("GetVolumeInformation"),
                &[data, 0, 0, a, 0, 0, a + 64, 1]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(a), Some(MARKER));
        assert_eq!(
            call(
                &mut emu,
                library,
                &api("GetVolumeInformation"),
                &[data, 0, 0, a, 0, 0, a + 64, 5]
            ),
            1
        );
        assert_ne!(emu.maps.read_dword(a), Some(MARKER));
    }
}

#[test]
fn temporary_file_names_and_attributes_refer_to_the_guest_file() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/temp-family");
    fs::create_dir_all(&dir).unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let prefix = data + 128;
        let output = data + 256;
        let suffix = if wide { "W" } else { "A" };
        if wide {
            emu.maps.write_wide_string(data, r"C:\temp-family");
            emu.maps.write_wide_string(prefix, "Test");
        } else {
            emu.maps.write_string(data, r"C:\temp-family");
            emu.maps.write_string(prefix, "Test");
        }
        let temp = format!("GetTempFileName{suffix}");
        assert_eq!(
            call(
                &mut emu,
                library,
                &temp,
                &[data, prefix, 0x1234_abcd, output]
            ),
            0xabcd
        );
        let path = if wide {
            emu.maps.read_wide_string(output)
        } else {
            emu.maps.read_string(output)
        };
        assert_eq!(path, r"C:\temp-family\TesABCD.tmp");
        assert!(!dir.join("tesabcd.tmp").exists());
        assert_ne!(
            call(&mut emu, library, &temp, &[data, prefix, 0, output]),
            0
        );
        let set = format!("SetFileAttributes{suffix}");
        let get = format!("GetFileAttributes{suffix}");
        let directory_flags =
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY;
        emu.set_last_error(MARKER as u64);
        assert_eq!(
            call(&mut emu, library, &set, &[data, directory_flags as u64]),
            1
        );
        assert_eq!(emu.get_last_error(), MARKER as u64);
        assert_eq!(
            call(&mut emu, library, &get, &[data]),
            directory_flags as u64
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                &set,
                &[data, FILE_ATTRIBUTE_NORMAL as u64]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, library, &get, &[data]),
            FILE_ATTRIBUTE_DIRECTORY as u64
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                &set,
                &[output, FILE_ATTRIBUTE_DIRECTORY as u64]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, library, &get, &[output]),
            FILE_ATTRIBUTE_NORMAL as u64
        );
        for attr in [
            FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_ARCHIVE,
            FILE_ATTRIBUTE_NORMAL,
        ] {
            assert_eq!(call(&mut emu, library, &set, &[output, attr as u64]), 1);
            assert_eq!(call(&mut emu, library, &get, &[output]), attr as u64);
            let info = output + 2 * MAX_PATH as u64;
            let extended = format!("GetFileAttributesEx{suffix}");
            assert_eq!(call(&mut emu, library, &extended, &[output, 0, info]), 1);
            assert_eq!(emu.maps.read_dword(info), Some(attr as u32));
            let find = format!("FindFirstFile{suffix}");
            let search = call(&mut emu, library, &find, &[output, info]);
            assert_eq!(emu.maps.read_dword(info), Some(attr as u32));
            assert_eq!(call(&mut emu, library, "FindClose", &[search]), 1);
        }
        assert_eq!(
            call(&mut emu, library, &format!("DeleteFile{suffix}"), &[output]),
            1
        );
        assert_eq!(
            call(&mut emu, library, &set, &[data, directory_flags as u64]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                &format!("RemoveDirectory{suffix}"),
                &[data]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                &format!("CreateDirectory{suffix}"),
                &[data, 0]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, library, &get, &[data]),
            FILE_ATTRIBUTE_DIRECTORY as u64
        );
    }
}

#[test]
fn native_directory_scan_tracks_byte_counts_and_does_not_skip_a_short_record() {
    const NAME_OFFSET: u64 = 94;
    const FILE_NAME_LENGTH: u64 = 60;
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/listing");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("test.txt"), b"abc").unwrap();
    for is64 in [false, true] {
        let (mut emu, path) = helpers::prepare_file_api(is64, sandbox.path());
        let io = path + 128;
        let info = io + pointer_size(&emu);
        let buf = path + 256;
        emu.maps.write_wide_string(path, r"C:\listing");
        let handle = call(
            &mut emu,
            "kernel32.dll",
            "CreateFileW",
            &[
                path,
                FILE_LIST_DIRECTORY as u64,
                0,
                0,
                OPEN_EXISTING as u64,
                FILE_FLAG_BACKUP_SEMANTICS as u64,
                0,
            ],
        );
        let query = |emu: &mut Emu, single, restart, size| {
            let status = call(
                emu,
                "ntdll.dll",
                "NtQueryDirectoryFile",
                &[
                    handle,
                    0,
                    0,
                    0,
                    io,
                    buf,
                    size,
                    FILE_BOTH_DIRECTORY_INFORMATION as u64,
                    single,
                    0,
                    restart,
                ],
            );
            assert_eq!(read_pointer(emu, io), Some(status));
            (status, read_pointer(emu, info).unwrap())
        };
        assert_eq!(
            query(&mut emu, 1, 0, 512),
            (STATUS_SUCCESS, NAME_OFFSET + 2)
        );
        assert_eq!(emu.maps.read_dword(buf), Some(0));
        assert_eq!(emu.maps.read_word(buf + NAME_OFFSET), Some(b'.' as u16));
        assert_eq!(query(&mut emu, 0, 0, 96), (STATUS_SUCCESS, 0));
        assert_eq!(
            query(&mut emu, 0, 0, 512),
            (STATUS_SUCCESS, 104 + NAME_OFFSET + 16)
        );
        assert_eq!(emu.maps.read_dword(buf), Some(104));
        assert_eq!(emu.maps.read_dword(buf + 104 + FILE_NAME_LENGTH), Some(16));
        assert_eq!(emu.maps.read_dword(buf + 104), Some(0));
        assert_eq!(query(&mut emu, 0, 0, 512), (STATUS_NO_MORE_FILES, 0));
        assert_eq!(
            query(&mut emu, 1, 1, 512),
            (STATUS_SUCCESS, NAME_OFFSET + 2)
        );
        let descriptor = io + 32;
        let filter = descriptor + 16;
        let width = pointer_size(&emu);
        let pattern = "*.TXT";
        let length = (pattern.encode_utf16().count() * size_of::<u16>()) as u16;
        emu.maps.write_wide_string(filter, pattern);
        emu.maps.write_word(descriptor, length);
        emu.maps.write_word(descriptor + 2, length + 2);
        assert!(write_pointer(&mut emu, descriptor + width, filter));
        let flags = SL_RESTART_SCAN | SL_RETURN_SINGLE_ENTRY;
        let args = [
            handle,
            0,
            0,
            0,
            io,
            buf,
            512,
            FILE_BOTH_DIRECTORY_INFORMATION as u64,
            flags as u64,
            descriptor,
        ];
        let stack = emu.sp();
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtQueryDirectoryFileEx", &args),
            STATUS_SUCCESS
        );
        assert_eq!(emu.sp(), stack);
        assert_eq!(emu.maps.read_dword(buf + FILE_NAME_LENGTH), Some(16));
        assert_eq!(read_pointer(&emu, info), Some(NAME_OFFSET + 16));
        assert_eq!(query(&mut emu, 1, 0, 512), (STATUS_NO_MORE_FILES, 0));
        assert_eq!(
            query(&mut emu, 1, 1, 512),
            (STATUS_SUCCESS, NAME_OFFSET + 16)
        );
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[handle]),
            STATUS_SUCCESS
        );
    }
}

#[test]
fn directory_information_resumes_on_the_file_object_and_restarts_on_request() {
    const FILE_NAME_LENGTH: u64 = 60;
    const END_OF_FILE: u64 = 40;
    const FILE_ID: u64 = 96;
    const EA_SIZE: u64 = 64;
    let classes = [
        (
            FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS,
            FILE_ID_BOTH_DIRECTORY_INFO_CLASS,
            104u64,
            112u64,
        ),
        (
            FILE_FULL_DIRECTORY_RESTART_INFO_CLASS,
            FILE_FULL_DIRECTORY_INFO_CLASS,
            68,
            72,
        ),
    ];
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/listing");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("test-abc.txt"), b"abc").unwrap();
    for (is64, library, (restart, next, header, minimum)) in
        iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"], classes)
    {
        let first = restart as u64;
        let next = next as u64;
        let (mut emu, path) = helpers::prepare_file_api(is64, sandbox.path());
        let buffer = path + 256;
        emu.maps.write_wide_string(path, r"C:\listing");
        let open = |emu: &mut Emu, access| {
            call(
                emu,
                library,
                "CreateFileW",
                &[
                    path,
                    access,
                    0,
                    0,
                    OPEN_EXISTING as u64,
                    FILE_FLAG_BACKUP_SEMANTICS as u64,
                    0,
                ],
            )
        };
        let query = |emu: &mut Emu, handle, class, size| {
            call(
                emu,
                library,
                "GetFileInformationByHandleEx",
                &[handle, class, buffer, size],
            )
        };
        let denied = open(&mut emu, 0);
        assert_eq!(query(&mut emu, denied, first, minimum), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, library, "CloseHandle", &[denied]), 1);
        let handle = open(&mut emu, FILE_LIST_DIRECTORY as u64);
        let duplicate = emu
            .handle_management
            .duplicate_file_handle(handle, 0)
            .unwrap();
        emu.maps.memset(buffer, 0xa5, 512);
        assert_eq!(query(&mut emu, handle, first, minimum - 1), 0);
        assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
        assert_eq!(emu.maps.read_byte(buffer), Some(0xa5));
        assert_eq!(query(&mut emu, handle, first, minimum), 1);
        assert_eq!(emu.maps.read_dword(buffer), Some(0));
        assert_eq!(emu.maps.read_dword(buffer + FILE_NAME_LENGTH), Some(2));
        assert_eq!(emu.maps.read_word(buffer + header), Some(b'.' as u16));
        assert_eq!(emu.maps.read_byte(buffer + minimum), Some(0xa5));
        assert_eq!(query(&mut emu, duplicate, next, 512), 1);
        let offset = emu.maps.read_dword(buffer).unwrap() as u64;
        assert_eq!(offset, minimum);
        let item = buffer + offset;
        assert_eq!(emu.maps.read_dword(item), Some(0));
        assert_eq!(emu.maps.read_qword(item + END_OF_FILE), Some(3));
        assert_eq!(emu.maps.read_dword(item + EA_SIZE), Some(0));
        if restart == FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS {
            assert_ne!(emu.maps.read_qword(item + FILE_ID), Some(0));
        }
        let expected = "test-abc.txt"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(
            emu.maps.read_dword(item + FILE_NAME_LENGTH),
            Some(expected.len() as u32)
        );
        assert_eq!(
            emu.maps
                .try_read_bytes(item + header, expected.len())
                .unwrap()
                .as_ref(),
            expected.as_slice()
        );
        assert_eq!(query(&mut emu, handle, next, 512), 0);
        assert_eq!(emu.get_last_error(), ERROR_NO_MORE_FILES);
        assert_eq!(query(&mut emu, duplicate, first, 512), 1);
        assert_eq!(emu.maps.read_dword(buffer), Some(minimum as u32));
        assert_eq!(emu.maps.read_dword(buffer + minimum), Some(minimum as u32));
        for h in [duplicate, handle] {
            assert_eq!(call(&mut emu, library, "CloseHandle", &[h]), 1);
        }
    }
}

#[test]
fn file_paths_sizes_and_directory_handles_use_existing_entries() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/file-path-family");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("long file name.txt"), b"123456").unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let out = data + 256;
        emu.cfg.cwd_path = r"C:\file-path-family".to_owned();
        let text = "long file name.txt";
        if wide {
            emu.maps.write_wide_string(data, text);
        } else {
            emu.maps.write_string(data, text);
        }
        let suffix = if wide { "W" } else { "A" };
        for name in ["GetShortPathName", "GetLongPathName"] {
            let api = format!("{name}{suffix}");
            assert_eq!(
                call(&mut emu, library, &api, &[data, 0, 0]),
                text.len() as u64 + 1
            );
            assert_eq!(
                call(&mut emu, library, &api, &[data, out, 64]),
                text.len() as u64
            );
        }
        emu.maps.write_qword(out, u64::MAX);
        assert_eq!(
            call(
                &mut emu,
                library,
                &format!("GetCompressedFileSize{suffix}"),
                &[data, out]
            ),
            6
        );
        assert_eq!(
            emu.maps.read_qword(out),
            Some((u32::MAX as u64) << u32::BITS)
        );
        emu.maps.write_wide_string(data, r"C:\file-path-family");
        let h = call(
            &mut emu,
            library,
            "CreateFileW",
            &[
                data,
                0,
                0,
                0,
                OPEN_EXISTING as u64,
                FILE_FLAG_BACKUP_SEMANTICS as u64,
                0,
            ],
        );
        assert_eq!(call(&mut emu, library, "GetFileType", &[h]), FILE_TYPE_DISK);
        assert_eq!(call(&mut emu, library, "CloseHandle", &[h]), 1);
        assert_eq!(
            call(&mut emu, library, "GetFileType", &[h]),
            FILE_TYPE_UNKNOWN
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn legacy_descriptors_do_not_identify_windows_objects() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare(is64);
        let kernel = "kernel32.dll";
        let pid = call(&mut emu, kernel, "GetCurrentProcessId", &[]);
        let tid = call(&mut emu, kernel, "GetCurrentThreadId", &[]);
        for (api, uri) in [
            ("GetFileType", "stdio://stdout".to_string()),
            ("GetProcessId", format!("pid://{pid}")),
            ("GetThreadId", format!("tid://{tid}")),
        ] {
            let handle = helper::handler_create(&uri);
            let result = call(&mut emu, kernel, api, &[handle]);
            helper::handler_close(handle);
            assert_eq!(result, 0, "{api}");
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE, "{api}");
        }
    }
}

#[test]
fn completion_ports_share_packets_across_win32_and_nt_calls() {
    const KERNEL: &str = "kernel32.dll";
    const BASE: &str = "kernelbase.dll";
    const POST: &str = "PostQueuedCompletionStatus";
    const GET: &str = "GetQueuedCompletionStatus";
    const BATCH: &str = "GetQueuedCompletionStatusEx";

    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        emu.set_api_mode(ApiMode::Strict);
        let create = [INVALID_HANDLE_VALUE_64, 0, 0, 0];
        let port = call(&mut emu, KERNEL, "CreateIoCompletionPort", &create);
        assert_ne!(port, 0);
        let key = data + 0x100;
        let overlapped = data + 0x200;
        let bytes_out = data;
        let key_out = data + 8;
        let overlapped_out = data + 16;
        let single = [port, bytes_out, key_out, overlapped_out, 0];
        let entries = data + 32;
        let batch = [port, entries, 2, bytes_out, 0, 0];

        assert_eq!(call(&mut emu, BASE, POST, &[port, 7, key, overlapped]), 1);
        assert_eq!(call(&mut emu, BASE, GET, &single), 1);
        assert_eq!(emu.maps.read_dword(bytes_out), Some(7));
        assert_eq!(read_pointer(&emu, key_out), Some(key));
        assert_eq!(read_pointer(&emu, overlapped_out), Some(overlapped));

        assert_eq!(call(&mut emu, KERNEL, GET, &single), 0);
        assert_eq!(emu.get_last_error(), WAIT_TIMEOUT);
        assert_eq!(read_pointer(&emu, overlapped_out), Some(0));
        assert_eq!(emu.maps.read_dword(bytes_out), Some(7));
        assert_eq!(read_pointer(&emu, key_out), Some(key));

        let failed = [port, key, overlapped, STATUS_CANCELLED, 11];
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtSetIoCompletion", &failed),
            STATUS_SUCCESS
        );
        assert_eq!(call(&mut emu, KERNEL, POST, &[port, 13, key + 1, 0]), 1);
        for (buffer, capacity, count) in [
            (0, 2, bytes_out),
            (entries, u32::MAX as u64, bytes_out),
            (entries, 2, 0),
        ] {
            let invalid = [port, buffer, capacity, count, 0, 0];
            assert_eq!(call(&mut emu, KERNEL, BATCH, &invalid), 0);
            assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtRemoveIoCompletionEx", &invalid),
                STATUS_ACCESS_VIOLATION
            );
        }
        assert_eq!(call(&mut emu, BASE, BATCH, &batch), 1);
        assert_eq!(emu.maps.read_dword(bytes_out), Some(2));

        let word = pointer_size(&emu);
        let next = entries + 4 * word;
        assert_eq!(read_pointer(&emu, entries), Some(key));
        assert_eq!(read_pointer(&emu, entries + word), Some(overlapped));
        assert_eq!(
            read_pointer(&emu, entries + 2 * word),
            Some(STATUS_CANCELLED)
        );
        assert_eq!(emu.maps.read_dword(entries + 3 * word), Some(11));
        assert_eq!(read_pointer(&emu, next), Some(key + 1));
        assert_eq!(read_pointer(&emu, next + word), Some(0));
        assert_eq!(emu.maps.read_dword(next + 3 * word), Some(13));

        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtSetIoCompletion", &failed),
            STATUS_SUCCESS
        );
        assert_eq!(call(&mut emu, BASE, GET, &single), 0);
        assert_eq!(emu.get_last_error(), ERROR_OPERATION_ABORTED);
        assert_eq!(read_pointer(&emu, overlapped_out), Some(overlapped));
        assert_eq!(call(&mut emu, BASE, "CloseHandle", &[port]), 1);
        assert_eq!(call(&mut emu, KERNEL, POST, &[port, 1, key, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn completion_ports_wake_waiters_on_post_and_close() {
    const DLL: &str = "kernel32.dll";

    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        emu.enable_threading(true);
        let create = [INVALID_HANDLE_VALUE_64, 0, 0, 0];
        let port = call(&mut emu, DLL, "CreateIoCompletionPort", &create);
        assert_ne!(port, 0);
        let worker = [0, 0, FILE_PROVIDER_CODE, 0, 0, 0];
        assert_ne!(call(&mut emu, DLL, "CreateThread", &worker), 0);
        let output = data + 16;
        let wait = [port, data, data + 8, output, INFINITE as u64];

        call(&mut emu, DLL, "GetQueuedCompletionStatus", &wait);
        assert!(!emu.threads[0].is_runnable(emu.tick));
        emu = roundtrip_snapshot(&emu);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        let packet = [port, 12, 42, data + 64];
        assert_eq!(
            call(&mut emu, DLL, "PostQueuedCompletionStatus", &packet),
            1
        );
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.regs().rax, 1);
        assert_eq!(emu.maps.read_dword(data), Some(12));
        assert_eq!(read_pointer(&emu, data + 8), Some(42));
        assert_eq!(read_pointer(&emu, output), Some(data + 64));

        call(&mut emu, DLL, "GetQueuedCompletionStatus", &wait);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(call(&mut emu, DLL, "CloseHandle", &[port]), 1);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.regs().rax, 0);
        assert_eq!(emu.get_last_error(), ERROR_ABANDONED_WAIT_0);
        assert_eq!(read_pointer(&emu, output), Some(0));
    }
}

#[test]
fn unsupported_file_operations_stop_without_closing_the_input_handle() {
    for (is64, library, (name, slots)) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [
            ("CreateIoCompletionPort", 4),
            ("ReadFileEx", 5),
            ("LockFile", 5),
            ("FlushViewOfFile", 2),
            ("LZRead", 3),
            ("Wow64DisableWow64FsRedirection", 1)
        ]
    ) {
        let (mut emu, _) = prepare(is64);
        emu.set_api_mode(ApiMode::Strict);
        let handle = helper::handler_create("file-policy://caller-owned");
        let invoke = |emu: &mut Emu| helpers::invoke_winapi_export(emu, library, name);
        let mut args = vec![0; slots];
        args[0] = handle;
        helpers::with_winapi_args(&mut emu, invoke, &args);
        let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
        assert_eq!(
            outcome.disposition,
            ApiDisposition::Stopped(ApiStopReason::StrictPolicy)
        );
        assert_eq!(outcome.call.name, name);
        assert_eq!(outcome.call.library, library.trim_end_matches(".dll"));
        assert!(helper::handler_exist(handle));
        helper::handler_close(handle);
    }
}

#[test]
fn legacy_lz_copy_handles_plain_files_overlap_and_truncation() {
    const OF_CREATE: u64 = 0x1000;
    const LZERROR_READ: i32 = -3;
    const LZERROR_BADINHANDLE: i32 = -1;
    const LZ: &str = "lz32.dll";
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/lz");
    fs::create_dir_all(&dir).unwrap();
    // Two literals and a six-byte match that overlaps its source in the ring.
    let stream = b"SZDD\x88\xf0\x27\x33A\0\x08\0\0\0\x03AB\xf0\xf3";
    for is64 in [false, true] {
        let (mut emu, name) = helpers::prepare_file_api(is64, sandbox.path());
        emu.cfg.cwd_path = r"C:\lz".to_owned();
        let info = name + 256;
        for (input, expected) in [
            (stream.as_slice(), 8),
            (b"plain", 5),
            (&stream[..stream.len() - 1], LZERROR_READ),
        ] {
            fs::write(dir.join("in.bin"), input).unwrap();
            emu.maps.write_string(name, "in.bin");
            let src = call_winapi_import(&mut emu, LZ, "LZOpenFileA", &[name, info, 0]);
            assert!((src as i32) >= 0);
            assert_eq!(emu.maps.read_string(info + 8), r"C:\lz\in.bin");
            emu.maps.write_wide_string(name, "out.bin");
            let dst = call_winapi_import(&mut emu, LZ, "LZOpenFileW", &[name, info, OF_CREATE]);
            assert!((dst as i32) >= 0);
            emu.set_last_error(ERROR_INVALID_DATA);
            assert_eq!(
                call_winapi_import(&mut emu, LZ, "LZCopy", &[src, dst]) as i32,
                expected
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
            call_winapi_import(&mut emu, LZ, "LZClose", &[src]);
            assert_eq!(
                call_winapi_import(&mut emu, LZ, "LZCopy", &[src, dst]) as i32,
                LZERROR_BADINHANDLE
            );
            call_winapi_import(&mut emu, LZ, "LZClose", &[dst]);
            let expected_bytes = match expected {
                8 => b"ABABABAB".as_slice(),
                5 => b"plain",
                _ => b"",
            };
            assert_eq!(fs::read(dir.join("out.bin")).unwrap(), expected_bytes);
        }
    }
}

#[test]
fn legacy_file_io_shares_contents_position_and_truncation_with_win32() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/legacy-io");
    fs::create_dir_all(&dir).unwrap();
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        emu.cfg.cwd_path = r"C:\legacy-io".to_owned();
        emu.maps.write_string(data, &format!("file-{is64}.txt"));
        let dll = "kernel32.dll";
        let h = call(&mut emu, dll, "_lcreat", &[data, 0]);
        assert_ne!(h, u32::MAX as u64);
        let buffer = data + 128;
        emu.maps.write_string(buffer, "abcde");
        assert_eq!(call(&mut emu, dll, "_lwrite", &[h, buffer, 5]), 5);
        assert_eq!(call(&mut emu, dll, "_llseek", &[h, 3, 0]), 3);
        assert_eq!(call(&mut emu, dll, "_hwrite", &[h, 0, 0]), 0);
        assert_eq!(call(&mut emu, "kernelbase.dll", "GetFileSize", &[h, 0]), 3);
        assert_eq!(call(&mut emu, dll, "_lclose", &[h]), 0);
        let h = call(&mut emu, dll, "_lopen", &[data, 0]);
        assert_eq!(call(&mut emu, dll, "_hread", &[h, buffer, 8]), 3);
        assert_eq!(call(&mut emu, dll, "_lread", &[h, buffer, 8]), 0);
        assert_eq!(call(&mut emu, dll, "_lclose", &[h]), 0);
        assert_eq!(call(&mut emu, dll, "_lclose", &[h]), u32::MAX as u64);
    }
}

#[test]
fn filesystem_image_queries_use_guest_images_and_machine_types() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/image-kind");
    fs::create_dir_all(&dir).unwrap();
    for (name, data) in [
        ("a.exe", helpers::LOADER32),
        ("b.exe", helpers::LOADER64),
        ("plain", &b"plain"[..]),
    ] {
        fs::write(dir.join(name), data).unwrap();
    }
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, p) = helpers::prepare_file_api(is64, sandbox.path());
        let out = p + 256;
        emu.cfg.cwd_path = r"C:\image-kind".to_owned();
        for (file, kind) in [("a.exe", Some(0)), ("b.exe", Some(6)), ("plain", None)] {
            emu.maps.write_wide_string(p, file);
            emu.maps.write_dword(out, MARKER);
            assert_eq!(
                call(&mut emu, library, "GetBinaryTypeW", &[p, out]),
                u64::from(kind.is_some())
            );
            assert_eq!(emu.maps.read_dword(out), Some(kind.unwrap_or(MARKER)));
        }
        assert_ne!(
            call(
                &mut emu,
                library,
                "GetSystemWow64Directory2W",
                &[out, 128, u64::from(COFF_MACHINE_X86)]
            ),
            0
        );
        assert!(emu.maps.read_wide_string(out).ends_with(r"\SysWOW64"));
        assert_eq!(
            call(
                &mut emu,
                library,
                "GetSystemWow64Directory2W",
                &[out, 128, u64::from(COFF_MACHINE_X86_64)]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_BAD_ARGUMENTS);
    }
}

#[test]
fn explicit_file_search_returns_the_first_match_and_filename_pointer() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/search-list");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("tool.exe"), b"fixture").unwrap();
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let out = data + 256;
        let part = data + 600;
        let (name, extension) = (data + 128, data + 160);
        for (p, s) in [
            (data, r"C:\missing;C:\search-list"),
            (name, "tool"),
            (extension, ".exe"),
        ] {
            if wide {
                emu.maps.write_wide_string(p, s);
            } else {
                emu.maps.write_string(p, s);
            }
        }
        let api = if wide { "SearchPathW" } else { "SearchPathA" };
        let expected = r"C:\search-list\tool.exe";
        assert_eq!(
            call(
                &mut emu,
                library,
                api,
                &[data, name, extension, 128, out, part]
            ),
            expected.len() as u64
        );
        let ptr = if is64 {
            emu.maps.read_qword(part).unwrap()
        } else {
            u64::from(emu.maps.read_dword(part).unwrap())
        };
        assert_eq!(
            ptr,
            out + r"C:\search-list\".len() as u64 * if wide { 2 } else { 1 }
        );
        let leaf = if wide {
            emu.maps.read_wide_string(ptr)
        } else {
            emu.maps.read_string(ptr)
        };
        assert_eq!(leaf, "tool.exe");
    }
}

#[test]
fn pipe_endpoints_preserve_queue_direction_and_broken_pipe() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let first = data;
        let second = data + 8;
        let buf = data + 32;
        let count = data + 64;
        let k = "kernel32.dll";
        let kb = "kernelbase.dll";
        assert_eq!(call(&mut emu, k, "CreatePipe", &[first, second, 0, 0]), 1);
        let reader = read_pointer(&emu, first).unwrap();
        let writer = read_pointer(&emu, second).unwrap();
        assert_ne!(reader, writer);
        assert_eq!(call(&mut emu, kb, "GetFileType", &[reader]), FILE_TYPE_PIPE);
        assert!(emu.maps.write_bytes(buf, b"hello"));
        assert_eq!(
            call(&mut emu, kb, "WriteFile", &[writer, buf, 5, count, 0]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                k,
                "PeekNamedPipe",
                &[reader, buf, 2, count, count + 4, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(count + 4), Some(5));
        assert_eq!(call(&mut emu, k, "CloseHandle", &[writer]), 1);
        assert_eq!(
            call(&mut emu, kb, "ReadFile", &[reader, buf, 3, count, 0]),
            1
        );
        assert_eq!(emu.maps.read_bytes(buf, 3).as_ref(), b"hel");
        assert_eq!(
            call(&mut emu, k, "ReadFile", &[reader, buf, 4, count, 0]),
            1
        );
        assert_eq!(emu.maps.read_bytes(buf, 2).as_ref(), b"lo");
        assert_eq!(
            call(&mut emu, k, "ReadFile", &[reader, buf, 4, count, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_BROKEN_PIPE);
        assert_eq!(call(&mut emu, k, "CreatePipe", &[first, 0, 0, 0]), 0);
        assert_eq!(read_pointer(&emu, first), Some(reader));
    }
}

#[test]
fn local_named_pipe_and_mailslot_clients_open_through_create_file() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let k = "kernel32.dll";
        let kb = "kernelbase.dll";
        let buf = data + 256;
        let count = buf + 32;
        for mailslot in [false, true] {
            let name = if mailslot {
                r"\\.\mailslot\queue"
            } else {
                r"\\.\pipe\queue"
            };
            emu.maps.write_wide_string(data, name);
            let (api, args) = if mailslot {
                ("CreateMailslotW", vec![data, 8, 0, 0])
            } else {
                (
                    "CreateNamedPipeW",
                    vec![data, PIPE_ACCESS_DUPLEX.into(), 0, 1, 64, 64, 0, 0],
                )
            };
            let server = call(&mut emu, kb, api, &args);
            assert!(server != 0 && server <= u64::from(u32::MAX - 1));
            emu.maps.write_string(data, name);
            let access = if mailslot {
                GENERIC_WRITE
            } else {
                GENERIC_READ | GENERIC_WRITE
            };
            let client = call(
                &mut emu,
                k,
                "CreateFileA",
                &[data, access.into(), 0, 0, OPEN_EXISTING as u64, 0, 0],
            );
            assert!(client != server && client <= u64::from(u32::MAX - 1));
            assert!(emu.maps.write_bytes(buf, b"abc"));
            assert_eq!(
                call(&mut emu, k, "WriteFile", &[client, buf, 3, count, 0]),
                1
            );
            if mailslot {
                assert_eq!(call(&mut emu, k, "SetMailslotInfo", &[server, 13]), 1);
                assert_eq!(
                    call(
                        &mut emu,
                        kb,
                        "GetMailslotInfo",
                        &[server, count, count + 4, count + 8, count + 12]
                    ),
                    1
                );
                assert_eq!(emu.maps.read_dword(count + 4), Some(3));
                assert_eq!(emu.maps.read_dword(count + 8), Some(1));
                assert_eq!(emu.maps.read_dword(count + 12), Some(13));
                assert_eq!(
                    call(&mut emu, k, "ReadFile", &[server, buf, 2, count, 0]),
                    0
                );
            } else {
                assert_eq!(call(&mut emu, k, "ConnectNamedPipe", &[server, 0]), 0);
                assert_eq!(emu.get_last_error(), ERROR_PIPE_CONNECTED);
            }
            let mut restored = roundtrip_snapshot(&emu);
            assert_eq!(
                call(&mut restored, kb, "ReadFile", &[server, buf, 8, count, 0]),
                1
            );
            assert_eq!(restored.maps.read_bytes(buf, 3).as_ref(), b"abc");
            if !mailslot {
                assert_eq!(call(&mut restored, k, "DisconnectNamedPipe", &[server]), 1);
                assert_eq!(
                    call(&mut restored, k, "WriteFile", &[client, buf, 1, count, 0]),
                    0
                );
            }
            assert_eq!(call(&mut emu, k, "CloseHandle", &[client]), 1);
            assert_eq!(call(&mut emu, k, "CloseHandle", &[server]), 1);
        }
    }
}

#[test]
fn shell_path_views_use_guest_character_offsets_on_both_dlls() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let output = data + 128;
        for dll in ["kernelbase.dll", "shlwapi.dll"] {
            // One CP1252 byte and one unpaired UTF-16 unit each occupy one guest character.
            assert!(
                emu.maps
                    .write_bytes(data, &[0xe9, b'\\', b'a', b'.', b'x', 0])
            );
            assert_eq!(call(&mut emu, dll, "PathFindExtensionA", &[data]), data + 3);
            assert_eq!(call(&mut emu, dll, "PathFindFileNameA", &[data]), data + 2);
            let units = [0xd800u16, 92, 97, 46, 120, 0];
            for (i, c) in units.into_iter().enumerate() {
                assert!(emu.maps.write_word(data + 2 * i as u64, c));
            }
            assert_eq!(call(&mut emu, dll, "PathFindExtensionW", &[data]), data + 6);
            assert_eq!(call(&mut emu, dll, "PathFindFileNameW", &[data]), data + 4);
            for (path, is_root) in [
                (r"C:\", true),
                (r"\\server\share", true),
                (r"\\server\share\", false),
                (r"dir\file", false),
            ] {
                emu.maps.write_wide_string(data, path);
                assert_eq!(
                    call(&mut emu, dll, "PathIsRootW", &[data]),
                    u64::from(is_root)
                );
            }
        }
        emu.maps.write_wide_string(data, "abc.txt");
        assert!(emu.maps.write_qword(output, u64::MAX));
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "PathCchFindExtension",
                &[data, 8, output]
            ),
            S_OK
        );
        assert_eq!(read_pointer(&emu, output), Some(data + 6));
        if !is64 {
            assert_eq!(emu.maps.read_dword(output + 4), Some(u32::MAX));
        }
    }
}

#[test]
fn pathcch_capacity_and_optional_outputs_follow_the_selected_variant() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let dll = "kernelbase.dll";
        let end = data + 64;
        let left = data + 80;
        emu.maps.write_wide_string(data, "abc");
        assert!(emu.maps.write_word(data + 8, 0xcccc));
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PathCchAddBackslashEx",
                &[data, 4, end, left]
            ),
            HRESULT_INSUFFICIENT_BUFFER
        );
        assert_eq!(emu.maps.read_wide_string(data), "abc");
        assert_eq!(emu.maps.read_word(data + 8), Some(0xcccc));
        assert_eq!(read_pointer(&emu, end), Some(0));
        assert_eq!(read_pointer(&emu, left), Some(0));
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PathCchAddBackslashEx",
                &[data, 5, end, left]
            ),
            S_OK
        );
        assert_eq!(read_pointer(&emu, end), Some(data + 8));
        assert_eq!(read_pointer(&emu, left), Some(1));
        assert_eq!(
            call(&mut emu, dll, "PathCchAddBackslash", &[data, 5]),
            S_FALSE
        );
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PathCchRemoveBackslashEx",
                &[data, 5, end, left]
            ),
            S_OK
        );
        assert_eq!(read_pointer(&emu, end), Some(data + 6));
        emu.maps.write_wide_string(data, r"C:\");
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PathCchRemoveBackslashEx",
                &[data, 4, end, left]
            ),
            S_FALSE
        );
        assert_eq!(read_pointer(&emu, end), Some(data + 4));
        assert_eq!(emu.maps.read_wide_string(data), r"C:\");
    }
}

#[test]
fn shell_path_composition_supports_overlapping_input_and_output() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let more = data + 100;
        emu.maps.write_wide_string(data, r"C:\base");
        emu.maps.write_wide_string(more, r"dir\..\file");
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "PathCchCombine",
                &[data, 64, data, more]
            ),
            S_OK
        );
        assert_eq!(emu.maps.read_wide_string(data), r"C:\base\file");
        emu.maps.write_string(data, r"C:\base");
        emu.maps.write_string(more, r"\other");
        assert_eq!(
            call(&mut emu, "shlwapi.dll", "PathCombineA", &[data, data, more]),
            data
        );
        assert_eq!(emu.maps.read_string(data), r"C:\other");
        emu.maps.write_wide_string(data, r"C:\a.");
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "PathCchCanonicalizeEx",
                &[data, 64, data, 0]
            ),
            S_OK
        );
        assert_eq!(emu.maps.read_wide_string(data), r"C:\a");
    }
}

#[test]
fn standard_console_modes_share_the_output_buffer_and_validate_handles() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let mut std =
            |selector: u32| call(&mut emu, "kernel32.dll", "GetStdHandle", &[selector as u64]);
        let input = std(STD_INPUT_HANDLE);
        let output = std(STD_OUTPUT_HANDLE);
        let err = std(STD_ERROR_HANDLE);
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "SetConsoleMode", &[output, 1]),
            1
        );
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetConsoleMode", &[err, data]),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(1));
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetConsoleMode", &[input, data]),
            1
        );
        assert_ne!(emu.maps.read_dword(data), Some(1));
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "GetConsoleMode", &[0, data]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn native_writes_validate_buffers_and_report_bytes_at_the_guest_pointer_width() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let width = pointer_size(&emu);
        let io = data + 16;
        let stdout = call(
            &mut emu,
            "kernel32.dll",
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        let boundary = data + 0x10000;
        for (index, label) in ["nt_write_first", "nt_write_second"]
            .into_iter()
            .enumerate()
        {
            emu.maps
                .create_map(label, boundary + index as u64, 1, Permission::READ_WRITE)
                .unwrap();
        }
        assert!(emu.maps.write_bytes(boundary, b"ok"));
        for (handle, buf, size, expected, bytes) in [
            (stdout, boundary, 2, STATUS_SUCCESS, 2),
            (stdout, 0, 2, STATUS_ACCESS_VIOLATION, 0),
            (0, data, 0, STATUS_INVALID_HANDLE, 0),
        ] {
            emu.maps.write_bytes(io, &[0xa5; 17]);
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "ZwWriteFile",
                    &[handle, 0, 0, 0, io, buf, size, 0, 0]
                ),
                expected
            );
            assert_eq!(read_pointer(&emu, io), Some(expected));
            assert_eq!(read_pointer(&emu, io + width), Some(bytes));
            assert_eq!(emu.maps.read_byte(io + 2 * width), Some(0xa5));
        }
    }
}

#[test]
fn native_path_keeps_dos_devices_and_verbatim_files_in_their_namespaces() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let width = pointer_size(&emu);
        let (descriptor, part) = (data + 256, data + 320);
        for (input, expected, file_part) in [
            ("NUL", r"\??\NUL", None),
            (r"C:\NuL:", r"\??\NuL", None),
            ("COM1", r"\??\COM1", None),
            ("LPT²", r"\??\LPT²", None),
            (r"\\.\NUL", r"\??\NUL", Some("NUL")),
            (r"\\?\C:\NUL", r"\??\C:\NUL", Some("NUL")),
            (
                r"\\server\share\NUL",
                r"\??\UNC\server\share\NUL",
                Some("NUL"),
            ),
            (r"C:\COM10", r"\??\C:\COM10", Some("COM10")),
        ] {
            emu.maps.write_wide_string(data, input);
            write_pointer(&mut emu, part, u64::from(MARKER));
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "RtlDosPathNameToNtPathName_U",
                    &[data, descriptor, part, 0]
                ),
                1,
                "{input}"
            );
            let buffer = read_pointer(&emu, descriptor + width).unwrap();
            let part_address = read_pointer(&emu, part).unwrap();
            assert_eq!(emu.maps.read_wide_string(buffer), expected, "{input}");
            assert_eq!(
                (part_address != 0)
                    .then(|| emu.maps.read_wide_string(part_address))
                    .as_deref(),
                file_part,
                "{input}"
            );
            call(&mut emu, "ntdll.dll", "RtlFreeUnicodeString", &[descriptor]);
        }
        emu.maps
            .write_wide_string(data, r"C:\missing-device-parent\NUL");
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlDosPathNameToNtPathName_U",
                &[data, descriptor, part, 0]
            ),
            0
        );
    }
}

#[test]
fn win32_null_device_discards_writes_and_never_opens_a_host_file() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let count = data + 128;
        for (api, name) in [("CreateFileW", "nul"), ("CreateFileA", r"\\.\NUL")] {
            if api.ends_with('W') {
                emu.maps.write_wide_string(data, name);
            } else {
                emu.maps.write_string(data, name);
            }
            let handle = call(
                &mut emu,
                "kernel32.dll",
                api,
                &[
                    data,
                    (GENERIC_READ | GENERIC_WRITE) as u64,
                    0,
                    0,
                    OPEN_EXISTING as u64,
                    0,
                    0,
                ],
            );
            assert_eq!(
                call(&mut emu, "kernel32.dll", "GetFileType", &[handle]),
                FILE_TYPE_CHAR
            );
            for (method, expected) in [("WriteFile", 4), ("ReadFile", 0)] {
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        method,
                        &[handle, data, 4, count, 0]
                    ),
                    1
                );
                assert_eq!(emu.maps.read_dword(count), Some(expected));
            }
            assert!(emu.emulated_stdout.is_empty());
            assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[handle]), 1);
        }
    }
}

#[test]
fn native_null_device_reads_eof_and_reports_a_character_device() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let width = pointer_size(&emu);
        let (desc, obj, out, io, buf) =
            (data + 128, data + 192, data + 256, data + 288, data + 320);
        for name in [r"\??\NUL", r"\Device\Null", r"\??\C:\NUL"] {
            emu.maps.write_wide_string(data, name);
            let byte_len = (name.encode_utf16().count() * 2) as u16;
            emu.maps.write_word(desc, byte_len);
            emu.maps.write_word(desc + 2, byte_len + 2);
            write_pointer(&mut emu, desc + width, data);
            emu.maps.write_dword(obj, (6 * width) as u32);
            write_pointer(&mut emu, obj + 2 * width, desc);
            emu.maps.write_dword(obj + 3 * width, OBJ_OPENIF);
            write_pointer(&mut emu, io + width, 99);
            let status = call(
                &mut emu,
                "ntdll.dll",
                "NtCreateFile",
                &[
                    out,
                    u64::from(FILE_GENERIC_READ | GENERIC_WRITE),
                    obj,
                    io,
                    0,
                    0,
                    u64::from(FILE_SHARE_READ),
                    u64::from(FILE_OPEN),
                    u64::from(FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT),
                    0,
                    0,
                ],
            );
            if name == r"\??\C:\NUL" {
                assert_eq!(status, STATUS_OBJECT_NAME_NOT_FOUND);
                assert_eq!(read_pointer(&emu, io + width), Some(99));
                continue;
            }
            assert_eq!(status, STATUS_SUCCESS);
            assert_eq!(read_pointer(&emu, io + width), Some(0));
            let file = read_pointer(&emu, out).unwrap();
            assert_eq!(
                call(&mut emu, "kernel32.dll", "GetFileType", &[file]),
                FILE_TYPE_CHAR
            );
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "NtReadFile",
                    &[file, 0, 0, 0, io, buf, 8, 0, 0]
                ),
                STATUS_END_OF_FILE
            );
            assert_eq!(read_pointer(&emu, io), Some(STATUS_END_OF_FILE));
            assert_eq!(read_pointer(&emu, io + width), Some(0));
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "NtWriteFile",
                    &[file, 0, 0, 0, io, buf, 8, 0, 0]
                ),
                STATUS_SUCCESS
            );
            assert_eq!(read_pointer(&emu, io + width), Some(8));
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtClose", &[file]),
                STATUS_SUCCESS
            );
        }
    }
}

#[test]
fn native_symbolic_links_validate_counted_names_and_use_guest_pointer_width() {
    const DLL: &str = "ntdll.dll";
    const QUERY: u64 = 1;
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let width = pointer_size(&emu);
        let desc = data + 0x40;
        let object = data + 0x80;
        let buffer = data + 0x100;
        let returned = data + 0x200;
        emu.maps.write_dword(object, (6 * width) as u32);
        write_pointer(&mut emu, object + 2 * width, desc);
        emu.maps
            .write_dword(object + 3 * width, OBJ_CASE_INSENSITIVE);
        write_pointer(&mut emu, desc + width, buffer);
        emu.maps.write_wide_string(buffer, r"\??\C:");
        emu.maps.write_qword(data, u64::MAX);
        let open =
            |emu: &mut Emu| call(emu, DLL, "NtOpenSymbolicLinkObject", &[data, QUERY, object]);
        assert_eq!(open(&mut emu), STATUS_OBJECT_PATH_SYNTAX_BAD);
        assert_eq!(emu.maps.read_qword(data), Some(u64::MAX));
        for (name, target) in [
            (r"\??\C:", SYSTEM_VOLUME_DEVICE),
            (r"\KnownDlls32\KnownDllPath", r"C:\Windows\SysWOW64"),
        ] {
            emu.maps.write_wide_string(buffer, name);
            call(&mut emu, DLL, "RtlInitUnicodeString", &[desc, buffer]);
            assert_eq!(open(&mut emu), STATUS_SUCCESS);
            let handle = read_pointer(&emu, data).unwrap();
            if !is64 {
                assert_eq!(emu.maps.read_dword(data + width), Some(u32::MAX));
            }
            let query = |emu: &mut Emu| {
                call(
                    emu,
                    DLL,
                    "NtQuerySymbolicLinkObject",
                    &[handle, desc, returned],
                )
            };
            emu.maps.write_word(desc + 2, 0);
            assert_eq!(query(&mut emu), STATUS_BUFFER_TOO_SMALL);
            assert_eq!(
                emu.maps.read_dword(returned),
                Some((target.len() * 2) as u32)
            );
            emu.maps.write_word(desc + 2, 128);
            assert_eq!(query(&mut emu), STATUS_SUCCESS);
            assert_eq!(emu.maps.read_wide_string(buffer), target);
            assert_eq!(emu.maps.read_word(desc), Some((target.len() * 2) as u16));
            assert_eq!(call(&mut emu, DLL, "NtClose", &[handle]), STATUS_SUCCESS);
            assert_eq!(query(&mut emu), STATUS_INVALID_HANDLE);
        }
    }
}

#[test]
fn native_path_open_read_and_close_share_the_guest_file() {
    let sandbox = tempdir().unwrap();
    let root = sandbox.path().join("c/native-path-io");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("test.bin"), b"guest").unwrap();
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let width = pointer_size(&emu);
        let (desc, part, obj, out, io, buf) = (
            data + 128,
            data + 160,
            data + 192,
            data + 256,
            data + 288,
            data + 320,
        );
        emu.maps
            .write_wide_string(data, r"C:\native-path-io\test.bin");
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlDosPathNameToNtPathName_U",
                &[data, desc, part, 0]
            ),
            1
        );
        assert_eq!(
            emu.maps.read_wide_string(read_pointer(&emu, part).unwrap()),
            "test.bin"
        );
        emu.maps.write_dword(obj, (6 * width) as u32);
        write_pointer(&mut emu, obj + 2 * width, desc);
        let access = u64::from(FILE_GENERIC_READ);
        let options = u64::from(FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT);
        let share = u64::from(FILE_SHARE_READ);
        let open = [out, access, obj, io, share, options];
        let create = [
            out,
            access,
            obj,
            io,
            0,
            0,
            share,
            u64::from(FILE_OPEN),
            options,
            0,
            0,
        ];
        for (api, args) in [
            ("NtCreateFile", create.as_slice()),
            ("ZwOpenFile", open.as_slice()),
        ] {
            assert_eq!(call(&mut emu, "ntdll.dll", api, args), STATUS_SUCCESS);
            assert_eq!(read_pointer(&emu, io + width), Some(FILE_OPENED));
            let file = read_pointer(&emu, out).unwrap();
            for (expected, size) in [(STATUS_SUCCESS, 5), (STATUS_END_OF_FILE, 0)] {
                assert_eq!(
                    call(
                        &mut emu,
                        "ntdll.dll",
                        "ZwReadFile",
                        &[file, 0, 0, 0, io, buf, 7, 0, 0]
                    ),
                    expected
                );
                assert_eq!(read_pointer(&emu, io + width), Some(size));
                for (i, byte) in b"guest".iter().enumerate() {
                    assert_eq!(emu.maps.read_byte(buf + i as u64), Some(*byte));
                }
            }
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtClose", &[file]),
                STATUS_SUCCESS
            );
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtClose", &[file]),
                STATUS_INVALID_HANDLE
            );
        }
        let native = read_pointer(&emu, desc + width).unwrap();
        emu.maps
            .write_wide_string(native, r"\??\C:\native-path-io\none.bin");
        write_pointer(&mut emu, io, 0xf00d);
        write_pointer(&mut emu, io + width, 0xfeed);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtOpenFile", &open),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
        assert_eq!(read_pointer(&emu, io), Some(0xf00d));
        assert_eq!(read_pointer(&emu, io + width), Some(0xfeed));
        call(&mut emu, "ntdll.dll", "RtlFreeUnicodeString", &[desc]);
        assert_eq!(read_pointer(&emu, desc + width), Some(0));
        // A volume object and its root directory are distinct NT names.
        let directory_options = FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT;
        let open_directory = [
            out,
            SYNCHRONIZE as u64,
            obj,
            io,
            share,
            directory_options as u64,
        ];
        for name in [r"\Device", r"\Device\", r"\", r"\KnownDlls"] {
            emu.maps.write_wide_string(buf, name);
            call(&mut emu, "ntdll.dll", "RtlInitUnicodeString", &[desc, buf]);
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtOpenFile", &open_directory),
                STATUS_OBJECT_TYPE_MISMATCH
            );
        }
        emu.maps.write_wide_string(buf, SYSTEM_VOLUME_DEVICE);
        call(&mut emu, "ntdll.dll", "RtlInitUnicodeString", &[desc, buf]);
        write_pointer(&mut emu, out, 0xfeed);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtOpenFile", &open_directory),
            STATUS_NOT_A_DIRECTORY
        );
        assert_eq!(read_pointer(&emu, out), Some(0xfeed));
        assert_eq!(read_pointer(&emu, io), Some(0xf00d));
        emu.maps
            .write_wide_string(buf, &format!(r"{SYSTEM_VOLUME_DEVICE}\"));
        call(&mut emu, "ntdll.dll", "RtlInitUnicodeString", &[desc, buf]);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtOpenFile", &open_directory),
            STATUS_SUCCESS
        );
        let root = read_pointer(&emu, out).unwrap();
        assert!(emu.handle_management.file_handle(root).unwrap().is_dir());
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[root]),
            STATUS_SUCCESS
        );
        for (name, status) in [
            ("test.bin", STATUS_SUCCESS),
            ("none.bin", STATUS_OBJECT_NAME_NOT_FOUND),
            (r"..\test.bin", STATUS_OBJECT_NAME_INVALID),
        ] {
            let path = format!(r"{SYSTEM_VOLUME_DEVICE}\native-path-io\{name}");
            emu.maps.write_wide_string(buf, &path);
            call(&mut emu, "ntdll.dll", "RtlInitUnicodeString", &[desc, buf]);
            assert_eq!(call(&mut emu, "ntdll.dll", "NtOpenFile", &open), status);
            if status == STATUS_SUCCESS {
                let file = read_pointer(&emu, out).unwrap();
                assert_eq!(
                    call(&mut emu, "ntdll.dll", "NtClose", &[file]),
                    STATUS_SUCCESS
                );
            }
        }
    }
}

#[test]
fn posix_disposition_removes_the_opened_entry_on_last_duplicate_close() {
    let dll = "kernel32.dll";
    let remove = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
    for is64 in [false, true] {
        let sandbox = tempdir().unwrap();
        let dir = sandbox.path().join("c");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("victim");
        fs::write(&path, b"original").unwrap();
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let flags = data + 128;
        let output = flags + 16;
        emu.maps.write_wide_string(data, r"C:\victim");
        let open = |emu: &mut Emu, access: u32| {
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let args = [
                data,
                access as u64,
                share as u64,
                0,
                OPEN_EXISTING as u64,
                FILE_FLAG_BACKUP_SEMANTICS as u64,
                0,
            ];
            let h = call(emu, dll, "CreateFileW", &args);
            assert!(emu.handle_management.file_handle(h).is_some());
            h
        };
        let request = |emu: &mut Emu, h, bits, size| {
            emu.maps.write_dword(flags, bits);
            call(
                emu,
                dll,
                "SetFileInformationByHandle",
                &[h, FILE_DISPOSITION_INFO_EX_CLASS as u64, flags, size],
            )
        };
        let close = |emu: &mut Emu, h| assert_eq!(call(emu, dll, "CloseHandle", &[h]), 1);
        let reader = open(&mut emu, GENERIC_READ);
        assert_eq!(request(&mut emu, reader, remove, 4), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        let first = open(&mut emu, DELETE);
        assert_eq!(request(&mut emu, first, remove, 3), 0);
        assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
        assert_eq!(request(&mut emu, first, remove, 4), 1);
        assert_eq!(request(&mut emu, first, 0, 4), 1);
        close(&mut emu, first);
        assert!(path.exists());

        let handle = open(&mut emu, DELETE);
        let alias = emu
            .handle_management
            .duplicate_file_handle(handle, 0)
            .unwrap();
        assert_eq!(
            request(
                &mut emu,
                handle,
                remove | FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE,
                4
            ),
            1
        );
        close(&mut emu, handle);
        assert!(path.exists());
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[alias]),
            STATUS_SUCCESS
        );
        assert!(!path.exists());
        assert_eq!(
            call(
                &mut emu,
                dll,
                "ReadFile",
                &[reader, output, 8, output + 16, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_bytes(output, 8).as_ref(), b"original");
        close(&mut emu, reader);

        fs::write(&path, b"old").unwrap();
        let handle = open(&mut emu, DELETE);
        assert_eq!(request(&mut emu, handle, remove, 4), 1);
        fs::rename(&path, dir.join("moved")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        close(&mut emu, handle);
        assert_eq!(fs::read(&path).unwrap(), b"replacement");

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("member"), b"child").unwrap();
        let directory = open(&mut emu, DELETE);
        assert_eq!(request(&mut emu, directory, remove, 4), 0);
        assert_eq!(emu.get_last_error(), ERROR_DIR_NOT_EMPTY);
        fs::remove_file(path.join("member")).unwrap();
        assert_eq!(request(&mut emu, directory, remove, 4), 1);
        close(&mut emu, directory);
        assert!(!path.exists());
    }
}

#[test]
fn native_delete_access_resolves_names_relative_to_directory_handles() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/parent");
    fs::create_dir_all(dir.join("sub")).unwrap();
    let nt = "ntdll.dll";
    for is64 in [false, true] {
        fs::write(dir.join("one.bin"), b"guest").unwrap();
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let width = pointer_size(&emu);
        let desc = data + 128;
        let object = data + 160;
        let output = data + 224;
        let io = data + 256;
        let buffer = data + 288;
        emu.maps.write_wide_string(data, r"C:\parent");
        let parent = call(
            &mut emu,
            "kernel32.dll",
            "CreateFileW",
            &[
                data,
                FILE_LIST_DIRECTORY as u64,
                FILE_SHARE_READ as u64,
                0,
                OPEN_EXISTING as u64,
                FILE_FLAG_BACKUP_SEMANTICS as u64,
                0,
            ],
        );
        assert!(emu.handle_management.file_handle(parent).is_some());
        emu.maps.write_dword(object, (6 * width) as u32);
        write_pointer(&mut emu, object + 2 * width, desc);
        emu.maps.write_dword(object + 3 * width, OBJ_DONT_REPARSE);
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let open = |emu: &mut Emu, api: &str, root: u64, name: &str, options: u32| {
            let bytes = (name.encode_utf16().count() * 2) as u16;
            emu.maps.write_wide_string(data, name);
            emu.maps.write_word(desc, bytes);
            emu.maps.write_word(desc + 2, bytes + 2);
            write_pointer(emu, desc + width, data);
            write_pointer(emu, object + width, root);
            write_pointer(emu, output, 0x55);
            write_pointer(emu, io, 0x66);
            write_pointer(emu, io + width, 0x77);
            call(
                emu,
                nt,
                api,
                &[
                    output,
                    DELETE as u64,
                    object,
                    io,
                    share as u64,
                    options as u64,
                ],
            )
        };
        for (api, root, name) in [
            ("NtOpenFile", parent, "one.bin"),
            ("ZwOpenFile", 0, r"\??\C:\parent\one.bin"),
        ] {
            assert_eq!(
                open(
                    &mut emu,
                    api,
                    root,
                    name,
                    FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_NON_DIRECTORY_FILE
                ),
                STATUS_SUCCESS
            );
            assert_eq!(read_pointer(&emu, io), Some(STATUS_SUCCESS));
            assert_eq!(read_pointer(&emu, io + width), Some(FILE_OPENED));
            const BASIC_ATTRIBUTES: u64 = 4 * size_of::<u64>() as u64;
            assert_eq!(
                call(&mut emu, nt, "NtQueryAttributesFile", &[object, buffer]),
                STATUS_SUCCESS
            );
            let attributes = emu.maps.read_dword(buffer + BASIC_ATTRIBUTES).unwrap();
            assert_ne!(attributes, 0);
            assert_eq!(attributes & FILE_ATTRIBUTE_DIRECTORY as u32, 0);
            assert_eq!(
                call(&mut emu, nt, "NtQueryAttributesFile", &[object, 0]),
                STATUS_ACCESS_VIOLATION
            );
            let handle = read_pointer(&emu, output).unwrap();
            assert_eq!(
                call(
                    &mut emu,
                    nt,
                    "NtReadFile",
                    &[handle, 0, 0, 0, io, buffer, 1, 0, 0]
                ),
                STATUS_ACCESS_DENIED
            );
            assert_eq!(call(&mut emu, nt, "NtClose", &[handle]), STATUS_SUCCESS);
            assert_eq!(fs::read(dir.join("one.bin")).unwrap(), b"guest");
        }
        for (root, name, options, status) in [
            (parent, "missing", 0, STATUS_OBJECT_NAME_NOT_FOUND),
            (
                parent,
                r"\??\C:\parent\one.bin",
                0,
                STATUS_INVALID_PARAMETER,
            ),
            (
                parent,
                "sub",
                FILE_NON_DIRECTORY_FILE,
                STATUS_FILE_IS_A_DIRECTORY,
            ),
            (
                parent,
                "one.bin",
                FILE_DIRECTORY_FILE,
                STATUS_NOT_A_DIRECTORY,
            ),
            (
                parent,
                "one.bin",
                FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE,
                STATUS_INVALID_PARAMETER,
            ),
            (0, "one.bin", 0, STATUS_OBJECT_PATH_SYNTAX_BAD),
        ] {
            assert_eq!(
                open(&mut emu, "NtOpenFile", root, name, options),
                status,
                "{name}"
            );
            assert_eq!(read_pointer(&emu, output), Some(0x55));
            assert_eq!(read_pointer(&emu, io), Some(0x66));
            assert_eq!(read_pointer(&emu, io + width), Some(0x77));
        }
        assert_eq!(
            open(
                &mut emu,
                "NtOpenFile",
                parent,
                "sub",
                FILE_OPEN_REPARSE_POINT
            ),
            STATUS_SUCCESS
        );
        let sub = read_pointer(&emu, output).unwrap();
        assert!(emu.handle_management.file_handle(sub).unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = dir.join("link");
            symlink("one.bin", &link).unwrap();
            assert_eq!(
                open(&mut emu, "NtOpenFile", parent, "link", 0),
                STATUS_REPARSE_POINT_ENCOUNTERED
            );
            fs::remove_file(link).unwrap();
        }
        assert_eq!(
            open(
                &mut emu,
                "NtOpenFile",
                parent,
                "one.bin",
                FILE_OPEN_FOR_BACKUP_INTENT
            ),
            STATUS_SUCCESS
        );
        let handle = read_pointer(&emu, output).unwrap();
        let flags = FILE_DISPOSITION_DELETE
            | FILE_DISPOSITION_POSIX_SEMANTICS
            | FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK
            | FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE;
        emu.maps.write_dword(buffer, flags);
        let mut args = [
            handle,
            io,
            buffer,
            1,
            FILE_DISPOSITION_INFORMATION_EX as u64,
        ];
        assert_eq!(
            call(&mut emu, nt, "NtSetInformationFile", &args),
            STATUS_INFO_LENGTH_MISMATCH
        );
        args[3] = size_of::<u32>() as u64;
        assert_eq!(
            call(&mut emu, nt, "NtSetInformationFile", &args),
            STATUS_SUCCESS
        );
        assert_eq!(read_pointer(&emu, io), Some(STATUS_SUCCESS));
        assert_eq!(read_pointer(&emu, io + width), Some(0));
        assert!(dir.join("one.bin").exists());
        assert_eq!(call(&mut emu, nt, "NtClose", &[handle]), STATUS_SUCCESS);
        assert!(!dir.join("one.bin").exists());
        for handle in [sub, parent] {
            assert_eq!(call(&mut emu, nt, "NtClose", &[handle]), STATUS_SUCCESS);
        }
        assert_eq!(
            open(&mut emu, "NtOpenFile", parent, "one.bin", 0),
            STATUS_INVALID_HANDLE
        );
    }
}

#[test]
fn kernel_console_cursor_round_trips_and_rejects_invalid_updates() {
    for is64 in [false, true] {
        let (mut emu, out) = prepare(is64);
        let dll = "kernel32.dll";
        let console = call(
            &mut emu,
            dll,
            "GetStdHandle",
            &[u64::from(STD_OUTPUT_HANDLE)],
        );
        emu.maps.write_dword(out, 75);
        emu.maps.write_dword(out + 4, 0);
        assert_eq!(
            call(&mut emu, dll, "SetConsoleCursorInfo", &[console, out]),
            1
        );
        emu.maps.write_bytes(out, &[0xa5; 9]);
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "GetConsoleCursorInfo",
                &[console, out]
            ),
            1
        );
        assert_eq!(emu.maps.read_qword(out), Some(75));
        assert_eq!(emu.maps.read_byte(out + 8), Some(0xa5));
        emu.maps.write_dword(out, 101);
        assert_eq!(
            call(&mut emu, dll, "SetConsoleCursorInfo", &[console, out]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(call(&mut emu, dll, "GetConsoleCursorInfo", &[0, out]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(
            call(&mut emu, dll, "GetConsoleCursorInfo", &[console, out]),
            1
        );
        assert_eq!(emu.maps.read_qword(out), Some(75));
    }
}

#[test]
fn string_resources_bound_copies_and_borrow_guest_utf16() {
    for is64 in [false, true] {
        let (mut emu, base, out) = prepare_resource_image(is64, false);
        emu.maps.write_dword(base + RESOURCE_RVA + 16, RT_STRING);
        emu.maps.write_dword(base + RESOURCE_RVA + 0x20 + 16, 1);
        emu.maps
            .write_dword(base + RESOURCE_RVA + RESOURCE_DATA_ENTRY + 4, 38);
        let payload = base + RESOURCE_PAYLOAD;
        emu.maps.memset(payload, 0, 38);
        emu.maps.write_word(payload + 2, 3);
        emu.maps.write_bytes(payload + 4, b"A\0\0\0Z\0");
        for library in ["kernelbase.dll", "user32.dll"] {
            for api in ["LoadStringA", "LoadStringW"] {
                emu.maps.memset(out, 0xa5, 16);
                assert_eq!(call(&mut emu, library, api, &[base, 1, out, 2]), 1);
                let width = if api.ends_with('W') { 2 } else { 1 };
                assert_eq!(emu.maps.read_byte(out), Some(b'A'));
                assert_eq!(emu.maps.read_byte(out + width), Some(0));
                assert_eq!(emu.maps.read_byte(out + 2 * width), Some(0xa5));
            }
            assert_eq!(
                call(&mut emu, library, "LoadStringW", &[base, 1, out, 0]),
                3
            );
            let pointer = if is64 {
                emu.maps.read_qword(out)
            } else {
                emu.maps.read_dword(out).map(u64::from)
            };
            assert_eq!(pointer, Some(payload + 4));
        }
    }
}

#[test]
fn console_attachment_is_exclusive_and_resets_the_console_handles() {
    for is64 in [false, true] {
        let (mut emu, out) = prepare(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        assert_eq!(call(&mut emu, base, "IsThreadAFiber", &[]), 0);
        let old = call(
            &mut emu,
            kernel,
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        assert_eq!(call(&mut emu, kernel, "AllocConsole", &[]), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, base, "FreeConsole", &[]), 1);
        assert_eq!(call(&mut emu, kernel, "GetConsoleMode", &[old, out]), 0);
        assert_eq!(
            call(&mut emu, kernel, "GetConsoleProcessList", &[out, 1]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(call(&mut emu, kernel, "AttachConsole", &[0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        let parent = ATTACH_PARENT_PROCESS as u64;
        assert_eq!(call(&mut emu, base, "AttachConsole", &[parent]), 1);
        assert_eq!(call(&mut emu, kernel, "AttachConsole", &[parent]), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, kernel, "FreeConsole", &[]), 1);
        assert_eq!(call(&mut emu, base, "AllocConsole", &[]), 1);
        assert_eq!(call(&mut emu, base, "GetConsoleProcessList", &[out, 1]), 1);
        let stdout = call(
            &mut emu,
            kernel,
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        assert_eq!(call(&mut emu, base, "GetConsoleMode", &[stdout, out]), 1);
    }
}

#[test]
fn console_has_a_guest_process_but_no_window() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let kernel = "kernel32.dll";
        let api = "GetConsoleProcessList";
        for library in [kernel, "kernelbase.dll"] {
            emu.set_last_error(ERROR_MORE_DATA);
            assert_eq!(call(&mut emu, library, "GetConsoleWindow", &[]), 0);
            assert_eq!(emu.get_last_error(), ERROR_MORE_DATA);
        }
        let pid = call(&mut emu, kernel, "GetCurrentProcessId", &[]);
        emu.maps.write_qword(data, u64::MAX);
        assert_eq!(call(&mut emu, kernel, api, &[data, 0]), 0);
        assert_eq!(emu.maps.read_qword(data), Some(u64::MAX));
        assert_eq!(call(&mut emu, "kernelbase.dll", api, &[data, 2]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(pid as u32));
        assert_eq!(emu.maps.read_dword(data + 4), Some(u32::MAX));
    }
}

#[test]
fn console_code_pages_are_independent_and_write_console_a_uses_the_output_page() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        let handle = call(
            &mut emu,
            kernel,
            "GetStdHandle",
            &[STD_OUTPUT_HANDLE as u64],
        );
        assert_eq!(
            call(&mut emu, kernel, "SetConsoleCP", &[CP_WINDOWS_1252 as u64]),
            1
        );
        assert_eq!(call(&mut emu, base, "SetConsoleOutputCP", &[CP_UTF8]), 1);
        assert_eq!(
            call(&mut emu, base, "GetConsoleCP", &[]),
            CP_WINDOWS_1252 as u64
        );
        assert_eq!(call(&mut emu, kernel, "SetConsoleOutputCP", &[0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(call(&mut emu, kernel, "GetConsoleOutputCP", &[]), CP_UTF8);
        let bytes = "Ç冬".as_bytes();
        assert!(emu.maps.write_bytes(data, bytes));
        assert_eq!(
            call(
                &mut emu,
                kernel,
                "WriteConsoleA",
                &[handle, data, bytes.len() as u64, data + 16, 0]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(data + 16), Some(bytes.len() as u32));
        assert!(emu.emulated_stdout.ends_with(bytes));
    }
}

#[test]
fn console_writes_use_console_handles_and_count_input_units() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let handle = call(
            &mut emu,
            "kernel32.dll",
            "GetStdHandle",
            &[u64::from(STD_OUTPUT_HANDLE)],
        );
        for lib in ["kernel32.dll", "kernelbase.dll"] {
            assert_eq!(
                call(&mut emu, lib, "GetConsoleOutputCP", &[]),
                u64::from(CP_IBM437)
            );
            for api in ["WriteConsoleA", "WriteConsoleW"] {
                if api.ends_with('W') {
                    emu.maps.write_word(data, 0x00e9);
                } else {
                    emu.maps.write_byte(data, 0x82);
                }
                emu.maps.write_qword(data + 8, u64::MAX);
                let original = emu.emulated_stdout.len();
                assert_eq!(call(&mut emu, lib, api, &[handle, data, 1, data + 8, 0]), 1);
                assert_eq!(&emu.emulated_stdout[original..], "é".as_bytes());
                assert_eq!(emu.maps.read_dword(data + 8), Some(1));
                assert_eq!(emu.maps.read_dword(data + 12), Some(u32::MAX));
                assert_eq!(call(&mut emu, lib, api, &[0, data, 1, data + 8, 0]), 0);
                assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
            }
        }
    }
}

#[test]
fn shell_string_exports_share_character_width_compare_and_reverse_search() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let needle = data + 0x80;
        for (suffix, wide, unit) in [("A", false, 1), ("W", true, 2)] {
            emu.maps.write_bytes(data, &encode_text("abABa\0", wide));
            emu.maps.write_bytes(needle, &encode_text("AB\0", wide));
            for dll in ["shell32.dll", "shlwapi.dll", "kernelbase.dll"] {
                let call = |emu: &mut Emu, stem: &str, args: &[u64]| {
                    helpers::call_winapi_export(emu, dll, &format!("{stem}{suffix}"), args)
                };
                assert_eq!(
                    call(&mut emu, "StrChr", &[data, b'A' as u64]),
                    data + 2 * unit
                );
                assert_eq!(
                    call(&mut emu, "StrRChrI", &[data, data + 4 * unit, b'A' as u64]),
                    data + 2 * unit
                );
                assert_eq!(
                    call(&mut emu, "StrRStrI", &[data, data + unit, needle]),
                    data
                );
                assert_eq!(call(&mut emu, "StrCmpNI", &[data, needle, 2]), 0);
                assert_eq!(
                    call(&mut emu, "StrCmpN", &[data, needle, 2]),
                    u32::MAX as u64
                );
            }
        }
    }
}

#[test]
fn accelerator_resources_validate_the_end_flag_and_share_handles() {
    const RT_ACCELERATOR: u32 = 9;
    const RESOURCE_ENTRY: u64 = 16;
    const LAST: u16 = 0x80;
    for is64 in [false, true] {
        let (mut emu, base, _) = prepare_resource_image(is64, false);
        let directory = base + RESOURCE_RVA;
        let args = [base, RESOURCE_NAME_ID];
        emu.maps
            .write_dword(directory + RESOURCE_ENTRY, RT_ACCELERATOR);
        emu.maps.write_dword(directory + RESOURCE_DATA_ENTRY + 4, 8);
        emu.maps.write_word(base + RESOURCE_PAYLOAD, 0);
        assert_eq!(call(&mut emu, "user32.dll", "LoadAcceleratorsW", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        emu.maps.write_word(base + RESOURCE_PAYLOAD, LAST);
        let table = call(&mut emu, "user32.dll", "LoadAcceleratorsA", &args);
        assert_ne!(table, 0);
        assert_eq!(
            call(&mut emu, "user32.dll", "LoadAcceleratorsW", &args),
            table
        );
    }
}

fn button_dialog(extended: bool, button_id: u16) -> Vec<u8> {
    const BUTTON: u16 = 0x80;
    let mut words: Vec<u16> = if extended {
        vec![1, u16::MAX, 0, 0, 0, 0, 0, 0]
    } else {
        vec![0, 0, 0, 0]
    };
    words.extend([1, 0, 0, 100, 60, 0, 0, 0]); // count, bounds, menu, class, title
    if extended {
        words.extend([0, 0, 0, 0, 0, 0x5001]); // help ID, extended style, visible child tab stop
    } else {
        words.extend([0, 0x5001, 0, 0]);
    }
    words.extend([1, 1, 16, 10, button_id]);
    if extended {
        words.push(0);
    }
    words.extend([u16::MAX, BUTTON, b'O' as u16, b'K' as u16, 0, 0]);
    words.into_iter().flat_map(u16::to_le_bytes).collect()
}

#[test]
fn modeless_dialog_validates_controls_before_calling_the_guest() {
    const RT_DIALOG: u32 = 5;
    const RESOURCE_ENTRY: u64 = 16;
    const CALLBACK: u64 = 0x2800_0000;
    const ID_OK: u16 = 1;
    for (is64, extended) in iproduct!([false, true], [false, true]) {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        let directory = base + RESOURCE_RVA;
        emu.maps.write_dword(directory + RESOURCE_ENTRY, RT_DIALOG);
        let bytes = button_dialog(extended, ID_OK);
        emu.maps.write_bytes(base + RESOURCE_PAYLOAD, &bytes);
        let length = directory + RESOURCE_DATA_ENTRY + 4;
        emu.maps.write_dword(length, bytes.len() as u32 - 1);
        let api = if extended {
            "CreateDialogParamW"
        } else {
            "CreateDialogParamA"
        };
        let args = [base, RESOURCE_NAME_ID, 0, CALLBACK, data];
        assert_eq!(call(&mut emu, "user32.dll", api, &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        assert!(emu.guest_windows.enumerate(0).is_empty());
        emu.maps.write_dword(length, bytes.len() as u32);
        emu.maps
            .create_map(
                "dialog_proc",
                CALLBACK,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        let procedure: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 0x10, 0] }; // ret / ret 16
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == CALLBACK {
                let [hwnd, msg, wparam, lparam] = if is64 {
                    let r = emu.regs();
                    [r.rcx, r.rdx, r.r8, r.r9]
                } else {
                    [4, 8, 12, 16]
                        .map(|offset| emu.maps.read_dword(emu.sp() + offset).unwrap() as u64)
                };
                assert!(emu.guest_windows.contains(hwnd));
                match msg as u32 {
                    WM_INITDIALOG => assert_eq!(lparam, data),
                    WM_TIMER => assert_eq!((wparam, lparam), (1, 0)),
                    WM_NEXTDLGCTL => {
                        assert_eq!(lparam, 1);
                        assert_eq!(emu.guest_windows.control(hwnd, ID_OK as u32), wparam);
                    }
                    other => panic!("unexpected dialog message {other:#x}"),
                }
                emu.maps.write_dword(data, msg as u32);
                emu.regs_mut().rax = if msg as u32 == WM_NEXTDLGCTL && extended {
                    1
                } else {
                    0
                };
            }
            true
        });
        assert!(emu.maps.write_bytes(CALLBACK, procedure));
        let indirect = if extended {
            "CreateDialogIndirectParamA"
        } else {
            "CreateDialogIndirectParamW"
        };
        let template = data + 512;
        emu.maps.write_bytes(template, &bytes);
        let copy = call(
            &mut emu,
            "user32.dll",
            indirect,
            &[base, template, 0, CALLBACK, data],
        );
        assert_ne!(copy, 0);
        let child = call(&mut emu, "user32.dll", "GetDlgItem", &[copy, ID_OK as u64]);
        assert_eq!(emu.guest_windows.get(child).unwrap().title, "OK");
        // Let one procedure consume the message and the other use default dialog processing.
        let result = call(
            &mut emu,
            "user32.dll",
            "SendMessageW",
            &[copy, WM_NEXTDLGCTL as u64, child, 1],
        );
        assert_eq!(emu.maps.read_dword(data), Some(WM_NEXTDLGCTL));
        assert_eq!(result, if extended { 0 } else { 1 });
        assert_eq!(
            call(&mut emu, "user32.dll", "GetFocus", &[]),
            if extended { 0 } else { child }
        );
        assert_eq!(call(&mut emu, "user32.dll", "DestroyWindow", &[copy]), 1);
        let dialog = call(&mut emu, "user32.dll", api, &args);
        assert_ne!(dialog, 0);
        assert_eq!(emu.maps.read_dword(data), Some(WM_INITDIALOG));

        // Without a TIMERPROC, DispatchMessage must re-enter the dialog procedure.
        let msg = data + 256;
        let timer = WM_TIMER as u64;
        let id = call(
            &mut emu,
            "user32.dll",
            "SetTimer",
            &[dialog, 1, USER_TIMER_MINIMUM as u64, 0],
        );
        assert_ne!(id, 0);
        emu.tick += USER_TIMER_MINIMUM as usize;
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "PeekMessageW",
                &[msg, dialog, timer, timer, PM_REMOVE as u64]
            ),
            1
        );
        assert_eq!(call(&mut emu, "user32.dll", "DispatchMessageW", &[msg]), 0);
        assert_eq!(emu.maps.read_dword(data), Some(WM_TIMER));
        let button = call(
            &mut emu,
            "user32.dll",
            "GetDlgItem",
            &[dialog, ID_OK as u64],
        );
        assert_ne!(button, 0);
        assert_eq!(emu.guest_windows.get(button).unwrap().title, "OK");
        emu.maps.write_wide_string(data, "Ready");
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "SetDlgItemTextW",
                &[dialog, ID_OK as u64, data]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "GetDlgItemTextA",
                &[dialog, ID_OK as u64, data, 16]
            ),
            5
        );
        assert_eq!(emu.maps.read_string(data), "Ready");
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "SetDlgItemTextA",
                &[dialog, 99, data]
            ),
            0
        );
        assert_eq!(call(&mut emu, "user32.dll", "DestroyWindow", &[dialog]), 1);
        assert!(!emu.guest_windows.contains(button));
    }
}

const EMPTY_DIALOG_SIZE: u32 = 24;
const DIALOG_PROC: u64 = 0x2800_0000;
const DIALOG_CALLER: u64 = DIALOG_PROC + 0x80;

fn prepare_modal_dialog(is64: bool) -> (Emu, u64, u64) {
    const RT_DIALOG: u32 = 5;
    const RESOURCE_ENTRY: u64 = 16;
    let (mut emu, base, data) = prepare_resource_image(is64, false);
    let resource = base + RESOURCE_RVA;
    emu.maps.write_dword(resource + RESOURCE_ENTRY, RT_DIALOG);
    emu.maps
        .write_dword(resource + RESOURCE_DATA_ENTRY + 4, EMPTY_DIALOG_SIZE);
    emu.maps
        .write_bytes(base + RESOURCE_PAYLOAD, &[0; EMPTY_DIALOG_SIZE as usize]);
    emu.maps
        .create_map(
            "modal_proc",
            DIALOG_PROC,
            0x1000,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
    emu.maps.write_bytes(DIALOG_PROC, ret);
    emu.set_pc(DIALOG_CALLER);
    (emu, base, data)
}

fn dialog_proc_args(emu: &Emu) -> (u64, u32) {
    if emu.cfg.is_x64() {
        (emu.regs().rcx, emu.regs().rdx as u32)
    } else {
        (
            emu.maps.read_dword(emu.sp() + 4).unwrap() as u64,
            emu.maps.read_dword(emu.sp() + 8).unwrap(),
        )
    }
}

#[test]
fn modal_dialog_delivers_only_requested_button_clicks() {
    const BUTTON_ID: u16 = 13;
    for is64 in [false, true] {
        let (mut emu, base, data) = prepare_modal_dialog(is64);
        emu.maps.write_bytes(data, &button_dialog(false, BUTTON_ID));
        emu.queue_dialog_button(BUTTON_ID, "OK");
        emu.queue_dialog_button(BUTTON_ID, "Cancel");
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == DIALOG_PROC {
                let (hwnd, message) = dialog_proc_args(emu);
                if message == WM_COMMAND {
                    let (id, sender) = if is64 {
                        (emu.regs().r8, emu.regs().r9)
                    } else {
                        (
                            emu.maps.read_dword(emu.sp() + 12).unwrap() as u64,
                            emu.maps.read_dword(emu.sp() + 16).unwrap() as u64,
                        )
                    };
                    assert_eq!(id, BUTTON_ID as u64);
                    assert_ne!(sender, 0);
                    assert_eq!(sender, emu.guest_windows.control(hwnd, BUTTON_ID as u32));
                    assert_eq!(call(emu, "user32.dll", "EndDialog", &[hwnd, id]), 1);
                } else {
                    assert_eq!(message, WM_INITDIALOG);
                }
                emu.regs_mut().rax = 0;
            }
            true
        });
        let result = call(
            &mut emu,
            "user32.dll",
            "DialogBoxIndirectParamW",
            &[base, data, 0, DIALOG_PROC, 0],
        );
        assert_eq!(result, BUTTON_ID as u64);
        assert_eq!(emu.guest_windows.user.dialog_buttons.len(), 1);
    }
}

#[test]
fn modal_dialog_returns_end_dialog_result_after_init_or_a_timer() {
    const DLL: &str = "user32.dll";
    for (is64, timer, indirect) in iproduct!([false, true], [false, true], [false, true]) {
        let (mut emu, base, data) = prepare_modal_dialog(is64);
        let size = base + RESOURCE_RVA + RESOURCE_DATA_ENTRY + 4;
        let api = match (indirect, timer) {
            (false, false) => "DialogBoxParamA",
            (false, true) => "DialogBoxParamW",
            (true, false) => "DialogBoxIndirectParamA",
            (true, true) => "DialogBoxIndirectParamW",
        };
        let end = emu.maps.get_mem_by_addr(base).unwrap().get_bottom();
        let template = end - EMPTY_DIALOG_SIZE as u64;
        let mut args = [
            base,
            if indirect {
                template + 4
            } else {
                RESOURCE_NAME_ID
            },
            0,
            DIALOG_PROC,
            data,
        ];
        emu.maps.write_dword(size, EMPTY_DIALOG_SIZE - 1);
        let failure = if is64 { u64::MAX } else { u32::MAX as u64 };
        assert_eq!(call(&mut emu, DLL, api, &args), failure);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        emu.maps.write_dword(size, EMPTY_DIALOG_SIZE);
        if indirect {
            // End exactly on the map boundary. The guest supplies no length.
            args[1] = template;
        }
        let owner = call(
            &mut emu,
            DLL,
            "CreateDialogParamA",
            &[base, RESOURCE_NAME_ID, 0, 0, 0],
        );
        assert_ne!(owner, 0);
        args[2] = owner;
        assert_eq!(call(&mut emu, DLL, "EndDialog", &[owner, 42]), 0);
        if timer {
            assert_ne!(call(&mut emu, DLL, "SetTimer", &[0, 0, 100, 0]), 0);
        }
        let result = if is64 { 0x1_0000_0042 } else { 42 };
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc != DIALOG_PROC {
                return true;
            }
            let (hwnd, message) = dialog_proc_args(emu);
            assert!(!emu.guest_windows.get(owner).unwrap().enabled);
            if timer && message == WM_INITDIALOG {
                assert_ne!(call(emu, DLL, "SetTimer", &[hwnd, 1, 250, 0]), 0);
            } else {
                assert_eq!(message, if timer { WM_TIMER } else { WM_INITDIALOG });
                assert_eq!(call(emu, DLL, "EndDialog", &[hwnd, result]), 1);
                assert!(emu.guest_windows.contains(hwnd));
            }
            emu.regs_mut().rax = 0;
            true
        });
        let start = emu.tick;
        assert_eq!(call(&mut emu, DLL, api, &args), result);
        if timer {
            assert_eq!(emu.tick - start, 250);
        }
        assert_eq!(emu.guest_windows.enumerate(0), [owner]);
        assert!(emu.guest_windows.get(owner).unwrap().enabled);
        assert!(emu.guest_windows.user.modal_results.is_empty());
    }
}

#[test]
fn callback_waits_for_a_worker_then_returns_on_its_own_stack() {
    const WORKER: u64 = DIALOG_PROC + 0x100;
    const ARM_NOP: u32 = 0xd503_201f;
    const ARM_RET: u32 = 0xd65f_03c0;
    for (arch, critical) in iproduct!([Arch::X86, Arch::X86_64, Arch::Aarch64], [false, true]) {
        let mut emu = if arch == Arch::Aarch64 {
            let mut arm = emu_aarch64();
            arm.set_os(OperatingSystem::Windows);
            arm.maps
                .create_map(
                    "callback",
                    DIALOG_PROC,
                    0x1000,
                    Permission::READ_WRITE_EXECUTE,
                )
                .unwrap();
            arm.set_sp(DIALOG_PROC + 0x1000);
            arm.set_pc(DIALOG_CALLER);
            arm
        } else {
            prepare_modal_dialog(arch.is_64bits()).0
        };
        emu.cfg.enable_threading = true;
        emu.set_api_mode(ApiMode::Strict);
        let owner = emu.current_thread().id;
        // The hooks invoke the APIs at the NOPs. Only the owner should reach RET.
        let resume = if arch == Arch::Aarch64 {
            emu.maps.write_dword(DIALOG_PROC, ARM_NOP);
            emu.maps.write_dword(DIALOG_PROC + 4, ARM_RET);
            emu.maps.write_dword(WORKER, ARM_NOP);
            DIALOG_PROC + 4
        } else {
            emu.maps.write_bytes(DIALOG_PROC, &[0x90, 0xc3]);
            emu.maps.write_bytes(WORKER, &[0x90, 0xcc]);
            DIALOG_PROC + 1
        };
        let worker = call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, WORKER, 0, 0, 0],
        );
        assert_ne!(worker, 0);
        let object = if critical {
            let section = WORKER + 0x100;
            call(
                &mut emu,
                "ntdll.dll",
                "RtlInitializeCriticalSection",
                &[section],
            );
            let (tid, _) = emu.handle_management.thread_handle(worker).unwrap();
            assert!(emu.global_locks.enter(section, tid));
            section
        } else {
            let event = call(&mut emu, "kernel32.dll", "CreateEventW", &[0, 0, 0, 0]);
            assert_ne!(event, 0);
            event
        };
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            match pc {
                DIALOG_PROC => {
                    assert_eq!(emu.current_thread().id, owner);
                    if critical {
                        call(emu, "ntdll.dll", "RtlEnterCriticalSection", &[object]);
                        assert_eq!(emu.current_thread().blocked_on_cs, Some(object));
                    } else {
                        call(
                            emu,
                            "kernel32.dll",
                            "WaitForSingleObject",
                            &[object, INFINITE as u64],
                        );
                    }
                }
                WORKER => {
                    assert_ne!(emu.current_thread().id, owner);
                    if critical {
                        call(emu, "ntdll.dll", "RtlLeaveCriticalSection", &[object]);
                    } else {
                        assert_eq!(call(emu, "kernel32.dll", "SetEvent", &[object]), 1);
                    }
                }
                pc if pc == resume => {
                    assert_eq!(emu.current_thread().id, owner);
                    assert!(emu.current_thread().is_runnable(emu.tick));
                    if critical {
                        assert_eq!(emu.global_locks.crit_map[&object].owner_tid, Some(owner));
                    }
                    if arch == Arch::Aarch64 {
                        assert_eq!(emu.regs_aarch64().x[0], WAIT_OBJECT_0);
                        emu.regs_aarch64_mut().x[0] = 42;
                    } else {
                        assert_eq!(emu.regs().rax, WAIT_OBJECT_0);
                        emu.regs_mut().rax = 42;
                    }
                }
                _ => panic!("unexpected instruction at {pc:#x}"),
            }
            true
        });
        let sp = emu.sp();
        let result = match arch {
            Arch::Aarch64 => emu.aarch64_call64(DIALOG_PROC, &[]).unwrap(),
            Arch::X86_64 => emu.call64(DIALOG_PROC, &[]).unwrap(),
            Arch::X86 => emu.call32(DIALOG_PROC, &[]).unwrap() as u64,
        };
        assert_eq!(result, 42);
        assert_eq!(emu.current_thread().id, owner);
        assert_eq!(emu.sp(), sp);
        assert_eq!(emu.pc(), DIALOG_CALLER);
    }
}

#[test]
fn modal_dialog_stops_when_only_a_timer_without_a_guest_procedure_is_pending() {
    const DLL: &str = "user32.dll";
    helpers::run_with_timeout(helpers::TEST_BUDGET, || {
        for is64 in [false, true] {
            let (mut emu, base, _) = prepare_modal_dialog(is64);
            emu.set_api_mode(ApiMode::Strict);
            let period = USER_TIMER_MINIMUM as u64;
            let timer = call(&mut emu, DLL, "SetTimer", &[0, 0, period, 0]);
            assert_ne!(timer, 0);
            emu.set_hook_on_pre_instruction(|emu, pc, _, _| {
                if pc == DIALOG_PROC {
                    emu.regs_mut().rax = 0;
                }
                true
            });
            // The procedure never ends the dialog and the timer message reaches no guest code.
            let start = emu.tick;
            let invoke = |emu: &mut Emu| helpers::invoke_winapi_export(emu, DLL, "DialogBoxParamW");
            let args = [base, RESOURCE_NAME_ID, 0, DIALOG_PROC, 0];
            helpers::with_winapi_args(&mut emu, invoke, &args);
            assert_eq!(emu.tick, start);
            assert_eq!(
                emu.api_policy.last_outcome.as_ref().unwrap().disposition,
                ApiDisposition::Stopped(ApiStopReason::StrictPolicy)
            );
            assert!(emu.guest_windows.enumerate(0).is_empty());
            assert!(emu.guest_windows.user.modal_results.is_empty());
            assert!(emu.user_timers.kill(0, timer));
        }
    })
    .unwrap();
}

#[test]
fn modal_dialog_waits_for_a_worker_and_delivers_messages_on_the_owner_thread() {
    const RESULT: u64 = 42;
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, base, data) = prepare_modal_dialog(is64);
        emu.cfg.enable_threading = true;
        let thread = emu.current_thread().id;
        let owner = call(
            &mut emu,
            "user32.dll",
            "CreateDialogParamA",
            &[base, RESOURCE_NAME_ID, 0, 0, 0],
        );
        assert_ne!(owner, 0);
        let worker = call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, DIALOG_PROC, 0, 0, 0],
        );
        assert_ne!(worker, 0);
        assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[worker]), 1);
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc != DIALOG_PROC {
                return true;
            }
            assert_eq!(emu.current_thread().id, thread);
            let (hwnd, message) = dialog_proc_args(emu);
            emu.maps.write_dword(data, message);
            if message == WM_APP + 1 {
                assert_eq!(call(emu, "user32.dll", "EndDialog", &[hwnd, RESULT]), 1);
            }
            emu.regs_mut().rax = 1;
            true
        });
        assert_ne!(call(&mut emu, "user32.dll", "SetTimer", &[0, 0, 100, 0]), 0);
        let sp = emu.sp();
        let api = if wide {
            "DialogBoxParamW"
        } else {
            "DialogBoxParamA"
        };
        call(
            &mut emu,
            "user32.dll",
            api,
            &[base, RESOURCE_NAME_ID, owner, DIALOG_PROC, 0],
        );
        let hwnd = emu.guest_windows.active(thread);
        assert_ne!(hwnd, owner);
        assert!(!emu.current_thread().is_runnable(emu.tick));
        assert_eq!(wait::next_deadline(&emu), None);
        emu.advance_to_guest_tick(emu.tick + 100);
        wait::poll(&mut emu);
        assert!(!emu.current_thread().is_runnable(emu.tick));
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        for message in [WM_APP, WM_APP + 1] {
            assert_ne!(emu.current_thread().id, thread);
            assert!(!emu.guest_windows.get(owner).unwrap().enabled);
            assert_eq!(
                call(
                    &mut emu,
                    "user32.dll",
                    "PostMessageA",
                    &[hwnd, message as u64, 0, 0]
                ),
                1
            );
            ThreadScheduler::schedule_next_thread(&mut emu);
            assert_eq!(emu.maps.read_dword(data), Some(message));
            if message == WM_APP {
                assert!(emu.guest_windows.contains(hwnd));
                assert_ne!(emu.current_thread().id, thread);
            }
        }
        assert_eq!(emu.current_thread().id, thread);
        assert_eq!(emu.regs().rax, RESULT);
        assert_eq!(emu.sp(), sp);
        assert_eq!(emu.pc(), DIALOG_CALLER);
        assert!(emu.guest_windows.get(owner).unwrap().enabled);
        assert!(!emu.guest_windows.contains(hwnd));
    }
}

#[test]
fn modal_dialog_pumps_other_windows_and_preserves_quit_for_the_outer_loop() {
    const DLL: &str = "user32.dll";
    const EXIT_CODE: u64 = 77;
    for is64 in [false, true] {
        let (mut emu, base, data) = prepare_modal_dialog(is64);
        let template = [base, RESOURCE_NAME_ID, 0, DIALOG_PROC, 0];
        let other = call(&mut emu, DLL, "CreateDialogParamW", &template);
        assert_ne!(other, 0);
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == DIALOG_PROC {
                let (hwnd, message) = dialog_proc_args(emu);
                if message == WM_APP {
                    assert_eq!(hwnd, other);
                    emu.maps.write_dword(data, message);
                }
                emu.regs_mut().rax = 1;
            }
            true
        });
        assert_eq!(
            call(&mut emu, DLL, "PostMessageW", &[other, WM_APP as u64, 0, 0]),
            1
        );
        call(&mut emu, DLL, "PostQuitMessage", &[EXIT_CODE]);
        assert_eq!(call(&mut emu, DLL, "DialogBoxParamW", &template), 1);
        assert_eq!(emu.maps.read_dword(data), Some(WM_APP));
        assert_eq!(emu.guest_windows.enumerate(0), [other]);
        assert_eq!(call(&mut emu, DLL, "GetMessageW", &[data, 0, 0, 0]), 0);
        let word = pointer_size(&emu);
        assert_eq!(emu.maps.read_dword(data + word), Some(WM_QUIT));
        assert_eq!(read_pointer(&emu, data + 2 * word), Some(EXIT_CODE));
    }
}

#[test]
fn bitmap_resources_check_rle_runs_literal_padding_and_bounds() {
    const RT_BITMAP: u32 = 2;
    const RESOURCE_ENTRY: u64 = 16;
    const WIDTH: u32 = 6;
    const HEIGHT: u32 = 2;
    const TWO_COLORS: u32 = 2;
    const PIXELS: u32 = BITMAPINFOHEADER + TWO_COLORS * 4;
    for (is64, wide, compression) in iproduct!([false, true], [false, true], [BI_RLE4, BI_RLE8]) {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        let api = if wide { "LoadBitmapW" } else { "LoadBitmapA" };
        let load = |emu: &mut Emu| call(emu, "user32.dll", api, &[base, RESOURCE_NAME_ID]);
        let directory = base + RESOURCE_RVA;
        let size = directory + RESOURCE_DATA_ENTRY + 4;
        let dib = base + RESOURCE_PAYLOAD;
        let depth = if compression == BI_RLE4 { 4 } else { 8 };
        emu.maps.write_dword(directory + RESOURCE_ENTRY, RT_BITMAP);
        emu.maps.write_dword(dib, BITMAPINFOHEADER);
        emu.maps.write_dword(dib + 4, WIDTH);
        emu.maps.write_dword(dib + 8, HEIGHT);
        emu.maps.write_word(dib + 12, 1);
        emu.maps.write_word(dib + 14, depth);
        emu.maps.write_dword(dib + 16, compression);
        emu.maps.write_dword(dib + 32, TWO_COLORS);

        // A run followed by five literal pixels, EOL, a delta, another run and EOB.
        let mut bytes = vec![1, 0, 0, 5];
        if compression == BI_RLE4 {
            bytes.extend([0x10, 0x01, 0x10, 0]);
        } else {
            bytes.extend([1, 0, 0, 1, 1, 0]);
        }
        bytes.extend([0, 0, 0, 2, 1, 0, 5, 0, 0, 1]);
        let pixels = dib + PIXELS as u64;
        let length = bytes.len() as u32;
        emu.maps.write_dword(size, PIXELS + length);
        emu.maps.write_dword(dib + 20, length);
        emu.maps.write_bytes(pixels, &bytes);
        let bitmap = load(&mut emu);
        assert_ne!(bitmap, 0);
        let count = if is64 { 32 } else { 24 };
        assert_eq!(
            call(&mut emu, "gdi32.dll", "GetObjectW", &[bitmap, count, data]),
            count
        );
        assert_eq!(emu.maps.read_dword(data + 4), Some(WIDTH));
        assert_eq!(emu.maps.read_dword(data + 8), Some(HEIGHT));
        assert_eq!(call(&mut emu, "gdi32.dll", "DeleteObject", &[bitmap]), 1);

        for invalid_size in [length - 1, length + 1] {
            emu.maps.write_dword(dib + 20, invalid_size);
            assert_eq!(load(&mut emu), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        }
        emu.maps.write_dword(dib + 20, length);
        emu.maps.write_dword(dib + 8, (-(HEIGHT as i32)) as u32);
        assert_eq!(load(&mut emu), 0);
        emu.maps.write_dword(dib + 8, HEIGHT);
        emu.maps.write_byte(pixels, WIDTH as u8 + 1);
        assert_eq!(load(&mut emu), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
    }
}

#[test]
fn bitmap_resources_validate_dib_rows_and_create_owned_gdi_objects() {
    const RT_BITMAP: u32 = 2;
    const RESOURCE_ENTRY: u64 = 16;
    const HEADER: u32 = 40;
    const WIDTH: u32 = 3;
    const HEIGHT: u32 = 2;
    const STRIDE: u32 = 12; // Three RGB triples with DWORD row alignment.
    const OBJ_BITMAP: u64 = 7;
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, base, data) = prepare_resource_image(is64, false);
        let api = if wide { "LoadBitmapW" } else { "LoadBitmapA" };
        let load = |emu: &mut Emu, name| call(emu, "user32.dll", api, &[base, name]);
        assert_eq!(load(&mut emu, RESOURCE_NAME_ID), 0);
        assert_eq!(emu.get_last_error(), ERROR_RESOURCE_TYPE_NOT_FOUND);
        let directory = base + RESOURCE_RVA;
        let size = directory + RESOURCE_DATA_ENTRY + 4;
        let dib = base + RESOURCE_PAYLOAD;
        let length = HEADER + STRIDE * HEIGHT;
        emu.maps.write_dword(directory + RESOURCE_ENTRY, RT_BITMAP);
        emu.maps
            .write_bytes(dib, &[0; (HEADER + STRIDE * HEIGHT) as usize]);
        emu.maps.write_dword(dib, HEADER);
        emu.maps.write_dword(dib + 4, WIDTH);
        emu.maps.write_dword(dib + 8, (-(HEIGHT as i32)) as u32);
        emu.maps.write_word(dib + 12, 1);
        emu.maps.write_word(dib + 14, 24);
        emu.maps.write_dword(size, length - 1);
        assert_eq!(load(&mut emu, RESOURCE_NAME_ID), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        emu.maps.write_dword(size, length);
        let bitmap = load(&mut emu, RESOURCE_NAME_ID);
        assert_ne!(bitmap, 0);
        strings::write_string(&mut emu, data, &format!("#{RESOURCE_NAME_ID}"), wide);
        let copy = load(&mut emu, data);
        assert_ne!(copy, 0);
        assert_ne!(copy, bitmap);
        let gdi = |emu: &mut Emu, api, args: &[u64]| call(emu, "gdi32.dll", api, args);
        assert_eq!(gdi(&mut emu, "GetObjectType", &[bitmap]), OBJ_BITMAP);
        let bytes = if is64 { 32 } else { 24 };
        assert_eq!(gdi(&mut emu, "GetObjectW", &[bitmap, bytes, data]), bytes);
        assert_eq!(emu.maps.read_dword(data + 4), Some(WIDTH));
        assert_eq!(emu.maps.read_dword(data + 8), Some(HEIGHT));
        assert_eq!(emu.maps.read_word(data + 18), Some(32));
        assert_eq!(gdi(&mut emu, "DeleteObject", &[bitmap]), 1);
        assert_eq!(gdi(&mut emu, "GetObjectType", &[bitmap]), 0);
        assert_eq!(gdi(&mut emu, "DeleteObject", &[copy]), 1);

        // A core DIB uses unsigned dimensions and RGB triples for palette entries.
        const CORE_HEADER: u32 = 12;
        const PALETTE: [u8; 6] = [0, 0, 0, 255, 255, 255];
        let core_size = CORE_HEADER + PALETTE.len() as u32 + HEIGHT * 4;
        emu.maps.write_dword(dib, CORE_HEADER);
        emu.maps.write_word(dib + 4, WIDTH as u16);
        emu.maps.write_word(dib + 6, HEIGHT as u16);
        emu.maps.write_word(dib + 8, 1);
        emu.maps.write_word(dib + 10, 1);
        emu.maps.write_bytes(dib + CORE_HEADER as u64, &PALETTE);
        emu.maps.write_dword(size, core_size - 1);
        assert_eq!(load(&mut emu, RESOURCE_NAME_ID), 0);
        emu.maps.write_dword(size, core_size);
        let mono = load(&mut emu, RESOURCE_NAME_ID);
        assert_eq!(gdi(&mut emu, "GetObjectW", &[mono, bytes, data]), bytes);
        assert_eq!(emu.maps.read_word(data + 18), Some(1));
        assert_eq!(gdi(&mut emu, "DeleteObject", &[mono]), 1);

        const OBM_CHECK: u64 = 32760;
        let check = call(&mut emu, "user32.dll", api, &[0, OBM_CHECK]);
        assert_eq!(gdi(&mut emu, "GetObjectA", &[check, bytes, data]), bytes);
        assert_eq!(emu.maps.read_dword(data + 4), Some(15));
        assert_eq!(emu.maps.read_word(data + 18), Some(1));
        assert_eq!(gdi(&mut emu, "DeleteObject", &[check]), 1);
    }
}

#[test]
fn duplicate_file_handles_share_the_cursor_until_the_last_close() {
    let dll = "kernel32.dll";
    for is64 in [false, true] {
        let (mut emu, out) = prepare(is64);
        let file = FileHandle::from_guest_bytes(
            r"C:\shared".into(),
            b"abcd".to_vec(),
            GENERIC_READ,
            0,
            FILE_SHARE_READ,
        );
        let source = emu.handle_management.insert_file_handle(file) as u64;
        let current = NT_CURRENT_PROCESS;
        let same = DUPLICATE_SAME_ACCESS as u64;
        let args = [current, source, current, out, 0, 1, same];
        assert_eq!(call(&mut emu, dll, "DuplicateHandle", &args), 1);
        let copy = read_pointer(&emu, out).unwrap();
        assert_ne!(copy, source);
        assert_eq!(emu.handle_management.handle_attributes(source), Some(0));
        assert_eq!(
            emu.handle_management.handle_attributes(copy),
            Some(OBJ_INHERIT)
        );
        let native_args = [
            current,
            copy,
            current,
            out,
            0,
            0,
            same | DUPLICATE_SAME_ATTRIBUTES as u64,
        ];
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtDuplicateObject", &native_args),
            STATUS_SUCCESS
        );
        let third = read_pointer(&emu, out).unwrap();
        assert_eq!(
            emu.handle_management.handle_attributes(third),
            Some(OBJ_INHERIT)
        );
        let buffer = out + 16;
        let count = buffer + 4;
        for (handle, expected) in [(copy, b'a'), (source, b'b'), (third, b'c')] {
            assert_eq!(
                call(&mut emu, dll, "ReadFile", &[handle, buffer, 1, count, 0]),
                1
            );
            assert_eq!(emu.maps.read_byte(buffer), Some(expected));
            assert_eq!(call(&mut emu, dll, "CloseHandle", &[handle]), 1);
        }
        assert_eq!(call(&mut emu, dll, "DuplicateHandle", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(read_pointer(&emu, out), Some(0));
    }
}

#[test]
fn find_first_file_sees_a_mapped_executable_in_the_drive_root() {
    let dll = "kernel32.dll";
    for is64 in [false, true] {
        let (mut emu, data) = prepare(is64);
        let dir = tempdir().unwrap();
        let image = dir.path().join("input.bin");
        fs::write(&image, b"guest").unwrap();
        let guest = dir.path().join("root");
        fs::create_dir_all(guest.join("C")).unwrap();
        emu.init_file_system_with_mappings(
            Some(guest),
            vec![(r"C:\app.exe".try_into().unwrap(), image)],
        )
        .unwrap();
        let out = data + 128;
        for pattern in [r"C:\app.exe", r"C:\*.EXE"] {
            emu.maps.write_wide_string(data, pattern);
            let search = call(&mut emu, dll, "FindFirstFileW", &[data, out]);
            assert_ne!(search as u32, u32::MAX);
            assert_eq!(emu.maps.read_dword(out + 32), Some(5));
            assert_eq!(emu.maps.read_wide_string(out + 44), "app.exe");
            assert_eq!(call(&mut emu, dll, "FindClose", &[search]), 1);
        }
    }
}

#[test]
fn lock_file_ex_tracks_ranges_across_handles_and_releases_on_close() {
    let dll = "kernel32.dll";
    for is64 in [false, true] {
        let (mut emu, overlapped) = prepare(is64);
        let open = |emu: &mut Emu| {
            emu.handle_management
                .insert_file_handle(FileHandle::from_guest_bytes(
                    r"C:\shared".into(),
                    b"abcd".to_vec(),
                    GENERIC_READ,
                    0,
                    FILE_SHARE_READ,
                )) as u64
        };
        let a = open(&mut emu);
        let b = open(&mut emu);
        let exclusive = (LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY) as u64;
        let lock = |emu: &mut Emu, h, flags, high| {
            call(emu, dll, "LockFileEx", &[h, flags, 0, 1, high, overlapped])
        };
        let unlock =
            |emu: &mut Emu, h, high| call(emu, dll, "UnlockFileEx", &[h, 0, 1, high, overlapped]);
        let offset = overlapped + 2 * pointer_size(&emu);
        assert!(emu.maps.write_bytes(overlapped, &[0; 32]));
        let security = overlapped + 64;
        assert!(emu.maps.write_bytes(security, &[0; 24]));
        let event = call(&mut emu, dll, "CreateEventW", &[security, 0, 0, 0]);
        assert_ne!(event, 0);
        let poll = |emu: &mut Emu| call(emu, dll, "WaitForSingleObject", &[event, 0]);
        assert_eq!(poll(&mut emu), WAIT_TIMEOUT);
        let event_field = offset + size_of::<u64>() as u64;
        assert!(write_pointer(&mut emu, event_field, event));
        assert_eq!(lock(&mut emu, a, exclusive, 1), 1);
        assert_eq!(poll(&mut emu), WAIT_OBJECT_0);
        assert_eq!(poll(&mut emu), WAIT_TIMEOUT);
        assert!(write_pointer(&mut emu, event_field, 0));
        assert_eq!(call(&mut emu, dll, "CloseHandle", &[event]), 1);
        emu.maps.write_dword(offset + 4, 1);
        assert_eq!(lock(&mut emu, b, exclusive, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_LOCK_VIOLATION);
        emu.maps.write_qword(offset, 0);
        let buffer = overlapped + 48;
        assert_eq!(
            call(&mut emu, dll, "ReadFile", &[b, buffer, 1, buffer + 4, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_LOCK_VIOLATION);
        assert_eq!(unlock(&mut emu, a, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOT_LOCKED);
        assert_eq!(unlock(&mut emu, a, 1), 1);
        for handle in [a, b] {
            assert_eq!(
                lock(&mut emu, handle, LOCKFILE_FAIL_IMMEDIATELY as u64, 0),
                1
            );
        }
        assert_eq!(unlock(&mut emu, b, 0), 1);
        assert_eq!(call(&mut emu, dll, "CloseHandle", &[a]), 1);
        assert_eq!(lock(&mut emu, b, exclusive, 0), 1);
        assert_eq!(unlock(&mut emu, b, 0), 1);
    }
}

#[test]
fn shell_delete_only_removes_the_callers_own_guest_tree() {
    const DIRECTORY: &str = r"C:\work";
    const FILE: &str = r"C:\work\foo.txt";
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let sandbox = tempdir().unwrap();
        let drive = sandbox.path().join("c");
        fs::create_dir(&drive).unwrap();
        let (mut emu, data) = prepare(is64);
        emu.init_file_system_with_mappings(Some(sandbox.path().to_path_buf()), vec![])
            .unwrap();
        let width = pointer_size(&emu);
        let source = data + 128;
        let file = source + 128;
        let flags = data + 4 * width;
        // The 32-bit shell header packs BOOL immediately after FILEOP_FLAGS.
        let aborted = flags + if is64 { 4 } else { 2 };
        emu.maps.write_string(file, DIRECTORY);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "CreateDirectoryA", &[file, 0]),
            1
        );
        emu.maps.write_string(file, FILE);
        let handle = call(
            &mut emu,
            "kernel32.dll",
            "CreateFileA",
            &[file, GENERIC_WRITE as u64, 0, 0, CREATE_ALWAYS as u64, 0, 0],
        );
        assert_ne!(handle as u32, u32::MAX);
        assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[handle]), 1);
        emu.maps.write_dword(data + width, FO_DELETE);
        assert!(write_pointer(&mut emu, data + 2 * width, source));
        emu.maps.write_word(flags, FOF_NOCONFIRMATION | FOF_SILENT);
        emu.maps.write_dword(aborted, u32::MAX);
        let api = if wide {
            "SHFileOperationW"
        } else {
            "SHFileOperationA"
        };
        if wide {
            emu.maps
                .write_wide_string(source, &format!("{DIRECTORY}\0"));
        } else {
            emu.maps.write_string(source, &format!("{DIRECTORY}\0"));
        }
        let dir = drive.join("work");
        let external = dir.join("other.txt");
        fs::write(&external, b"existing").unwrap();
        assert_ne!(call(&mut emu, "shell32.dll", api, &[data]), 0);
        assert_eq!(emu.maps.read_dword(aborted), Some(1));
        assert_eq!(fs::read(&external).unwrap(), b"existing");
        assert!(dir.join("foo.txt").is_file());
        fs::remove_file(external).unwrap();
        assert_eq!(call(&mut emu, "shell32.dll", api, &[data]), 0);
        assert_eq!(emu.maps.read_dword(aborted), Some(0));
        assert!(!dir.exists());
    }
}
