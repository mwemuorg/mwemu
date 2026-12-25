use std::collections::HashSet;
use std::fs;
use std::mem::offset_of;
use std::sync::atomic::Ordering;

use goblin::pe::PE;
use goblin::pe::characteristic::IMAGE_FILE_DLL;
use goblin::pe::header::{CoffHeader, SIZEOF_PE_MAGIC};

use crate::api::windows::common::sections;
use crate::arch::x86::context::context64::Context64;
use crate::emu::object_handle::{FileImageSection, NativeObject};
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{
    ALLOCATION_GRANULARITY, Allocation, MemoryKind, PAGE_SIZE, PageState,
};
use crate::syscall::windows::syscall64;
use crate::tests::helpers;
use crate::threading::context::ThreadContext;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::winapi::common::ntdll::ObjectAttributes;
use crate::winapi::common::process::current_process_id;
use crate::windows::constants::crypto::{
    BCRYPT_CIPHER_INTERFACE, BCRYPT_HASH_INTERFACE, CRYPT_ALL_PROVIDERS, CRYPT_UM,
    MS_PRIMITIVE_PROVIDER,
};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::{
    FILE_ATTRIBUTE_NORMAL, FILE_BOTH_DIRECTORY_INFORMATION,
    FILE_DEVICE_ALLOW_APPCONTAINER_TRAVERSAL, FILE_DEVICE_CONSOLE, FILE_DEVICE_DISK,
    FILE_DEVICE_IS_MOUNTED, FILE_DIRECTORY_FILE, FILE_DISALLOW_EXCLUSIVE,
    FILE_FS_DEVICE_INFORMATION, FILE_LIST_DIRECTORY, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPENED, FILE_POSITION_INFORMATION, FILE_READ_DATA, FILE_SHARE_READ,
    FILE_SYNCHRONOUS_IO_NONALERT, FILE_TRAVERSE, FILE_WRITE_DATA, SL_RESTART_SCAN,
    SL_RETURN_SINGLE_ENTRY,
};
use crate::windows::constants::memory::*;
use crate::windows::constants::nls::EN_US_LOCALE;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{
    CURRENT_THREAD_EFFECTIVE_TOKEN, GENERIC_READ, IMPERSONATION_LEVEL_IMPERSONATION,
    SECURITY_DYNAMIC_TRACKING, SECURITY_QOS_SIZE, SYNCHRONIZE, TOKEN_QUERY, TOKEN_STATISTICS,
    TOKEN_USER,
};
use crate::windows::constants::syscalls::*;
use crate::windows::constants::system::{
    ETW_ADD_NOTIFICATION_EVENT, ETW_NT_FLAGS_TRACE_EVENT_NOREG, ETW_REGISTER_GUIDS,
    ETW_SET_PROVIDER_TRAITS, MANAGE_HOT_PATCH_CHECK_ENABLED, MANAGE_HOT_PATCH_QUERY_SINGLE_PATCH,
    SYSTEM_BASIC_INFORMATION, TIMER2_ATTRIBUTE_NO_WAKE, TIMER2_ATTRIBUTE_NOTIFICATION,
    WIN11_ETW_WNF_EVENT_MASK, WIN11_ETW_WNF_STATE,
};
use crate::windows::peb::{init_loader_data, peb64};
use crate::windows::structures::{
    LdrDataTableEntry64, MemoryBasicInformation64, Peb64, PebLdrData64, RtlUserProcessParameters64,
    Structure, TEB64, UnicodeString64,
};
use crate::windows::time::guest_file_time;
use crate::{ApiMode, emu, emu32, emu64};

fn setup_emu64_syscall() -> emu::Emu {
    let mut emu = emu64();
    emu.maps
        .create_map("stack", 0x100000, 0x20000, Permission::READ_WRITE)
        .expect("create stack map");
    emu.regs_mut().rsp = 0x101000;
    emu
}

#[test]
fn canonical_syscall_names_distinguish_alpc_from_file_queries() {
    let mut unique = HashSet::new();
    for number in 0..=WIN64_NTWAITLOWEVENTPAIR {
        let name = syscall64::what_syscall(number);
        assert!(
            !name.starts_with("NtSyscall_unknown"),
            "missing {number:#x}"
        );
        assert!(unique.insert(name), "duplicate name at {number:#x}");
    }
    assert_eq!(
        syscall64::what_syscall(WIN64_NTALPCSENDWAITRECEIVEPORT),
        "NtAlpcSendWaitReceivePort"
    );
    assert_eq!(
        syscall64::what_syscall(WIN64_NTAREMAPPEDFILESTHESAME),
        "NtAreMappedFilesTheSame"
    );
    assert_eq!(
        syscall64::what_syscall(u64::MAX),
        format!("NtSyscall_unknown(0x{:x})", u64::MAX)
    );
}

#[test]
fn nt_query_virtual_memory_distinguishes_pages_regions_and_working_sets() {
    const BASE: u64 = 0x40_0000;
    const SIZE: u64 = 3 * PAGE_SIZE;
    const OUT: u64 = 0x50_0000;
    const RETURNED: u64 = OUT + 0x100;
    const REGION: u64 = 3;
    const WORKING_SET_EX: u64 = 4;
    const REGION_EX: u64 = 7;
    const BASIC_SIZE_OFFSET: u64 = 0x18;
    const REGION_SIZE_OFFSET: u64 = 0x10;
    const COMMIT_SIZE_OFFSET: u64 = 0x18;
    const VALID: u64 = 1;

    let mut emu = setup_emu64_syscall();
    emu.maps
        .reserve_private(BASE, SIZE, PAGE_READWRITE, Permission::READ_WRITE, false)
        .unwrap();
    emu.maps
        .commit_memory(BASE, PAGE_SIZE, PAGE_READWRITE, Permission::READ_WRITE)
        .unwrap();
    emu.maps
        .create_map("io", OUT, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    let query = |emu: &mut emu::Emu, class, output, size, returned| {
        native_test_call(
            emu,
            WIN64_NTQUERYVIRTUALMEMORY,
            &[NT_CURRENT_PROCESS, BASE, class, output, size, returned],
        )
    };

    for class in [
        MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION,
        MEMORY_INFORMATION_CLASS_MEMORY_PRIVILEGED_BASIC_INFORMATION,
    ] {
        let size = size_of::<MemoryBasicInformation64>() as u64;
        assert_eq!(query(&mut emu, class, OUT, size, RETURNED), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_qword(RETURNED), Some(size));
        assert_eq!(emu.maps.read_qword(OUT), Some(BASE));
        assert_eq!(
            emu.maps.read_qword(OUT + BASIC_SIZE_OFFSET),
            Some(PAGE_SIZE)
        );
    }

    for (class, size) in [(REGION, 0x20), (REGION_EX, 0x30)] {
        assert!(emu.maps.write_byte(OUT + size, 0xcc));
        assert_eq!(query(&mut emu, class, OUT, size, RETURNED), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_qword(RETURNED), Some(size));
        assert_eq!(emu.maps.read_qword(OUT), Some(BASE));
        assert_eq!(emu.maps.read_qword(OUT + REGION_SIZE_OFFSET), Some(SIZE));
        assert_eq!(
            emu.maps.read_qword(OUT + COMMIT_SIZE_OFFSET),
            Some(PAGE_SIZE)
        );
        assert_eq!(emu.maps.read_byte(OUT + size), Some(0xcc));
        let tail = OUT + PAGE_SIZE - 4;
        assert!(emu.maps.write_dword(tail, 0xdead_beef));
        assert_eq!(
            query(&mut emu, class, tail, size, 0),
            STATUS_ACCESS_VIOLATION
        );
        assert_eq!(
            query(&mut emu, class, OUT, size, tail),
            STATUS_ACCESS_VIOLATION
        );
        assert_eq!(emu.maps.read_dword(tail), Some(0xdead_beef));
        assert_eq!(
            query(&mut emu, class, OUT, size - 1, 0),
            STATUS_INFO_LENGTH_MISMATCH
        );
    }

    let word = size_of::<u64>() as u64;
    let second = OUT + 2 * word;
    assert!(emu.maps.write_qword(OUT, BASE));
    assert!(emu.maps.write_qword(second, BASE + PAGE_SIZE));
    assert_eq!(
        query(&mut emu, WORKING_SET_EX, OUT, 4 * word, RETURNED),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(OUT), Some(BASE));
    assert_eq!(emu.maps.read_qword(OUT + word).unwrap() & VALID, VALID);
    assert_eq!(emu.maps.read_qword(second), Some(BASE + PAGE_SIZE));
    assert_eq!(emu.maps.read_qword(second + word), Some(0));
}

#[test]
fn nt_map_view_of_section_preserves_page_permissions() {
    helpers::setup();
    let cases = [
        (PAGE_NOACCESS, Permission::NONE),
        (PAGE_READONLY, Permission::READ),
        (PAGE_READWRITE, Permission::READ_WRITE),
        (PAGE_WRITECOPY, Permission::READ_WRITE),
        (PAGE_EXECUTE, Permission::EXECUTE),
        (PAGE_EXECUTE_READ, Permission::READ_EXECUTE),
        (PAGE_EXECUTE_READWRITE, Permission::READ_WRITE_EXECUTE),
        (PAGE_EXECUTE_WRITECOPY, Permission::READ_WRITE_EXECUTE),
        (PAGE_EXECUTE_READ | PAGE_NOCACHE, Permission::READ_EXECUTE),
    ];
    for (protection, expected) in cases {
        let mut emu = setup_emu64_syscall();
        emu.syscall_name_by_real
            .insert(WIN64_NTMAPVIEWOFSECTION, "NtMapViewOfSection".into());
        let rsp = emu.regs().rsp;
        let base_ptr = rsp + 0x100;
        let size_ptr = base_ptr + 8;

        let maximum = base_ptr + 16;
        let section_out = maximum + 8;
        assert!(emu.maps.write_qword(maximum, PAGE_SIZE));
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTCREATESECTION,
                &[
                    section_out,
                    u64::from(SECTION_ALL_ACCESS),
                    0,
                    maximum,
                    u64::from(PAGE_EXECUTE_READWRITE),
                    u64::from(SEC_COMMIT),
                    0
                ]
            ),
            STATUS_SUCCESS
        );
        let section_handle = emu.maps.read_qword(section_out).unwrap();
        emu.maps.write_qword(rsp + 0x28, 0);
        emu.maps.write_qword(rsp + 0x30, 0);
        assert!(emu.maps.write_qword(base_ptr, 0));
        assert!(emu.maps.write_qword(size_ptr, PAGE_SIZE));
        assert!(emu.maps.write_qword(rsp + 0x38, size_ptr));
        assert!(emu.maps.write_dword(rsp + 0x40, VIEW_SHARE));
        assert!(emu.maps.write_dword(rsp + 0x50, protection));
        emu.regs_mut().rax = WIN64_NTMAPVIEWOFSECTION;
        emu.regs_mut().rcx = section_handle;
        emu.regs_mut().rdx = NT_CURRENT_PROCESS;
        emu.regs_mut().r8 = base_ptr;
        emu.regs_mut().r9 = 0;

        syscall64::gateway(&mut emu);

        if matches!(protection, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY) {
            assert_eq!(emu.regs().rax, STATUS_NOT_IMPLEMENTED);
            assert_eq!(emu.maps.read_qword(base_ptr), Some(0));
            continue;
        }
        assert_eq!(emu.regs().rax, STATUS_SUCCESS, "protection {protection:#x}");
        let base = emu.maps.read_qword(base_ptr).expect("mapped base");
        let map = emu.maps.get_mem_by_addr(base).expect("mapped section view");
        assert_eq!(map.permission(), expected, "protection {protection:#x}");
        assert_eq!(emu.maps.read_qword(size_ptr), Some(PAGE_SIZE));
    }
}

#[test]
fn mapping_a_known_dll_leaves_the_guest_loader_lists_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let template = PE::parse(helpers::LOADER64).unwrap();
    let import = template
        .imports
        .iter()
        .find(|entry| entry.dll.eq_ignore_ascii_case("kernel32.dll") && entry.rva != 0)
        .unwrap();
    let coff = template.header.dos_header.pe_pointer as usize + SIZEOF_PE_MAGIC;
    let flags = coff + offset_of!(CoffHeader, characteristics);
    let mut dll = helpers::LOADER64.to_vec();
    dll[flags..flags + size_of::<u16>()].copy_from_slice(
        &(template.header.coff_header.characteristics | IMAGE_FILE_DLL).to_le_bytes(),
    );
    fs::write(dir.path().join("probe.dll"), dll).unwrap();

    let mut emu = setup_emu64_syscall();
    emu.cfg.maps_folder = dir.path().display().to_string();
    emu.cfg.winver = None;
    peb64::init_peb(&mut emu).unwrap();
    let loader_lists = emu.maps.get_mem("ldr").get_bytes().into_owned();
    let section = 0x1234;
    emu.section_handles.insert(section, "probe.dll".into());
    let base_out = emu.sp() + 0x100;
    let size_out = base_out + 8;
    let args = [
        section,
        NT_CURRENT_PROCESS,
        base_out,
        0,
        0,
        0,
        size_out,
        VIEW_SHARE as u64,
        0,
        PAGE_READONLY as u64,
    ];

    for _ in 0..2 {
        emu.maps.write_qword(base_out, 0);
        emu.maps.write_qword(size_out, 0);
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTMAPVIEWOFSECTION, &args),
            STATUS_SUCCESS
        );
        let header = emu.maps.get_mem("probe.pe");
        let image = emu.maps.allocation_at(header.get_base()).unwrap();
        assert_eq!(image.kind, MemoryKind::Image);
        assert_eq!(emu.maps.read_qword(base_out), Some(image.base));
        assert_eq!(emu.maps.read_qword(size_out), Some(image.size));
        assert_eq!(emu.maps.get_mem("ldr").get_bytes().as_ref(), loader_lists);
        assert_eq!(
            emu.maps.read_qword(image.base + import.offset as u64),
            Some(import.rva as u64)
        );
        assert!(emu.maps.get_map_by_name("kernel32.pe").is_none());
    }
}

#[test]
fn nt_allocate_virtual_memory_success_maps_region() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    emu.maps
        .create_map("io", 0x520000, 0x2000, Permission::READ_WRITE)
        .expect("create io map");

    emu.maps.write_qword(0x520000, 0); // base address in/out
    emu.maps.write_qword(0x520008, 0x2000); // region size in/out

    emu.regs_mut().rax = WIN64_NTALLOCATEVIRTUALMEMORY;
    emu.regs_mut().rcx = !0;
    emu.regs_mut().rdx = 0x520000; // base ptr
    emu.regs_mut().r8 = 0; // zero bits
    emu.regs_mut().r9 = 0x520008; // region size ptr
    emu.maps
        .write_dword(emu.regs().rsp + 0x28, MEM_COMMIT | MEM_RESERVE);
    emu.maps.write_dword(emu.regs().rsp + 0x30, PAGE_READWRITE);

    syscall64::gateway(&mut emu);

    let base = emu.maps.read_qword(0x520000).unwrap_or(0);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert!(base != 0);
    assert!(emu.maps.is_mapped(base));
}

#[test]
fn nt_write_then_read_virtual_memory_roundtrip() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    emu.maps
        .create_map("src", 0x530000, 0x1000, Permission::READ_WRITE)
        .expect("create src");
    emu.maps
        .create_map("dst", 0x540000, 0x1000, Permission::READ_WRITE)
        .expect("create dst");
    emu.maps
        .create_map("out", 0x550000, 0x1000, Permission::READ_WRITE)
        .expect("create out");

    let payload = b"mwemu-nt-rw";
    assert!(emu.maps.write_bytes(0x530100, payload));

    emu.regs_mut().rax = WIN64_NTWRITEVIRTUALMEMORY;
    emu.regs_mut().rcx = !0;
    emu.regs_mut().rdx = 0x540100; // target base
    emu.regs_mut().r8 = 0x530100; // source buffer
    emu.regs_mut().r9 = u64::try_from(payload.len()).expect("payload length fits u64");
    emu.maps.write_qword(emu.regs().rsp + 0x28, 0x550080); // bytes written ptr
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_qword(0x550080).unwrap_or(0),
        u64::try_from(payload.len()).expect("payload length fits u64")
    );

    emu.regs_mut().rax = WIN64_NTREADVIRTUALMEMORY;
    emu.regs_mut().rcx = !0;
    emu.regs_mut().rdx = 0x540100; // source in target region
    emu.regs_mut().r8 = 0x550100; // destination buffer
    emu.regs_mut().r9 = u64::try_from(payload.len()).expect("payload length fits u64");
    emu.maps.write_qword(emu.regs().rsp + 0x28, 0x550088); // bytes read ptr
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_qword(0x550088).unwrap_or(0),
        u64::try_from(payload.len()).expect("payload length fits u64")
    );
    assert_eq!(
        emu.maps.read_bytes(0x550100, payload.len()).as_ref(),
        payload
    );
}

#[test]
fn invalid_native_open_preserves_the_output_and_current_process_termination_stops_execution() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    emu.maps
        .create_map("io", 0x570000, 0x1000, Permission::READ_WRITE)
        .expect("create io");

    let output = 0x570080;
    let sentinel = 0xfa11;
    emu.maps.write_qword(output, sentinel);
    emu.regs_mut().rax = WIN64_NTOPENPROCESS;
    emu.regs_mut().rcx = output;
    emu.regs_mut().rdx = 0;
    emu.regs_mut().r8 = 0;
    emu.regs_mut().r9 = 0;
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_ACCESS_VIOLATION);
    assert_eq!(emu.maps.read_qword(output), Some(sentinel));

    emu.is_running.store(1, Ordering::Relaxed);
    emu.regs_mut().rax = WIN64_NTTERMINATEPROCESS;
    emu.regs_mut().rcx = !0;
    emu.regs_mut().rdx = 0;
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.is_running.load(Ordering::Relaxed), 0);
}

// ---------------------------------------------------------------------------
// NtQuerySystemInformation
// ---------------------------------------------------------------------------

const SYSTEM_TIME_OF_DAY_INFORMATION: u64 = 3;

// x64 native ABI sizes used by these tests. Sourced from PHNT ntexapi.h.
const NATIVE_SYSTEM_BASIC_INFO_SIZE: u32 = 0x40;
const NATIVE_SYSTEM_PROCESSOR_INFO_SIZE: u32 = 0x0C;
const NATIVE_SYSTEM_FILE_CACHE_INFO_SIZE: u32 = 0x40;
const NATIVE_SYSTEM_MODULE_INFO_REQUIRED: u32 = 0x130;
const NATIVE_SYSTEM_MODULE_INFO_EX_REQUIRED: u32 = 0x140;
const NATIVE_SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE: u32 = 0x20;
const NATIVE_SYSTEM_PROCESS_INFO_PREFIX_SIZE: u32 = 0x100;
const NATIVE_SYSTEM_THREAD_INFO_SIZE: u32 = 0x50;
const NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE: u32 = 0x30;
const NATIVE_SYSTEM_DEVICE_INFO_SIZE: u32 = 0x18;
const NATIVE_SYSTEM_EXCEPTION_INFO_SIZE: u32 = 0x10;
const NATIVE_SYSTEM_CODE_INTEGRITY_INFO_SIZE: u32 = 0x08;
const NATIVE_SYSTEM_MEMORY_LIST_INFO_SIZE: u32 = 0xB0;
const NATIVE_SYSTEM_ERROR_PORT_TIMEOUTS_SIZE: u32 = 0x08;
const NATIVE_SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE: u32 = 0x04;
const NATIVE_SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE: u32 = 4 * 0x30;
const NATIVE_SYSTEM_EXTENDED_HANDLE_HEADER_SIZE: u32 = 0x10;
const NATIVE_SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE: u32 = 0x03;

fn ensure_qsi_map(emu: &mut emu::Emu, addr: u64) {
    let base = addr & !(PAGE_SIZE - 1);
    if emu.maps.is_mapped(base) {
        return;
    }
    let name = format!("qsi_io_{:x}", base);
    emu.maps
        .create_map(&name, base, 4 * PAGE_SIZE, Permission::READ_WRITE)
        .expect("create qsi io map");
}

/// Prepare writable buffers. Pointer validation tests supply their own maps.
fn setup_qsi(emu: &mut emu::Emu, class: u64, buf: u64, len: u32, ret_len: u64) {
    ensure_qsi_map(emu, buf);
    if ret_len != 0 {
        ensure_qsi_map(emu, ret_len);
    }
    set_qsi_args(emu, class, buf, len, ret_len);
}

fn set_qsi_args(emu: &mut emu::Emu, class: u64, buf: u64, len: u32, ret_len: u64) {
    emu.regs_mut().rax = WIN64_NTQUERYSYSTEMINFORMATION;
    emu.regs_mut().rcx = class;
    emu.regs_mut().rdx = buf;
    emu.regs_mut().r8 = u64::from(len);
    emu.regs_mut().r9 = ret_len;
}

fn sentinel_byte(index: usize) -> u8 {
    u8::try_from((index ^ 0xA5) & 0xFF).expect("sentinel byte fits in u8")
}

/// Fill a buffer with a sentinel pattern that is unlikely to be produced by
/// the dispatcher, so tests can prove the dispatcher did not write beyond the
/// native structure.
fn fill_sentinel(emu: &mut emu::Emu, addr: u64, len: usize) {
    let pattern: Vec<u8> = (0..len).map(sentinel_byte).collect();
    assert!(
        emu.maps.write_bytes(addr, &pattern),
        "write sentinel pattern"
    );
}

const QSI_FIRST_PAGE: u64 = 0x800000;
const QSI_SECOND_PAGE: u64 = QSI_FIRST_PAGE + PAGE_SIZE;
const QSI_READ_ONLY: u64 = QSI_SECOND_PAGE + PAGE_SIZE;
const QSI_HOLE: u64 = QSI_READ_ONLY + 2 * PAGE_SIZE;

fn qsi_with_page_boundaries() -> emu::Emu {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    for (name, base, permissions) in [
        ("first", QSI_FIRST_PAGE, Permission::READ_WRITE),
        ("second", QSI_SECOND_PAGE, Permission::READ_WRITE),
        ("read_only", QSI_READ_ONLY, Permission::READ_EXECUTE),
        ("last", QSI_HOLE - PAGE_SIZE, Permission::READ_WRITE),
    ] {
        emu.maps
            .create_map(name, base, PAGE_SIZE, permissions)
            .unwrap();
    }
    emu
}

#[test]
fn qsi_validates_only_the_pages_needed_for_the_native_output() {
    const SIZE: u32 = NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE;
    const RETURNED: u64 = 0x101100;
    let mut emu = qsi_with_page_boundaries();
    for (output, returned, status) in [
        (0, 0, STATUS_INVALID_PARAMETER),
        (QSI_HOLE, RETURNED, STATUS_ACCESS_VIOLATION),
        (QSI_READ_ONLY, RETURNED, STATUS_ACCESS_VIOLATION),
        (QSI_SECOND_PAGE - 16, RETURNED, STATUS_SUCCESS),
        (QSI_READ_ONLY - 16, RETURNED, STATUS_ACCESS_VIOLATION),
        (QSI_HOLE - 16, RETURNED, STATUS_ACCESS_VIOLATION),
        (QSI_HOLE - SIZE as u64, RETURNED, STATUS_SUCCESS),
        (u64::MAX - 16, 0, STATUS_ACCESS_VIOLATION),
    ] {
        assert!(emu.maps.write_dword(RETURNED, u32::MAX));
        set_qsi_args(
            &mut emu,
            SYSTEM_TIME_OF_DAY_INFORMATION,
            output,
            SIZE,
            returned,
        );
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, status, "output={output:#x}");
        if status == STATUS_SUCCESS {
            assert_eq!(emu.maps.read_dword(RETURNED), Some(SIZE));
        }
    }

    // The caller advertises extra capacity beyond the last writable byte.
    let size = NATIVE_SYSTEM_BASIC_INFO_SIZE;
    set_qsi_args(
        &mut emu,
        SYSTEM_BASIC_INFORMATION,
        QSI_HOLE - size as u64,
        size + 16,
        RETURNED,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.maps.read_dword(RETURNED), Some(size));
}

#[test]
fn qsi_validates_all_four_bytes_of_return_length_across_page_boundaries() {
    let mut emu = qsi_with_page_boundaries();
    let size = NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE;
    for (returned, status) in [
        (QSI_SECOND_PAGE - 2, STATUS_SUCCESS),
        (QSI_READ_ONLY - 2, STATUS_ACCESS_VIOLATION),
        (QSI_READ_ONLY, STATUS_ACCESS_VIOLATION),
        (QSI_HOLE - 2, STATUS_ACCESS_VIOLATION),
        (u64::MAX - 1, STATUS_ACCESS_VIOLATION),
    ] {
        set_qsi_args(
            &mut emu,
            SYSTEM_TIME_OF_DAY_INFORMATION,
            QSI_FIRST_PAGE,
            size,
            returned,
        );
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, status, "ReturnLength={returned:#x}");
        if status == STATUS_SUCCESS {
            for (offset, byte) in size.to_le_bytes().into_iter().enumerate() {
                assert_eq!(emu.maps.read_byte(returned + offset as u64), Some(byte));
            }
        }
    }
}

#[test]
fn qsi_invalid_return_length_overrides_the_class_status() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let output = 0x800100;
    ensure_qsi_map(&mut emu, output);
    for (class, length) in [
        (
            SYSTEM_TIME_OF_DAY_INFORMATION,
            NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE,
        ),
        (
            SYSTEM_TIME_OF_DAY_INFORMATION,
            NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE - 1,
        ),
        (0x5d, 0x100),
        (0xfff, 0x40),
        (2, 0x138),
    ] {
        set_qsi_args(&mut emu, class, output, length, QSI_HOLE);
        syscall64::gateway(&mut emu);
        assert_eq!(
            emu.regs().rax,
            STATUS_ACCESS_VIOLATION,
            "class={class:#x} length={length}"
        );
    }
}

#[test]
fn qsi_unmodeled_classes_do_not_access_the_output_buffer() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    emu.maps
        .create_map(
            "qsi_read_only",
            0x800000,
            PAGE_SIZE,
            Permission::READ_EXECUTE,
        )
        .unwrap();
    for (class, length, status) in [
        (0x5d, 0x100, STATUS_NOT_SUPPORTED),
        (0xfff, 0x40, STATUS_INVALID_INFO_CLASS),
    ] {
        for buffer in [0, 0x800100, 0x900000] {
            let returned = if buffer == 0 { 0 } else { 0x101100 };
            if returned != 0 {
                assert!(emu.maps.write_dword(returned, u32::MAX));
            }
            let length = if buffer == 0 { 0 } else { length };
            set_qsi_args(&mut emu, class, buffer, length, returned);
            syscall64::gateway(&mut emu);
            assert_eq!(
                emu.regs().rax,
                status,
                "class={class:#x} buffer={buffer:#x}"
            );
            if returned != 0 {
                assert_eq!(emu.maps.read_dword(returned), Some(0));
            }
        }
    }
}

#[test]
fn qsi_basic_information_exact_size_writes_native_x64_fields() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let ret_len = 0x101100;
    setup_qsi(
        &mut emu,
        0x00, // SystemBasicInformation
        0x800100,
        NATIVE_SYSTEM_BASIC_INFO_SIZE,
        ret_len,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    // ABI offsets from the x64 SYSTEM_BASIC_INFORMATION definition.
    assert_eq!(emu.maps.read_dword(ret_len).unwrap_or(0), 0x40);
    assert_eq!(emu.maps.read_dword(0x800108).unwrap_or(0), 0x1000); // PageSize
    assert_eq!(emu.maps.read_dword(0x80010C).unwrap_or(0), 0x0010_0000); // NumberOfPhysicalPages
    assert_eq!(emu.maps.read_dword(0x800118).unwrap_or(0), 0x0001_0000); // AllocationGranularity
    assert_eq!(
        emu.maps.read_qword(0x800120).unwrap_or(0),
        0x0000_0000_0001_0000
    ); // MinimumUserModeAddress
    assert_eq!(
        emu.maps.read_qword(0x800128).unwrap_or(0),
        0x0000_7fff_fffe_ffff
    ); // MaximumUserModeAddress
    assert_eq!(emu.maps.read_qword(0x800130), Some(0b1111)); // ActiveProcessorsAffinityMask
    assert_eq!(emu.maps.read_byte(0x800138), Some(4)); // NumberOfProcessors
}

#[test]
fn qsi_buffer_sizes_and_write_boundaries() {
    // Independent x64 ABI sizes. The process record includes one thread.
    const CASES: &[(u64, u32)] = &[
        (0x00, NATIVE_SYSTEM_BASIC_INFO_SIZE),
        (0x01, NATIVE_SYSTEM_PROCESSOR_INFO_SIZE),
        (
            SYSTEM_TIME_OF_DAY_INFORMATION,
            NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE,
        ),
        (
            0x05,
            NATIVE_SYSTEM_PROCESS_INFO_PREFIX_SIZE + NATIVE_SYSTEM_THREAD_INFO_SIZE,
        ),
        (0x07, NATIVE_SYSTEM_DEVICE_INFO_SIZE),
        (0x08, NATIVE_SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE),
        (0x0b, NATIVE_SYSTEM_MODULE_INFO_REQUIRED),
        (0x15, NATIVE_SYSTEM_FILE_CACHE_INFO_SIZE),
        (0x21, NATIVE_SYSTEM_EXCEPTION_INFO_SIZE),
        (0x23, 2),     // SystemKernelDebuggerInformation
        (0x37, 0x408), // SystemNumaProcessorMap
        (0x3a, NATIVE_SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE),
        (0x3e, NATIVE_SYSTEM_BASIC_INFO_SIZE),
        (0x40, NATIVE_SYSTEM_EXTENDED_HANDLE_HEADER_SIZE),
        (0x4d, NATIVE_SYSTEM_MODULE_INFO_EX_REQUIRED),
        (0x50, NATIVE_SYSTEM_MEMORY_LIST_INFO_SIZE),
        (0x51, NATIVE_SYSTEM_FILE_CACHE_INFO_SIZE),
        (0x67, NATIVE_SYSTEM_CODE_INTEGRITY_INFO_SIZE),
        (0x73, NATIVE_SYSTEM_ERROR_PORT_TIMEOUTS_SIZE),
        (0x95, NATIVE_SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE),
        (0xa4, NATIVE_SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE),
        (0xc5, 8), // SystemHypervisorSharedPageInformation
    ];
    const BUFFER: u64 = 0x800100;
    const RETURNED: u64 = 0x101100;
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    for &(class, size) in CASES {
        let total = size as usize + 16;
        let sentinel: Vec<_> = (0..total).map(sentinel_byte).collect();
        for length in [size - 1, size, size + 8, size + 16] {
            setup_qsi(&mut emu, class, BUFFER, length, RETURNED);
            assert!(emu.maps.write_bytes(BUFFER, &sentinel));
            assert!(emu.maps.write_dword(RETURNED, u32::MAX));
            syscall64::gateway(&mut emu);
            let case = format!("class={class:#x} length={length}");
            let (status, written) = if length < size {
                (STATUS_INFO_LENGTH_MISMATCH, 0)
            } else {
                (STATUS_SUCCESS, size as usize)
            };
            assert_eq!(emu.regs().rax, status, "{case}");
            assert_eq!(emu.maps.read_dword(RETURNED), Some(size), "{case}");
            let actual = emu.maps.read_bytes(BUFFER, total);
            assert_eq!(&actual[written..], &sentinel[written..], "{case}");
            if matches!(class, 0x15 | 0x51 | 0xa4 | 0xc5) {
                assert!(actual[..written].iter().all(|&b| b == 0), "{case}");
            }
        }
    }
}

#[test]
fn qsi_distinguishes_unsupported_classes_from_unknown_numbers_without_writing_data() {
    const OUTPUT: u64 = 0x800100;
    const RETURNED: u64 = 0x101100;
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    for (class, length, status) in [
        (0x02, 0x138, STATUS_NOT_SUPPORTED),      // Performance
        (0x2b, 0x100, STATUS_INVALID_INFO_CLASS), // Legacy driver
        (0x2c, 0x100, STATUS_NOT_SUPPORTED),      // Current time zone
        (0x5c, 0x100, STATUS_INVALID_INFO_CLASS), // Verifier
        (0x5d, 0x100, STATUS_NOT_SUPPORTED),      // Time zone
        (0xb4, 4, STATUS_INVALID_INFO_CLASS),     // Interrupt steering
        (0xb5, 4, STATUS_NOT_SUPPORTED),          // Processor architectures
        (0xb6, 16, STATUS_NOT_SUPPORTED),         // Memory usage
        (0xc0, 4, STATUS_NOT_SUPPORTED),          // Flush
        (0xdd, 0x100, STATUS_INVALID_INFO_CLASS), // Shadow stack
        (0xfff, 0x40, STATUS_INVALID_INFO_CLASS),
    ] {
        setup_qsi(&mut emu, class, OUTPUT, length, RETURNED);
        let expected: Vec<_> = (0..length as usize).map(sentinel_byte).collect();
        assert!(emu.maps.write_bytes(OUTPUT, &expected));
        assert!(emu.maps.write_dword(RETURNED, u32::MAX));
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, status, "class={class:#x}");
        assert_eq!(emu.maps.read_dword(RETURNED), Some(0), "class={class:#x}");
        assert_eq!(
            emu.maps.read_bytes(OUTPUT, length as usize),
            expected,
            "class={class:#x}"
        );
    }
}

#[test]
fn qsi_class_0xc5_hypervisor_shared_page_rejects_short_buffer() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    // 4 bytes is short of the pointer-sized payload.
    setup_qsi(&mut emu, 0xC5, 0x800100, 0x04, 0x101100);
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_INFO_LENGTH_MISMATCH);
    assert_eq!(emu.maps.read_dword(0x101100).unwrap_or(0), 0x08);
}

/// `LdrInitializeThunk` probes this during init and treats any failure status as
/// fatal, so it must succeed rather than report STATUS_NOT_SUPPORTED.
#[test]
fn qsi_class_0xc5_hypervisor_shared_page_succeeds() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    setup_qsi(&mut emu, 0xC5, 0x800100, 0x08, 0x101100);
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(0x800100).unwrap_or(1), 0);
    assert_eq!(emu.maps.read_dword(0x101100).unwrap_or(0), 0x08);
}

/// Same fatal-on-failure path as 0xC5: NUMA reports a single node.
#[test]
fn qsi_class_0x37_numa_processor_map_succeeds() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    setup_qsi(&mut emu, 0x37, 0x800100, 0x408, 0x101100);
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(0x800108), Some(0b1111));
    assert_eq!(emu.maps.read_dword(0x800100).unwrap_or(1), 0);
    assert_eq!(emu.maps.read_dword(0x101100).unwrap_or(0), 0x408);
}

#[test]
fn qsi_processor_information_writes_amd64_fields() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let ret_len = 0x101100;
    setup_qsi(
        &mut emu,
        0x01,
        0x800100,
        NATIVE_SYSTEM_PROCESSOR_INFO_SIZE,
        ret_len,
    );
    fill_sentinel(
        &mut emu,
        0x800100,
        usize::try_from(NATIVE_SYSTEM_PROCESSOR_INFO_SIZE).expect("test size fits usize"),
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_dword(ret_len).unwrap_or(0),
        NATIVE_SYSTEM_PROCESSOR_INFO_SIZE
    );
    // +0x00 ProcessorArchitecture = PROCESSOR_ARCHITECTURE_AMD64 (0x0009)
    assert_eq!(emu.maps.read_word(0x800100).unwrap_or(0), 0x0009);
    assert_eq!(emu.maps.read_word(0x800106), Some(4)); // MaximumProcessors
    // +0x08 ProcessorFeatureBits = 0
    assert_eq!(emu.maps.read_dword(0x800108).unwrap_or(1), 0);
}

#[test]
fn qsi_time_of_day_uses_the_guest_clock_and_utc_zone() {
    const INFO: u64 = 0x800100;
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let boot = guest_file_time(&emu);
    for elapsed in [0, 1234] {
        emu.tick = elapsed;
        setup_qsi(
            &mut emu,
            3,
            INFO,
            NATIVE_SYSTEM_TIME_OF_DAY_INFO_SIZE,
            0x101100,
        );
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, STATUS_SUCCESS);
        assert_eq!(emu.maps.read_qword(INFO), Some(boot));
        assert_eq!(
            emu.maps.read_qword(INFO + 8),
            Some(boot + elapsed as u64 * 10_000)
        );
        assert_eq!(emu.maps.read_qword(INFO + 16), Some(0));
        assert_eq!(emu.maps.read_dword(INFO + 24), Some(0));
    }
}

#[test]
fn qsi_device_information_writes_native_size() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let ret_len = 0x101100;
    setup_qsi(
        &mut emu,
        0x07,
        0x800100,
        NATIVE_SYSTEM_DEVICE_INFO_SIZE,
        ret_len,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_dword(ret_len).unwrap_or(0),
        NATIVE_SYSTEM_DEVICE_INFO_SIZE
    );
    assert_eq!(emu.maps.read_dword(0x800100).unwrap_or(0), 1);
}

#[test]
fn qsi_recommended_shared_data_alignment_returns_64() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let ret_len = 0x101100;
    setup_qsi(
        &mut emu,
        0x3A,
        0x800100,
        NATIVE_SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE,
        ret_len,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_dword(ret_len).unwrap_or(0),
        NATIVE_SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE
    );
    assert_eq!(emu.maps.read_dword(0x800100).unwrap_or(0), 64);
}

#[test]
fn qsi_code_integrity_information_reports_enabled() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let ret_len = 0x101100;
    setup_qsi(
        &mut emu,
        0x67,
        0x800100,
        NATIVE_SYSTEM_CODE_INTEGRITY_INFO_SIZE,
        ret_len,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_dword(ret_len).unwrap_or(0),
        NATIVE_SYSTEM_CODE_INTEGRITY_INFO_SIZE
    );
    assert_eq!(
        emu.maps.read_dword(0x800100).unwrap_or(0),
        NATIVE_SYSTEM_CODE_INTEGRITY_INFO_SIZE
    );
    assert_eq!(emu.maps.read_dword(0x800104).unwrap_or(0), 0x1);
}

#[test]
fn qsi_processor_performance_uses_guest_time_for_each_logical_processor() {
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    emu.tick = 123;
    setup_qsi(
        &mut emu,
        8,
        0x800100,
        NATIVE_SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE,
        0x101100,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    for cpu in 0..4 {
        let entry = 0x800100 + cpu * 0x30;
        assert_eq!(emu.maps.read_qword(entry), Some(1_230_000)); // Idle
        assert_eq!(emu.maps.read_qword(entry + 8), Some(1_230_000)); // Kernel
        assert_eq!(emu.maps.read_qword(entry + 16), Some(0)); // User
    }
}

// ---------------------------------------------------------------------------
// ModuleInformation / ModuleInformationEx
// ---------------------------------------------------------------------------

#[test]
fn qsi_module_information_uses_the_same_native_record_in_both_classes() {
    const OUTPUT: u64 = 0x800100;
    const MODULE: u64 = OUTPUT + 8;
    const KERNEL: u64 = 0xffff_f800_0000_0000;
    helpers::setup();
    let mut emu = setup_emu64_syscall();
    for (class, size) in [
        (0x0b, NATIVE_SYSTEM_MODULE_INFO_REQUIRED),
        (0x4d, NATIVE_SYSTEM_MODULE_INFO_EX_REQUIRED),
    ] {
        setup_qsi(&mut emu, class, OUTPUT, size, 0x101100);
        fill_sentinel(&mut emu, OUTPUT, size as usize);
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, STATUS_SUCCESS);
        if class == 0x0b {
            assert_eq!(emu.maps.read_dword(OUTPUT), Some(1));
        } else {
            assert_eq!(emu.maps.read_word(OUTPUT), Some(0)); // Last record
            assert_eq!(emu.maps.read_dword(OUTPUT + 0x130), Some(0));
            assert_eq!(emu.maps.read_dword(OUTPUT + 0x134), Some(0));
            assert_eq!(emu.maps.read_qword(OUTPUT + 0x138), Some(KERNEL));
        }
        assert_eq!(emu.maps.read_qword(MODULE + 8), Some(KERNEL));
        assert_eq!(emu.maps.read_qword(MODULE + 16), Some(KERNEL));
        assert_eq!(emu.maps.read_dword(MODULE + 24), Some(0x00a0_0000));
        // Two USHORT indices precede LoadCount and OffsetToFileName.
        assert_eq!(emu.maps.read_dword(MODULE + 32), Some(0));
        assert_eq!(emu.maps.read_word(MODULE + 36), Some(1));
        let offset = emu.maps.read_word(MODULE + 38).unwrap();
        let path = MODULE + 40;
        assert_eq!(
            emu.maps.read_string(path),
            r"\SystemRoot\system32\ntoskrnl.exe"
        );
        assert_eq!(emu.maps.read_string(path + offset as u64), "ntoskrnl.exe");
    }
}

// ---------------------------------------------------------------------------
// Process information / thread state
// ---------------------------------------------------------------------------

const SYSTEM_PROCESS_INFORMATION: u64 = 0x05;
const PROCESS_INFO: u64 = 0x800100;
const PROCESS_INFO_LENGTH: u64 = 0x101100;
const FIRST_THREAD: u64 = PROCESS_INFO + NATIVE_SYSTEM_PROCESS_INFO_PREFIX_SIZE as u64;
const THREAD_COUNT: u64 = 0x04;
const THREAD_STATE: u64 = 0x44;
const WAIT_REASON: u64 = 0x48;

#[test]
fn qsi_process_information_writes_one_thread_by_default() {
    const BASE_PRIORITY: u64 = 0x48;
    const PROCESS_ID: u64 = 0x50;
    const PARENT_PROCESS_ID: u64 = 0x58;
    const HANDLE_COUNT: u64 = 0x60;
    const SESSION_ID: u64 = 0x64;
    const CLIENT_PROCESS_ID: u64 = 0x28;
    const CLIENT_THREAD_ID: u64 = 0x30;
    const RUNNING: u32 = 2;

    helpers::setup();
    let mut emu = setup_emu64_syscall();
    let total = NATIVE_SYSTEM_PROCESS_INFO_PREFIX_SIZE + NATIVE_SYSTEM_THREAD_INFO_SIZE;
    setup_qsi(
        &mut emu,
        SYSTEM_PROCESS_INFORMATION,
        PROCESS_INFO,
        total,
        PROCESS_INFO_LENGTH,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.maps.read_dword(PROCESS_INFO_LENGTH), Some(total));

    let process_id = current_process_id(&emu);
    assert_eq!(emu.maps.read_dword(PROCESS_INFO), Some(0));
    assert_eq!(emu.maps.read_dword(PROCESS_INFO + THREAD_COUNT), Some(1));
    assert_eq!(emu.maps.read_dword(PROCESS_INFO + BASE_PRIORITY), Some(8));
    assert_eq!(
        emu.maps.read_qword(PROCESS_INFO + PROCESS_ID),
        Some(process_id)
    );
    assert_eq!(
        emu.maps.read_qword(PROCESS_INFO + PARENT_PROCESS_ID),
        Some(SYSTEM_PROCESS_ID as u64)
    );
    assert_eq!(emu.maps.read_dword(PROCESS_INFO + HANDLE_COUNT), Some(3));
    assert_eq!(emu.maps.read_dword(PROCESS_INFO + SESSION_ID), Some(1));
    assert_eq!(
        emu.maps.read_qword(FIRST_THREAD + CLIENT_PROCESS_ID),
        Some(process_id)
    );
    assert_eq!(
        emu.maps.read_qword(FIRST_THREAD + CLIENT_THREAD_ID),
        Some(emu.current_thread().id)
    );
    assert_eq!(
        emu.maps.read_dword(FIRST_THREAD + THREAD_STATE),
        Some(RUNNING)
    );
}

#[test]
fn qsi_process_information_enumerates_live_threads() {
    const WAITING: u32 = 5;
    const SUSPENDED: u32 = 5;
    const WR_EXECUTIVE: u32 = 7;
    const DELAY_EXECUTION: u32 = 4;

    helpers::setup();
    let mut emu = setup_emu64_syscall();
    // Append three more threads with distinct scheduler states.
    let mut suspended = ThreadContext::new(0x1001, emu.cfg.arch);
    suspended.suspended = true;
    emu.threads.push(suspended);
    let mut blocked = ThreadContext::new(0x1002, emu.cfg.arch);
    blocked.blocked_on_cs = Some(0xDEAD_BEEF);
    emu.threads.push(blocked);
    let mut sleeping = ThreadContext::new(0x1003, emu.cfg.arch);
    sleeping.wake_tick = emu.tick + 10;
    emu.threads.push(sleeping);

    let thread_count = u32::try_from(emu.threads.len()).expect("test thread count fits u32");
    let total =
        NATIVE_SYSTEM_PROCESS_INFO_PREFIX_SIZE + thread_count * NATIVE_SYSTEM_THREAD_INFO_SIZE;
    setup_qsi(
        &mut emu,
        SYSTEM_PROCESS_INFORMATION,
        PROCESS_INFO,
        total,
        PROCESS_INFO_LENGTH,
    );
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    assert_eq!(emu.maps.read_dword(PROCESS_INFO_LENGTH), Some(total));
    assert_eq!(
        emu.maps.read_dword(PROCESS_INFO + THREAD_COUNT),
        Some(thread_count)
    );

    let mut entry = FIRST_THREAD;
    for reason in [SUSPENDED, WR_EXECUTIVE, DELAY_EXECUTION] {
        entry += NATIVE_SYSTEM_THREAD_INFO_SIZE as u64;
        assert_eq!(emu.maps.read_dword(entry + THREAD_STATE), Some(WAITING));
        assert_eq!(emu.maps.read_dword(entry + WAIT_REASON), Some(reason));
    }
}

#[test]
fn file_section_syscalls_map_content_and_unmap_the_view() {
    for attributes in [SEC_IMAGE, SEC_IMAGE_NO_EXECUTE] {
        check_file_section(attributes);
    }
}

fn check_file_section(attributes: u32) {
    let mut emu = setup_emu64_syscall();
    let image = 0x600000;
    let file = 0x123;
    let header_offset = 0x80;
    let marker_offset = 0x300;
    let marker = 0x0123_4567_89ab_cdef;
    let sp = emu.regs().rsp;
    let handle_ptr = sp + 0x100;
    let base_ptr = handle_ptr + 8;
    let size_ptr = base_ptr + 8;
    emu.maps
        .create_map("fixture.pe", image, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_dword(image + 0x3c, header_offset);
    emu.maps
        .write_dword(image + header_offset as u64 + 0x50, PAGE_SIZE as u32);
    emu.maps.write_qword(image + marker_offset, marker);
    emu.file_handles.insert(file, "fixture.dll".into());
    emu.regs_mut().rax = WIN64_NTCREATESECTION;
    emu.regs_mut().rcx = handle_ptr;
    emu.maps.write_qword(sp + 0x28, PAGE_READONLY as u64);
    emu.maps.write_qword(sp + 0x30, attributes as u64);
    emu.maps.write_qword(sp + 0x38, file);
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    let section = emu.maps.read_qword(handle_ptr).unwrap();
    assert!(emu.file_image_sections.contains_key(&section));
    assert!(!emu.section_handles.contains_key(&section));
    emu.maps.write_qword(base_ptr, 0);
    emu.maps.write_qword(size_ptr, 0);
    emu.regs_mut().rax = WIN64_NTMAPVIEWOFSECTION;
    emu.regs_mut().rcx = section;
    emu.regs_mut().rdx = NT_CURRENT_PROCESS;
    emu.regs_mut().r8 = base_ptr;
    emu.regs_mut().r9 = 0;
    emu.maps.write_qword(sp + 0x28, 0);
    emu.maps.write_qword(sp + 0x30, 0);
    emu.maps.write_qword(sp + 0x38, size_ptr);
    emu.maps.write_qword(sp + 0x40, VIEW_SHARE as u64);
    emu.maps.write_qword(sp + 0x48, 0);
    emu.maps.write_qword(sp + 0x50, PAGE_READONLY as u64);
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_SUCCESS);
    let view = emu.maps.read_qword(base_ptr).unwrap();
    assert_ne!(view, image);
    assert_eq!(emu.maps.read_qword(size_ptr), Some(PAGE_SIZE));
    assert_eq!(emu.maps.read_qword(view + marker_offset), Some(marker));
    if attributes == SEC_IMAGE_NO_EXECUTE {
        assert!(!emu.maps.can_access_range(view, 1, Permission::EXECUTE));
        assert!(!emu.maps.can_access_range(view, 1, Permission::WRITE));
    }
    let name_out = sp + 0x200;
    let returned = sp + 0x180;
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTQUERYVIRTUALMEMORY,
            &[
                NT_CURRENT_PROCESS,
                view + marker_offset,
                MEMORY_INFORMATION_CLASS_MEMORY_MAPPED_FILENAME_INFORMATION,
                name_out,
                256,
                returned
            ]
        ),
        STATUS_SUCCESS
    );
    let name = UnicodeString64::load(name_out, &emu.maps).unwrap();
    assert_eq!(name.buffer, name_out + UnicodeString64::size());
    assert_eq!(
        emu.maps.read_wide_string(name.buffer),
        r"\Device\HarddiskVolume2\Windows\System32\fixture.dll"
    );
    assert_eq!(
        emu.maps.read_qword(returned),
        Some(UnicodeString64::size() + name.maximum_length as u64)
    );
    assert_eq!(
        emu.section_view_dll.get(&view).map(String::as_str),
        Some("fixture.dll")
    );
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTUNMAPVIEWOFSECTION,
            &[NT_CURRENT_PROCESS, view]
        ),
        STATUS_SUCCESS
    );
    assert!(!emu.maps.is_mapped(view));
    assert_eq!(emu.maps.read_qword(image + marker_offset), Some(marker));
}

#[test]
fn file_section_mapping_rejects_invalid_outputs_ranges_and_missing_images() {
    let mut emu = setup_emu64_syscall();
    let image = 0x600000;
    let section = 0x123;
    let header_offset = 0x80;
    let sp = emu.regs().rsp;
    let base_ptr = sp + 0x100;
    let size_ptr = base_ptr + 8;
    emu.maps
        .create_map("fixture.pe", image, PAGE_SIZE, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_dword(image + 0x3c, header_offset);
    emu.maps
        .write_dword(image + header_offset as u64 + 0x50, PAGE_SIZE as u32);
    emu.file_image_sections.insert(
        section,
        FileImageSection {
            name: "fixture.dll".into(),
            no_execute: false,
        },
    );
    for (output, requested_base, requested_size, expected) in [
        (1, 0, 0, STATUS_ACCESS_VIOLATION),
        (base_ptr, image + 1, 0, STATUS_MAPPED_ALIGNMENT),
        (base_ptr, image, 0, STATUS_CONFLICTING_ADDRESSES),
        (base_ptr, 0, u64::MAX, STATUS_NO_MEMORY),
    ] {
        emu.maps.write_qword(base_ptr, requested_base);
        emu.maps.write_qword(size_ptr, requested_size);
        emu.maps.write_qword(sp + 0x38, size_ptr);
        emu.maps.write_qword(sp + 0x50, PAGE_READONLY as u64);
        emu.regs_mut().rax = WIN64_NTMAPVIEWOFSECTION;
        emu.regs_mut().rcx = section;
        emu.regs_mut().rdx = NT_CURRENT_PROCESS;
        emu.regs_mut().r8 = output;
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, expected);
        assert_eq!(emu.maps.read_qword(base_ptr), Some(requested_base));
        assert_eq!(emu.maps.read_qword(size_ptr), Some(requested_size));
    }
    emu.file_image_sections.insert(
        section,
        FileImageSection {
            name: "absent.dll".into(),
            no_execute: false,
        },
    );
    emu.maps.write_qword(base_ptr, 0);
    emu.maps.write_qword(size_ptr, 0);
    emu.regs_mut().rax = WIN64_NTMAPVIEWOFSECTION;
    emu.regs_mut().rcx = section;
    emu.regs_mut().rdx = NT_CURRENT_PROCESS;
    emu.regs_mut().r8 = base_ptr;
    syscall64::gateway(&mut emu);
    assert_eq!(emu.regs().rax, STATUS_INVALID_IMAGE_FORMAT);
    assert_eq!(emu.maps.read_qword(base_ptr), Some(0));
}

#[test]
fn native_object_syscalls_and_windows_apis_share_handles_and_error_contracts() {
    fn syscall(emu: &mut emu::Emu, number: u64, arguments: &[u64]) -> u64 {
        let sp = emu.sp();
        let regs = emu.regs_mut();
        regs.rax = number;
        for (index, value) in arguments.iter().copied().enumerate() {
            match index {
                0 => emu.regs_mut().rcx = value,
                1 => emu.regs_mut().rdx = value,
                2 => emu.regs_mut().r8 = value,
                3 => emu.regs_mut().r9 = value,
                _ => {
                    assert!(emu.maps.write_qword(sp + (index as u64 + 1) * 8, value));
                }
            }
        }
        syscall64::gateway(emu);
        assert_eq!(emu.sp(), sp);
        assert!(!emu.api_policy.stopped());
        emu.regs().rax
    }
    let (mut emu, out) = helpers::prepare_winapi(true);
    emu.set_sp(emu.sp() - 0x100);
    for (number, name) in [
        (WIN64_NTOPENPROCESS, "NtOpenProcess"),
        (WIN64_NTOPENPROCESSTOKEN, "NtOpenProcessToken"),
        (WIN64_NTDUPLICATEOBJECT, "NtDuplicateObject"),
        (WIN64_NTCLOSE, "NtClose"),
    ] {
        emu.syscall_name_by_real.insert(number, name.into());
    }
    let pid = helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
    let attributes = out + 16;
    let client = attributes + 48;
    emu.maps.write_dword(attributes, 48);
    emu.maps.write_qword(client, pid);
    let rights = u64::from(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE);
    assert_eq!(
        syscall(
            &mut emu,
            WIN64_NTOPENPROCESS,
            &[out, rights, attributes, client]
        ),
        STATUS_SUCCESS
    );
    let process = emu.maps.read_qword(out).unwrap();
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetProcessId", &[process]),
        pid
    );
    assert_eq!(
        syscall(
            &mut emu,
            WIN64_NTOPENPROCESSTOKEN,
            &[process, u64::from(TOKEN_QUERY), out]
        ),
        STATUS_SUCCESS
    );
    let token = emu.maps.read_qword(out).unwrap();
    assert_eq!(
        emu.handle_management.process_token_rights(token),
        Some(TOKEN_QUERY)
    );
    let arguments = [
        NT_CURRENT_PROCESS,
        process,
        NT_CURRENT_PROCESS,
        out,
        0,
        0,
        u64::from(DUPLICATE_SAME_ACCESS),
    ];
    assert_eq!(
        syscall(&mut emu, WIN64_NTDUPLICATEOBJECT, &arguments),
        STATUS_SUCCESS
    );
    let copy = emu.maps.read_qword(out).unwrap();
    assert_ne!(copy, process);
    assert_eq!(syscall(&mut emu, WIN64_NTCLOSE, &[process]), STATUS_SUCCESS);
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetProcessId", &[copy]),
        pid
    );
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "ntdll.dll", "ZwClose", &[token]),
        STATUS_SUCCESS
    );
    assert_eq!(
        syscall(&mut emu, WIN64_NTCLOSE, &[token]),
        STATUS_INVALID_HANDLE
    );
    let invalid = 0x7fff0000;
    let mut invalid_dup = arguments;
    invalid_dup[1] = invalid;
    assert_eq!(
        syscall(&mut emu, WIN64_NTDUPLICATEOBJECT, &invalid_dup),
        STATUS_INVALID_HANDLE
    );
    assert_eq!(emu.maps.read_qword(out), Some(0));
    emu.maps.write_qword(out, copy);
    assert_eq!(
        syscall(&mut emu, WIN64_NTOPENPROCESSTOKEN, &[invalid, 0, out]),
        STATUS_INVALID_HANDLE
    );
    assert_eq!(emu.maps.read_qword(out), Some(copy));
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[copy]),
        1
    );
    assert_eq!(
        syscall(&mut emu, WIN64_NTCLOSE, &[copy]),
        STATUS_INVALID_HANDLE
    );
}

#[test]
fn native_handle_calls_respect_x86_guest_pointer_width() {
    let (mut emu, out) = helpers::prepare_winapi(false);
    let current = u64::from(NT_CURRENT_PROCESS as u32);
    let guard = 0x11223344;
    emu.maps.write_dword(out + 4, guard);
    assert_eq!(
        helpers::call_winapi_export(
            &mut emu,
            "ntdll.dll",
            "ZwOpenProcessToken",
            &[current, u64::from(TOKEN_QUERY), out]
        ),
        STATUS_SUCCESS
    );
    let token = u64::from(emu.maps.read_dword(out).unwrap());
    assert_eq!(emu.maps.read_dword(out + 4), Some(guard));
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[token]),
        1
    );
    assert_eq!(
        helpers::call_winapi_export(
            &mut emu,
            "ntdll.dll",
            "NtDuplicateObject",
            &[
                current,
                current,
                current,
                out,
                0,
                0,
                u64::from(DUPLICATE_SAME_ACCESS)
            ]
        ),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_dword(out + 4), Some(guard));
    let copy = u64::from(emu.maps.read_dword(out).unwrap());
    assert_eq!(
        helpers::call_winapi_export(&mut emu, "ntdll.dll", "NtClose", &[copy]),
        STATUS_SUCCESS
    );
}

fn native_test_call(emu: &mut emu::Emu, number: u64, args: &[u64]) -> u64 {
    emu.syscall_name_by_real
        .insert(number, syscall64::what_syscall(number));
    emu.regs_mut().rax = number;
    for (index, value) in args.iter().copied().enumerate() {
        match index {
            0 => emu.regs_mut().rcx = value,
            1 => emu.regs_mut().rdx = value,
            2 => emu.regs_mut().r8 = value,
            3 => emu.regs_mut().r9 = value,
            _ => assert!(
                emu.maps
                    .write_qword(emu.sp() + (index as u64 + 1) * 8, value)
            ),
        }
    }
    syscall64::gateway(emu);
    emu.regs().rax
}

fn native_name(emu: &mut emu::Emu, descriptor: u64, text: &str) {
    let bytes = (text.encode_utf16().count() * 2) as u16;
    emu.maps.write_word(descriptor, bytes);
    emu.maps.write_word(descriptor + 2, bytes + 2);
    emu.maps.write_qword(descriptor + 8, descriptor + 16);
    emu.maps.write_wide_string(descriptor + 16, text);
}

#[test]
fn native_unsupported_services_preserve_outputs_and_follow_the_requested_mode() {
    use crate::winapi::policy::ApiMode;

    let out = 0x101200;
    for mode in [
        ApiMode::Strict,
        ApiMode::SimulateFail,
        ApiMode::SimulateSuccess,
    ] {
        for number in [
            WIN64_NTCREATETHREADEX,
            WIN64_NTSETINFORMATIONPROCESS,
            WIN64_NTSETINFORMATIONTHREAD,
            WIN64_NTWAITFORALERTBYTHREADID,
            WIN64_NTALPCCREATEPORTSECTION,
            WIN64_NTALPCQUERYINFORMATION,
            WIN64_NTOPENKEYTRANSACTED,
            WIN64_NTQUERYMULTIPLEVALUEKEY,
            WIN64_NTQUERYIOCOMPLETION,
            WIN64_NTSUBSCRIBEWNFSTATECHANGE,
        ] {
            let mut emu = setup_emu64_syscall();
            emu.set_api_mode(mode);
            emu.maps.write_qword(out, u64::MAX);
            let status = native_test_call(
                &mut emu,
                number,
                &[out, out, out, out, 8, out, 0, 0, 0, 0, 0],
            );
            assert_eq!(
                emu.api_policy.stopped(),
                mode == ApiMode::Strict,
                "{number:#x}"
            );
            if mode == ApiMode::SimulateFail {
                assert_eq!(status, STATUS_NOT_IMPLEMENTED, "{number:#x}");
            }
            assert_eq!(emu.maps.read_qword(out), Some(u64::MAX), "{number:#x}");
        }
    }
}

#[test]
fn native_knowndll_links_validate_root_access_output_and_lifetime() {
    let mut emu = setup_emu64_syscall();
    let out = 0x101200;
    let object = out + 16;
    let descriptor = object + 48;
    let returned = out + 256;
    emu.maps.write_dword(object, 48);
    emu.maps.write_qword(object + 16, descriptor);
    native_name(&mut emu, descriptor, r"\KnownDlls32");
    let open = |emu: &mut emu::Emu, nr, access| native_test_call(emu, nr, &[out, access, object]);
    assert_eq!(
        open(&mut emu, WIN64_NTOPENDIRECTORYOBJECT, 0),
        STATUS_SUCCESS
    );
    let no_traverse = emu.maps.read_qword(out).unwrap();
    assert_eq!(
        open(&mut emu, WIN64_NTOPENDIRECTORYOBJECT, 2),
        STATUS_SUCCESS
    );
    let directory = emu.maps.read_qword(out).unwrap();
    native_name(&mut emu, descriptor, "KnownDllPath");
    emu.maps.write_qword(object + 8, no_traverse);
    assert_eq!(
        open(&mut emu, WIN64_NTOPENSYMBOLICLINKOBJECT, 1),
        STATUS_ACCESS_DENIED
    );
    emu.maps.write_qword(object + 8, directory);
    assert_eq!(
        open(&mut emu, WIN64_NTOPENSYMBOLICLINKOBJECT, 1),
        STATUS_SUCCESS
    );
    let link = emu.maps.read_qword(out).unwrap();
    let query = |emu: &mut emu::Emu| {
        native_test_call(
            emu,
            WIN64_NTQUERYSYMBOLICLINKOBJECT,
            &[link, descriptor, returned],
        )
    };
    emu.maps.write_word(descriptor + 2, 0);
    assert_eq!(query(&mut emu), STATUS_BUFFER_TOO_SMALL);
    let target = r"C:\Windows\SysWOW64";
    assert_eq!(
        emu.maps.read_dword(returned),
        Some((target.len() * 2) as u32)
    );
    emu.maps.write_word(descriptor + 2, 128);
    emu.maps.write_qword(descriptor + 8, 0x11ffff);
    assert_eq!(query(&mut emu), STATUS_ACCESS_VIOLATION);
    emu.maps.write_qword(descriptor + 8, descriptor + 16);
    assert_eq!(query(&mut emu), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_wide_string(descriptor + 16), target);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[link]),
        STATUS_SUCCESS
    );
    assert_eq!(query(&mut emu), STATUS_INVALID_HANDLE);
}

#[test]
fn native_csr_port_checks_message_capacity_and_service_before_writing() {
    use crate::winapi::policy::ApiMode;

    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::SimulateFail);
    let out = 0x102000;
    let descriptor = out + 16;
    let send = out + 128;
    let receive = out + 256;
    let length = out + 512;
    native_name(&mut emu, descriptor, r"\Sessions\1\Windows\ApiPort");
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTALPCCONNECTPORT,
            &[out, descriptor, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        ),
        STATUS_SUCCESS
    );
    let port = emu.maps.read_qword(out).unwrap();
    let quality = out + 640;
    emu.maps.write_dword(quality, 12);
    let client_view = quality + 16;
    emu.maps.write_dword(client_view, 48);
    emu.maps.write_qword(client_view + 8, u64::MAX);
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTCONNECTPORT,
            &[out, descriptor, quality, client_view, 0, length, 0, 0]
        ),
        STATUS_INVALID_HANDLE
    );
    assert_eq!(emu.maps.read_qword(out), Some(port));
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTCONNECTPORT,
            &[out, descriptor, quality, 0, 0, length, 0, 0]
        ),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_dword(length), Some(512));
    let message = [port, 0x20000, send, 0, receive, length, 0, 0];
    const TOTAL: usize = 0x58;
    emu.maps.write_word(send, (TOTAL - 0x28) as u16);
    emu.maps.write_word(send + 2, TOTAL as u16);
    emu.maps.write_dword(send + 0x34, u32::MAX);
    emu.maps.write_qword(receive, u64::MAX);
    emu.maps.write_qword(length, TOTAL as u64 - 1);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &message),
        STATUS_BUFFER_TOO_SMALL
    );
    assert_eq!(emu.maps.read_qword(receive), Some(u64::MAX));
    assert_eq!(emu.maps.read_qword(length), Some(TOTAL as u64));
    emu.maps.write_byte(receive + TOTAL as u64, 0xa5);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &message),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_word(receive + 4), Some(2));
    assert_eq!(emu.maps.read_dword(receive + 0x34), Some(0));
    assert_eq!(emu.maps.read_byte(receive + TOTAL as u64), Some(0xa5));
    emu.maps.write_dword(send + 0x30, 17);
    emu.maps.write_qword(receive, u64::MAX);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &message),
        STATUS_NOT_IMPLEMENTED
    );
    assert_eq!(emu.maps.read_qword(receive), Some(u64::MAX));
}

#[test]
fn native_nls_and_empty_wnf_data_validate_each_output() {
    let mut emu = setup_emu64_syscall();
    let address = 0x102000;
    let length = address + 8;
    let end = 0x120000;
    let profile = tempfile::tempdir().unwrap();
    fs::write(profile.path().join("C_1252.NLS"), [7; 512]).unwrap();
    emu.cfg.maps_folder = profile.path().to_str().unwrap().into();
    emu.maps.write_qword(address, u64::MAX);
    let nls = |emu: &mut emu::Emu, size| {
        native_test_call(emu, WIN64_NTGETNLSSECTIONPTR, &[11, 1252, 0, address, size])
    };
    assert_eq!(nls(&mut emu, end - 4), STATUS_ACCESS_VIOLATION);
    assert_eq!(emu.maps.read_qword(address), Some(u64::MAX));
    emu.maps.write_qword(length, u64::MAX);
    assert_eq!(nls(&mut emu, length), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(length), Some(PAGE_SIZE));
    assert_eq!(
        emu.maps.read_byte(emu.maps.read_qword(address).unwrap()),
        Some(7)
    );
    let state = address + 32;
    emu.maps.write_qword(state, 0x418a_073a_a3bc_0c75);
    emu.maps.write_qword(address, u64::MAX);
    let wnf = |emu: &mut emu::Emu, size| {
        native_test_call(
            emu,
            WIN64_NTQUERYWNFSTATEDATA,
            &[state, 0, 0, address, 0, size],
        )
    };
    assert_eq!(wnf(&mut emu, end - 2), STATUS_ACCESS_VIOLATION);
    assert_eq!(emu.maps.read_qword(address), Some(u64::MAX));
    assert_eq!(wnf(&mut emu, length), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(address), Some((u32::MAX as u64) << 32));
    assert_eq!(emu.maps.read_dword(length), Some(0));
}

#[test]
fn native_allocation_honors_extended_address_requirements() {
    const BASE: u64 = 0x101200;
    const SIZE: u64 = BASE + 8;
    const PARAMETER: u64 = SIZE + 8;
    const REQUIREMENTS: u64 = PARAMETER + 16;
    const ALIGNMENT: u64 = 2 * ALLOCATION_GRANULARITY;
    const LOW: u64 = 0x1000_0000;
    const HIGH: u64 = LOW + 4 * ALIGNMENT - 1;
    let mut emu = setup_emu64_syscall();
    let args = [
        NT_CURRENT_PROCESS,
        BASE,
        SIZE,
        (MEM_RESERVE | MEM_TOP_DOWN) as u64,
        PAGE_READWRITE as u64,
        PARAMETER,
        1,
    ];
    emu.maps
        .write_qword(PARAMETER, MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS);
    emu.maps.write_qword(PARAMETER + 8, REQUIREMENTS);
    for (low, high, alignment, expected) in [
        (0, 0, 0, STATUS_SUCCESS),
        (LOW, HIGH, ALIGNMENT, STATUS_SUCCESS),
        (LOW, HIGH, PAGE_SIZE, STATUS_INVALID_PARAMETER),
    ] {
        emu.maps.write_qword(BASE, 0);
        emu.maps.write_qword(SIZE, PAGE_SIZE);
        emu.maps.write_qword(REQUIREMENTS, low);
        emu.maps.write_qword(REQUIREMENTS + 8, high);
        emu.maps.write_qword(REQUIREMENTS + 16, alignment);
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTALLOCATEVIRTUALMEMORYEX, &args),
            expected
        );
        let result = emu.maps.read_qword(BASE).unwrap();
        if expected == STATUS_SUCCESS {
            assert_ne!(result, 0);
            assert!(result.is_multiple_of(alignment.max(ALLOCATION_GRANULARITY)));
            if high != 0 {
                assert_eq!(result, (high + 1 - PAGE_SIZE) & !(alignment - 1));
            }
        } else {
            assert_eq!(result, 0);
        }
    }
    emu.maps.write_qword(PARAMETER + 8, u64::MAX);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALLOCATEVIRTUALMEMORYEX, &args),
        STATUS_ACCESS_VIOLATION
    );
}

#[test]
fn wait_packets_queue_once_until_consumed_or_cancelled() {
    const OUTPUT: u64 = 0x101200;
    const FLAG: u64 = OUTPUT + 8;
    const TIMEOUT: u64 = FLAG + 8;
    const KEY: u64 = TIMEOUT + 8;
    const CONTEXT: u64 = KEY + 8;
    const IOSB: u64 = CONTEXT + 8;
    const COUNT: u64 = IOSB + 16;
    const ENTRIES: u64 = COUNT + 8;

    for mut emu in [emu32(), emu64()] {
        emu.maps
            .create_map("outputs", OUTPUT, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let call = |emu: &mut emu::Emu, name, args: &[u64]| {
            helpers::call_winapi_export(emu, "ntdll.dll", name, args)
        };
        let mut create = |name, args: &[u64]| {
            assert_eq!(call(&mut emu, name, args), STATUS_SUCCESS);
            read_pointer(&emu, OUTPUT).unwrap()
        };
        let port = create("NtCreateIoCompletion", &[OUTPUT, 2, 0, 1]);
        let packet = create("NtCreateWaitCompletionPacket", &[OUTPUT, 1, 0]);
        let event = create("NtCreateEvent", &[OUTPUT, SYNCHRONIZE as u64, 0, 0, 0]);
        let associate = |emu: &mut emu::Emu, flag| {
            call(
                emu,
                "NtAssociateWaitCompletionPacket",
                &[packet, port, event, 11, 12, STATUS_INVALID_HANDLE, 13, flag],
            )
        };
        let remove = |emu: &mut emu::Emu, iosb| {
            call(
                emu,
                "NtRemoveIoCompletion",
                &[port, KEY, CONTEXT, iosb, TIMEOUT],
            )
        };
        let cancel = |emu: &mut emu::Emu, remove| {
            call(emu, "NtCancelWaitCompletionPacket", &[packet, remove])
        };
        emu.maps.write_dword(FLAG, u32::MAX);
        assert_eq!(associate(&mut emu, FLAG), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_dword(FLAG), Some(0xffff_ff00));
        assert_eq!(remove(&mut emu, IOSB), STATUS_TIMEOUT);
        assert_eq!(cancel(&mut emu, 0), STATUS_SUCCESS);
        assert_eq!(cancel(&mut emu, 0), STATUS_CANCELLED);
        assert_eq!(associate(&mut emu, 0), STATUS_SUCCESS);
        emu = helpers::roundtrip_snapshot(&emu);
        assert_eq!(call(&mut emu, "NtSetEvent", &[event, 0]), STATUS_SUCCESS);
        assert_eq!(associate(&mut emu, FLAG), STATUS_INVALID_PARAMETER_1);
        assert_eq!(cancel(&mut emu, 0), STATUS_PENDING);
        assert_eq!(remove(&mut emu, 1), STATUS_ACCESS_VIOLATION);
        assert_eq!(remove(&mut emu, IOSB), STATUS_SUCCESS);
        let word = pointer_size(&emu);
        assert_eq!(read_pointer(&emu, KEY), Some(11));
        assert_eq!(read_pointer(&emu, CONTEXT), Some(12));
        assert_eq!(
            emu.maps.read_dword(IOSB),
            Some(STATUS_INVALID_HANDLE as u32)
        );
        assert_eq!(read_pointer(&emu, IOSB + word), Some(13));
        assert_eq!(remove(&mut emu, IOSB), STATUS_TIMEOUT);

        assert_eq!(associate(&mut emu, FLAG), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_dword(FLAG), Some(0xffff_ff01));
        assert_eq!(cancel(&mut emu, 1), STATUS_SUCCESS);
        assert_eq!(associate(&mut emu, 1), STATUS_ACCESS_VIOLATION);
        for key in [20, 30] {
            assert_eq!(
                call(
                    &mut emu,
                    "NtSetIoCompletion",
                    &[port, key, key + 1, 0, key + 2]
                ),
                STATUS_SUCCESS
            );
        }
        emu = helpers::roundtrip_snapshot(&emu);
        assert_eq!(
            call(
                &mut emu,
                "NtRemoveIoCompletionEx",
                &[port, ENTRIES, 2, COUNT, TIMEOUT, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(COUNT), Some(2));
        for (i, value) in [20, 21, 0, 22, 30, 31, 0, 32].into_iter().enumerate() {
            assert_eq!(read_pointer(&emu, ENTRIES + i as u64 * word), Some(value));
        }
        assert_eq!(call(&mut emu, "NtClose", &[packet]), STATUS_SUCCESS);
        assert_eq!(associate(&mut emu, FLAG), STATUS_INVALID_HANDLE);
    }
}

#[test]
fn loader_notification_stubs_initialize_only_their_outputs() {
    const STATE: u64 = 0x101200;
    const OUTPUT: u64 = STATE + 16;
    const EVENT: u64 = OUTPUT + 16;
    let mut emu = setup_emu64_syscall();
    emu.maps.write_qword(STATE, WIN11_ETW_WNF_STATE);
    let subscribe = [STATE, 0, WIN11_ETW_WNF_EVENT_MASK as u64, OUTPUT];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTSUBSCRIBEWNFSTATECHANGE, &subscribe),
        STATUS_SUCCESS
    );
    let id = emu.maps.read_qword(OUTPUT).unwrap();
    assert_ne!(id, 0);
    emu.maps.write_qword(OUTPUT, 0);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTSUBSCRIBEWNFSTATECHANGE, &subscribe),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(OUTPUT), Some(id));
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTCREATEEVENT,
            &[EVENT, SYNCHRONIZE as u64, 0, 0, 0]
        ),
        STATUS_SUCCESS
    );
    let event = emu.maps.read_qword(EVENT).unwrap();
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTSETWNFPROCESSNOTIFICATIONEVENT, &[event]),
        STATUS_SUCCESS
    );
    emu.maps.write_qword(OUTPUT, u64::MAX);
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTTRACECONTROL,
            &[ETW_ADD_NOTIFICATION_EVENT as u64, EVENT, 4, 0, 0, OUTPUT]
        ),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(OUTPUT), Some(0xffff_ffff_0000_0000));
    assert!(!emu.api_policy.stopped());
}

#[test]
fn native_timer2_shares_wait_and_close_semantics() {
    const HANDLE: u64 = 0x101200;
    const TIMEOUT: u64 = HANDLE + 8;
    const TIMER_MODIFY_STATE: u32 = 2;
    const ACCESS: u64 = (SYNCHRONIZE | TIMER_MODIFY_STATE) as u64;
    let mut emu = setup_emu64_syscall();
    for flags in [TIMER2_ATTRIBUTE_NO_WAKE, TIMER2_ATTRIBUTE_NOTIFICATION] {
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTCREATETIMER2,
                &[HANDLE, 0, 0, flags as u64, ACCESS]
            ),
            STATUS_SUCCESS
        );
        let timer = emu.maps.read_qword(HANDLE).unwrap();
        let poll = [timer, 0, TIMEOUT];
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTWAITFORSINGLEOBJECT, &poll),
            STATUS_TIMEOUT
        );
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "SetWaitableTimer",
                &[timer, TIMEOUT, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTWAITFORSINGLEOBJECT, &poll),
            STATUS_SUCCESS
        );
        let next = if flags == TIMER2_ATTRIBUTE_NOTIFICATION {
            STATUS_SUCCESS
        } else {
            STATUS_TIMEOUT
        };
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTWAITFORSINGLEOBJECT, &poll),
            next
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTCLOSE, &[timer]),
            STATUS_SUCCESS
        );
    }
    let previous = emu.maps.read_qword(HANDLE);
    for (id, flags, expected) in [
        (0, 1, STATUS_INVALID_PARAMETER_4),
        (TIMEOUT, 0, STATUS_INVALID_PARAMETER_2),
    ] {
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTCREATETIMER2,
                &[HANDLE, id, 0, flags, ACCESS]
            ),
            expected
        );
        assert_eq!(emu.maps.read_qword(HANDLE), previous);
    }
}

#[test]
fn hot_patch_capability_query_preserves_the_input_and_returns_zero_bytes() {
    const BUFFER: u64 = 0x100200;
    const RETURN_LENGTH: u64 = BUFFER + 32;
    let mut emu = setup_emu64_syscall();
    for (address, length, version, flags, expected) in [
        (BUFFER, 8, 1, 0, STATUS_SUCCESS),
        (BUFFER, 16, 1, 0, STATUS_SUCCESS),
        (BUFFER, 4, 1, 0, STATUS_INFO_LENGTH_MISMATCH),
        (BUFFER, 8, 2, 0, STATUS_INVALID_PARAMETER),
        (BUFFER, 8, 1, 1, STATUS_INVALID_PARAMETER),
        (BUFFER + 1, 8, 1, 0, STATUS_DATATYPE_MISALIGNMENT),
        (0, 8, 1, 0, STATUS_ACCESS_VIOLATION),
    ] {
        emu.maps.write_dword(BUFFER, version);
        emu.maps.write_dword(BUFFER + 4, flags);
        emu.maps.write_qword(RETURN_LENGTH, u64::MAX);
        let status = native_test_call(
            &mut emu,
            WIN64_NTMANAGEHOTPATCH,
            &[
                MANAGE_HOT_PATCH_CHECK_ENABLED as u64,
                address,
                length,
                RETURN_LENGTH,
            ],
        );
        assert_eq!(status, expected);
        assert_eq!(emu.maps.read_dword(BUFFER), Some(version));
        assert_eq!(emu.maps.read_dword(BUFFER + 4), Some(flags));
        assert_eq!(
            emu.maps.read_qword(RETURN_LENGTH),
            Some((u32::MAX as u64) << 32)
        );
    }
    let status = native_test_call(
        &mut emu,
        WIN64_NTMANAGEHOTPATCH,
        &[MANAGE_HOT_PATCH_CHECK_ENABLED as u64, BUFFER, 8, 0],
    );
    assert_eq!(status, STATUS_ACCESS_VIOLATION);

    emu.maps.write_dword(RETURN_LENGTH, u32::MAX);
    native_test_call(
        &mut emu,
        WIN64_NTMANAGEHOTPATCH,
        &[u32::MAX as u64, BUFFER, 8, RETURN_LENGTH],
    );
    assert!(emu.api_policy.stopped());
    assert_eq!(emu.maps.read_dword(RETURN_LENGTH), Some(u32::MAX));
}

#[test]
fn hot_patch_lookup_reports_an_unpatched_image_on_both_windows_abis() {
    const BUFFER: u64 = 0x100000;
    const IMAGE: u64 = 0x400000;
    const RETURN_LENGTH: u64 = BUFFER + 64;
    const CANARY: u32 = 0x11223344;
    for (mut emu, width, size) in [(emu32(), 4, 24), (emu64(), 8, 48)] {
        emu.maps
            .create_map("query", BUFFER, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        emu.maps.register_allocation(Allocation::new(
            IMAGE,
            PAGE_SIZE,
            PAGE_READONLY,
            MemoryKind::Image,
            PageState::committed(PAGE_READONLY, Permission::READ),
        ));
        for export in ["NtManageHotPatch", "ZwManageHotPatch"] {
            for (base, expected) in [
                (IMAGE + 16, STATUS_SUCCESS),
                (BUFFER, STATUS_CONFLICTING_ADDRESSES),
                (0x700000, STATUS_MEMORY_NOT_ALLOCATED),
                (0, STATUS_INVALID_PARAMETER),
            ] {
                emu.maps.write_dword(BUFFER, 1);
                if width == 8 {
                    emu.maps.write_qword(BUFFER + width, NT_CURRENT_PROCESS);
                    emu.maps.write_qword(BUFFER + 2 * width, base);
                } else {
                    emu.maps
                        .write_dword(BUFFER + width, NT_CURRENT_PROCESS as u32);
                    emu.maps.write_dword(BUFFER + 2 * width, base as u32);
                }
                emu.maps.write_dword(BUFFER + 4 * width, CANARY);
                emu.maps.write_dword(BUFFER + 5 * width, CANARY);
                emu.maps.write_dword(BUFFER + size, CANARY);
                emu.maps.write_dword(RETURN_LENGTH, CANARY);
                let status = helpers::call_winapi_export(
                    &mut emu,
                    "ntdll.dll",
                    export,
                    &[
                        MANAGE_HOT_PATCH_QUERY_SINGLE_PATCH as u64,
                        BUFFER,
                        size,
                        RETURN_LENGTH,
                    ],
                );
                assert_eq!(status, expected, "{export} width={width} image={base:#x}");
                let ok = status == STATUS_SUCCESS;
                assert_eq!(
                    emu.maps.read_dword(RETURN_LENGTH),
                    Some(if ok { 48 } else { 0 })
                );
                assert_eq!(
                    emu.maps.read_dword(BUFFER + 4 * width),
                    Some(if ok { 0 } else { CANARY })
                );
                assert_eq!(
                    emu.maps.read_dword(BUFFER + 5 * width),
                    Some(if ok && width == 8 { 0 } else { CANARY })
                );
                assert_eq!(emu.maps.read_dword(BUFFER + size), Some(CANARY));
            }
        }
    }
}

#[test]
fn strict_loader_registers_a_disabled_provider_and_accepts_unregistered_events() {
    const BUFFER: u64 = 0x101200;
    const WRITTEN: u64 = BUFFER + 0x100;
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    let register = [ETW_REGISTER_GUIDS as u64, BUFFER, 160, BUFFER, 160, WRITTEN];
    emu.maps.write_bytes(BUFFER, &[0xaa; 161]);
    emu.maps.write_qword(WRITTEN, u64::MAX);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTTRACECONTROL, &register),
        STATUS_SUCCESS
    );
    let handle = emu.maps.read_qword(BUFFER + 24).unwrap();
    assert_ne!(handle, 0);
    assert_eq!(emu.maps.read_qword(BUFFER + 112), Some(0));
    assert_eq!(emu.maps.read_byte(BUFFER + 160), Some(0xaa));
    assert_eq!(emu.maps.read_qword(WRITTEN), Some(0xffff_ffff_0000_00a0));

    emu.maps.write_qword(BUFFER, handle);
    let traits = [
        ETW_SET_PROVIDER_TRAITS as u64,
        BUFFER,
        24,
        BUFFER,
        120,
        WRITTEN,
    ];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTTRACECONTROL, &traits),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_dword(WRITTEN), Some(120));
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[handle]),
        STATUS_SUCCESS
    );
    emu.maps.write_qword(BUFFER, handle);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTTRACECONTROL, &traits),
        STATUS_INVALID_HANDLE
    );
    for (pointer, status) in [(BUFFER, STATUS_SUCCESS), (0, STATUS_ACCESS_VIOLATION)] {
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTTRACEEVENT,
                &[0, ETW_NT_FLAGS_TRACE_EVENT_NOREG as u64, 120, pointer]
            ),
            status
        );
    }
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTSETINFORMATIONPROCESS,
            &[
                NT_CURRENT_PROCESS,
                PROCESS_SCHEDULER_SHARED_DATA as u64,
                BUFFER,
                8
            ]
        ),
        STATUS_NOT_SUPPORTED
    );
    assert!(!emu.api_policy.stopped());
}

#[test]
fn process_tls_swaps_the_vector_and_index_in_guest_memory() {
    const REQUEST: u64 = 0x101200;
    const OLD: u64 = 0x101400;
    const NEW: u64 = 0x101500;
    const ENTRY_FLAGS: u64 = REQUEST + 16;
    const DATA: u64 = REQUEST + 24;
    const TID: u64 = REQUEST + 32;
    const REPLACE_VECTOR: u32 = 1;
    const REPLACE_INDEX: u32 = 0;
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    let teb = emu.maps.map("teb", 0x1000, Permission::READ_WRITE);
    let slot = teb + TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET;
    let call = |emu: &mut emu::Emu, length| {
        native_test_call(
            emu,
            WIN64_NTSETINFORMATIONPROCESS,
            &[
                NT_CURRENT_PROCESS,
                PROCESS_TLS_INFORMATION as u64,
                REQUEST,
                length,
            ],
        )
    };
    emu.maps.write_qword(slot, OLD);
    emu.maps.write_qword(OLD, OLD + 0x80);
    emu.maps.write_qword(NEW + 8, NEW + 0x80);
    emu.maps.write_dword(REQUEST + 4, REPLACE_VECTOR);
    emu.maps.write_dword(REQUEST + 8, 1);
    emu.maps.write_dword(REQUEST + 12, 1);
    emu.maps.write_qword(DATA, NEW);
    emu.maps.write_qword(REQUEST + 40, u64::MAX);
    assert_eq!(call(&mut emu, 39), STATUS_INFO_LENGTH_MISMATCH);
    assert_eq!(emu.maps.read_qword(slot), Some(OLD));
    assert_eq!(call(&mut emu, 40), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(slot), Some(NEW));
    assert_eq!(emu.maps.read_qword(DATA), Some(OLD));
    assert_eq!(emu.maps.read_dword(ENTRY_FLAGS), Some(2));
    assert_eq!(emu.maps.read_qword(TID), Some(emu.current_thread().id));
    assert_eq!(emu.maps.read_qword(NEW), Some(OLD + 0x80));
    assert_eq!(emu.maps.read_qword(NEW + 8), Some(NEW + 0x80));

    emu.maps.write_dword(REQUEST + 4, REPLACE_INDEX);
    emu.maps.write_dword(ENTRY_FLAGS, 0);
    emu.maps.write_qword(DATA, NEW + 0x90);
    assert_eq!(call(&mut emu, 40), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(DATA), Some(NEW + 0x80));
    assert_eq!(emu.maps.read_qword(NEW + 8), Some(NEW + 0x90));
    assert_eq!(emu.maps.read_qword(REQUEST + 40), Some(u64::MAX));
    emu.maps.write_dword(ENTRY_FLAGS, 0);
    emu.maps.write_dword(REQUEST + 12, u32::MAX);
    assert_eq!(call(&mut emu, 40), STATUS_ACCESS_VIOLATION);
    assert_eq!(emu.maps.read_dword(ENTRY_FLAGS), Some(0));
    assert_eq!(emu.maps.read_qword(NEW), Some(OLD + 0x80));
    assert!(!emu.api_policy.stopped());
}

#[test]
fn startup_token_queries_share_identity_and_preserve_short_outputs() {
    let mut emu = setup_emu64_syscall();
    let output = 0x101200;
    let returned = output + 0x100;
    let token = CURRENT_THREAD_EFFECTIVE_TOKEN as i64 as u64;
    let query = |emu: &mut emu::Emu, class, size| {
        native_test_call(
            emu,
            WIN64_NTQUERYINFORMATIONTOKEN,
            &[token, class, output, size, returned],
        )
    };
    emu.maps.write_qword(output, u64::MAX);
    assert_eq!(
        query(&mut emu, TOKEN_USER as u64, 0),
        STATUS_BUFFER_TOO_SMALL
    );
    assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));
    let required = emu.maps.read_dword(returned).unwrap();
    assert_eq!(
        query(&mut emu, TOKEN_USER as u64, required as u64),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(output), Some(output + 16));
    emu.maps.write_byte(output + 56, 0xa5);
    assert_eq!(query(&mut emu, TOKEN_STATISTICS as u64, 56), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_dword(returned), Some(56));
    assert_eq!(emu.maps.read_dword(output + 24), Some(1));
    assert_eq!(emu.maps.read_byte(output + 56), Some(0xa5));
}

#[test]
fn native_dll_identity_comparison_preserves_loader_entries() {
    let mut emu = setup_emu64_syscall();
    let peb = emu.maps.map("peb", PAGE_SIZE, Permission::READ_WRITE);
    let ldr = peb + 0x300;
    let head = ldr + PebLdrData64::IN_LOAD_ORDER_MODULE_LIST_OFFSET;
    let entry = peb + 0x500;
    emu.maps.write_qword(peb + Peb64::LDR_OFFSET, ldr);
    emu.maps.write_qword(head, entry);
    emu.maps.write_qword(entry, head);
    let saved = emu
        .maps
        .read_bytes(entry, LdrDataTableEntry64::size() as usize)
        .to_vec();
    let dll = emu
        .maps
        .map("example.tools.pe", PAGE_SIZE, Permission::READ);
    let view = emu.maps.map("file_view", PAGE_SIZE, Permission::READ);
    emu.section_view_dll
        .insert(view, "EXAMPLE.TOOLS.DLL".into());
    let unrelated = emu
        .maps
        .map("example.other.pe", PAGE_SIZE, Permission::READ);
    for (address, expected) in [
        (dll + 4, STATUS_SUCCESS),
        (peb, STATUS_NOT_SAME_DEVICE),
        (unrelated, STATUS_NOT_SAME_DEVICE),
        (dll, STATUS_SUCCESS),
    ] {
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTAREMAPPEDFILESTHESAME,
                &[view + 16, address]
            ),
            expected
        );
        assert_eq!(
            emu.maps.read_bytes(entry, saved.len()).as_ref(),
            saved.as_slice()
        );
    }
}

#[test]
fn native_csr_session_maps_static_strings_and_a_separate_writable_client_view() {
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    let peb = emu.maps.map("peb", PAGE_SIZE, Permission::READ_WRITE);
    const SERVER_BASE: u64 = 0x30000000;
    emu.maps.write_dword(peb + Peb64::SESSION_ID_OFFSET, 3);
    emu.maps.write_qword(
        peb + Peb64::READ_ONLY_SHARED_MEMORY_BASE_OFFSET,
        SERVER_BASE,
    );
    emu.maps.write_qword(
        peb + Peb64::READ_ONLY_STATIC_SERVER_DATA_OFFSET,
        SERVER_BASE + Peb64::CSR_STATIC_TABLE_OFFSET,
    );
    init_loader_data(&mut emu).unwrap();

    let out = 0x102000;
    let object = out + 64;
    let name = out + 128;
    let quality = out + 256;
    let client = out + 288;
    let server = out + 352;
    let data = out + 400;
    let length = out + 464;
    let view_base = out + 480;
    let view_size = out + 488;
    emu.maps.write_dword(object, 48);
    emu.maps.write_qword(object + 16, name);
    for (session, status) in [(1, STATUS_OBJECT_NAME_NOT_FOUND), (3, STATUS_SUCCESS)] {
        native_name(
            &mut emu,
            name,
            &format!(r"\Sessions\{session}\Windows\SharedSection"),
        );
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTOPENSECTION,
                &[out, SECTION_MAP_READ as u64, object]
            ),
            status
        );
    }
    let shared = emu.maps.read_qword(out).unwrap();
    let (client_section, _) =
        sections::create(&mut emu, None, PAGE_SIZE, PAGE_READWRITE, String::new()).unwrap();
    native_name(&mut emu, name, r"\Sessions\3\Windows\ApiPort");
    // The Win11 CSR client leaves the QoS Length field zero.
    emu.maps.write_dword(client, 48);
    emu.maps.write_qword(client + 8, client_section);
    emu.maps.write_dword(length, 48);
    emu.maps.write_dword(data + 32, 1);
    let connect = [out, name, quality, client, server, 0, data, length];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCONNECTPORT, &connect),
        STATUS_INVALID_PARAMETER
    );
    assert_eq!(emu.maps.read_qword(client + 32), Some(0));
    assert_eq!(emu.maps.read_qword(out), Some(shared));
    emu.maps.write_dword(server, 24);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCONNECTPORT, &connect),
        STATUS_SUCCESS
    );
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[client_section]),
        STATUS_SUCCESS
    );
    let heap = emu.maps.read_qword(client + 32).unwrap();
    assert!(emu.maps.write_qword(heap, 17));

    let mut map = [
        shared,
        NT_CURRENT_PROCESS,
        view_base,
        0,
        0,
        0,
        view_size,
        1,
        0,
        PAGE_READWRITE as u64,
    ];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTMAPVIEWOFSECTION, &map),
        STATUS_SECTION_PROTECTION
    );
    map[8] = (MEM_TOP_DOWN | SEC_NO_CHANGE) as u64;
    map[9] = PAGE_READONLY as u64;
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTMAPVIEWOFSECTION, &map),
        STATUS_SUCCESS
    );
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[shared]),
        STATUS_SUCCESS
    );
    let local = emu.maps.read_qword(view_base).unwrap();
    let origin = emu.maps.read_qword(data).unwrap();
    assert_eq!(
        local,
        (ALLOC64_MAX - 2 * PAGE_SIZE) & !(ALLOCATION_GRANULARITY - 1)
    );
    assert!(
        emu.maps
            .protect_memory(local, PAGE_SIZE, PAGE_NOACCESS, Permission::NONE)
            .is_err()
    );
    let old = out + 512;
    emu.maps.write_dword(old, u32::MAX);
    assert_eq!(
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "VirtualProtect",
            &[local, PAGE_SIZE, PAGE_NOACCESS as u64, old]
        ),
        0
    );
    assert_eq!(emu.maps.read_dword(old), Some(u32::MAX));
    assert_ne!(local, origin);
    assert_ne!(local, heap);
    assert!(!emu.maps.validate_write_range(local, 1));
    let table = local + (emu.maps.read_qword(data + 8).unwrap() - origin);
    let base_data = local + (emu.maps.read_qword(table + 8).unwrap() - origin);
    for (offset, expected) in [(0, r"C:\Windows"), (16, r"C:\Windows\System32")] {
        let descriptor = UnicodeString64::load(base_data + offset, &emu.maps).unwrap();
        assert_eq!(
            emu.maps
                .read_wide_string(local + (descriptor.buffer - origin)),
            expected
        );
    }
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTUNMAPVIEWOFSECTION,
            &[NT_CURRENT_PROCESS, local]
        ),
        STATUS_SUCCESS
    );
    assert!(!emu.maps.is_mapped(local));
    assert_eq!(emu.maps.read_qword(heap), Some(17));
}

#[test]
fn native_duplicate_console_preserves_access_and_copies_attributes_independently() {
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    let out = 0x102000;
    let source = emu
        .handle_management
        .insert_native_object(NativeObject::ConsoleDevice {
            access: 3,
            attributes: OBJ_INHERIT,
        });
    for (options, requested, expected) in [
        (
            DUPLICATE_SAME_ACCESS | DUPLICATE_SAME_ATTRIBUTES,
            0,
            OBJ_INHERIT,
        ),
        (DUPLICATE_SAME_ACCESS, 0, 0),
        (DUPLICATE_SAME_ACCESS, OBJ_INHERIT, OBJ_INHERIT),
    ] {
        let args = [
            NT_CURRENT_PROCESS,
            source,
            NT_CURRENT_PROCESS,
            out,
            0,
            requested as u64,
            options as u64,
        ];
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTDUPLICATEOBJECT, &args),
            STATUS_SUCCESS
        );
        let copy = emu.maps.read_qword(out).unwrap();
        assert_ne!(source, copy);
        assert_eq!(
            emu.handle_management.native_object(copy),
            Some(NativeObject::ConsoleDevice {
                access: 3,
                attributes: expected
            })
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTCLOSE, &[copy]),
            STATUS_SUCCESS
        );
        assert!(emu.handle_management.is_console_device(source));
    }
}

#[test]
fn native_console_writes_distinguish_stdout_from_stderr() {
    let mut emu = setup_emu64_syscall();
    let peb = emu.maps.map("peb", PAGE_SIZE, Permission::READ_WRITE);
    let params = emu.sp() + 0x200;
    let io = emu.sp() + 0x100;
    let text = io + 0x20;
    emu.maps
        .write_qword(peb + Peb64::PROCESS_PARAMETERS_OFFSET, params);
    for (offset, bytes) in [
        (RtlUserProcessParameters64::STANDARD_OUTPUT_OFFSET, b"out"),
        (RtlUserProcessParameters64::STANDARD_ERROR_OFFSET, b"err"),
    ] {
        let device = emu
            .handle_management
            .insert_native_object(NativeObject::ConsoleDevice {
                access: FILE_WRITE_DATA,
                attributes: 0,
            });
        emu.maps.write_qword(params + offset, device);
        emu.maps.write_bytes(text, bytes);
        let size = bytes.len() as u64;
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTWRITEFILE,
                &[device, 0, 0, 0, io, text, size, 0, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_qword(io + 8), Some(size));
    }
    assert_eq!(emu.emulated_stdout, b"out");
}

#[test]
fn console_host_association_and_device_information_are_visible_to_the_guest() {
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    let out = 0x102000;
    let io = out + 32;
    let set = [NT_CURRENT_PROCESS, PROCESS_CONSOLE_HOST_PROCESS, out, 8];
    emu.maps.write_qword(out, 1);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTSETINFORMATIONPROCESS, &set),
        STATUS_SUCCESS
    );
    emu.maps.write_qword(out, 0);
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTQUERYINFORMATIONPROCESS,
            &[NT_CURRENT_PROCESS, PROCESS_CONSOLE_HOST_PROCESS, out, 8, io]
        ),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(out), Some(1));
    assert_eq!(emu.maps.read_dword(io), Some(8));
    let device = emu
        .handle_management
        .insert_native_object(NativeObject::ConsoleDevice {
            access: 1,
            attributes: 0,
        });
    for (length, status) in [(7, STATUS_INFO_LENGTH_MISMATCH), (8, STATUS_SUCCESS)] {
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTQUERYVOLUMEINFORMATIONFILE,
                &[device, io, out, length, FILE_FS_DEVICE_INFORMATION as u64]
            ),
            status
        );
    }
    assert_eq!(emu.maps.read_dword(out), Some(FILE_DEVICE_CONSOLE));
    assert_eq!(
        emu.maps.read_dword(out + 4),
        Some(FILE_DEVICE_ALLOW_APPCONTAINER_TRAVERSAL)
    );
    assert_eq!(emu.maps.read_qword(io + 8), Some(8));
}

#[test]
fn csr_user_connect_returns_read_only_server_info_only_to_the_ports_capture_buffer() {
    let mut emu = setup_emu64_syscall();
    emu.set_api_mode(ApiMode::Strict);
    const SCRATCH: u64 = 0x102000;
    const MESSAGE_SIZE: u64 = 0x58;
    const USERCONNECT_SIZE: u32 = 0x248;
    let name = SCRATCH + 16;
    let quality = SCRATCH + 192;
    let view = SCRATCH + 224;
    let send = SCRATCH + 288;
    let receive = SCRATCH + 400;
    let length = SCRATCH + 512;
    let (section, _) =
        sections::create(&mut emu, None, PAGE_SIZE, PAGE_READWRITE, String::new()).unwrap();
    native_name(&mut emu, name, r"\Windows\ApiPort");
    emu.maps.write_dword(quality, 12);
    emu.maps.write_dword(view, 48);
    emu.maps.write_qword(view + 8, section);
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTCONNECTPORT,
            &[SCRATCH, name, quality, view, 0, 0, 0, 0]
        ),
        STATUS_SUCCESS
    );
    let port = emu.maps.read_qword(SCRATCH).unwrap();
    let capture = emu.maps.read_qword(view + 32).unwrap();
    let data = capture + 40;
    emu.maps.write_dword(capture, 40 + USERCONNECT_SIZE);
    emu.maps.write_dword(capture + 16, 1);
    emu.maps.write_word(send, (MESSAGE_SIZE - 0x28) as u16);
    emu.maps.write_word(send + 2, MESSAGE_SIZE as u16);
    emu.maps.write_qword(send + 0x28, capture);
    emu.maps.write_dword(send + 0x40, 3);
    emu.maps.write_qword(send + 0x48, data);
    emu.maps.write_dword(send + 0x50, USERCONNECT_SIZE);
    emu.maps.write_qword(length, MESSAGE_SIZE);
    emu.maps.write_qword(data + 8, u64::MAX);
    let args = [port, 0x20000, send, 0, receive, length, 0, 0];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &args),
        STATUS_INVALID_PARAMETER
    );
    assert_eq!(emu.maps.read_qword(data + 8), Some(u64::MAX));
    emu.maps.write_qword(capture + 32, 0x48);
    let (other, _) = sections::map(&mut emu, section, 0, 0, 0, PAGE_READWRITE).unwrap();
    emu.maps.write_qword(send + 0x28, other);
    emu.maps.write_qword(send + 0x48, other + 40);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &args),
        STATUS_INVALID_PARAMETER
    );
    emu.maps.write_qword(send + 0x28, capture);
    emu.maps.write_qword(send + 0x48, SCRATCH);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &args),
        STATUS_INVALID_PARAMETER
    );
    assert_eq!(emu.maps.read_word(receive + 4), Some(0));
    emu.maps.write_qword(send + 0x48, data);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTALPCSENDWAITRECEIVEPORT, &args),
        STATUS_SUCCESS
    );
    let server = emu.maps.read_qword(data + 8).unwrap();
    assert_eq!(emu.maps.read_dword(server), Some(0));
    assert!(!emu.maps.validate_write_range(server, 1));
    assert_eq!(emu.maps.read_word(receive + 4), Some(2));
}

#[test]
fn native_context_restore_requires_a_complete_register_block() {
    for number in [WIN64_NTCONTINUE, WIN64_NTRAISEEXCEPTION] {
        for complete in [false, true] {
            let mut emu = setup_emu64_syscall();
            let record = emu.regs().rsp;
            let address = emu.maps.get_map_by_name("stack").unwrap().get_bottom()
                - Context64::INTEGER_CONTROL_SIZE
                + if complete { 0 } else { 1 };
            assert!(emu.maps.write_dword(record, STATUS_ACCESS_VIOLATION as u32));
            if complete {
                assert!(emu.maps.write_qword(address + Context64::RAX_OFFSET, 41));
                assert!(
                    emu.maps
                        .write_qword(address + Context64::RIP_OFFSET, 0x401000)
                );
                assert!(
                    emu.maps
                        .write_qword(address + Context64::RSP_OFFSET, record + 64)
                );
            }
            let regs = emu.regs_mut();
            regs.rax = number;
            regs.rbx = 99;
            regs.rip = 0x402000;
            regs.rcx = if number == WIN64_NTCONTINUE {
                address
            } else {
                record
            };
            regs.r10 = regs.rcx;
            regs.rdx = address;
            syscall64::gateway(&mut emu);
            let regs = emu.regs();
            if complete {
                assert_eq!((regs.rax, regs.rip, regs.rsp), (41, 0x401000, record + 64));
                assert!(emu.force_reload);
            } else {
                assert_eq!((regs.rbx, regs.rip, regs.rsp), (99, 0x402000, record));
                assert_eq!(regs.rax, STATUS_ACCESS_VIOLATION);
            }
        }
    }
}

#[test]
fn mui_registry_probe_reports_the_size_of_the_guest_language_tables() {
    const DEFAULT_LANGUAGE: u64 = 4;
    const LANGUAGE_TABLE: u64 = 24;
    const NAME_TABLE: u64 = 32;
    const RECORD_COUNT: u64 = 6;
    let mut emu = setup_emu64_syscall();
    let size = emu.sp() + 0x100;
    let data = size + 8;
    let query = |emu: &mut emu::Emu, output| {
        native_test_call(emu, WIN64_NTGETMUIREGISTRYINFO, &[0, size, output])
    };
    assert!(emu.maps.write_dword(size, 0));
    assert_eq!(query(&mut emu, 0), STATUS_SUCCESS);
    let required = emu.maps.read_dword(size).unwrap();
    assert!(required > 0 && required < PAGE_SIZE as u32);
    assert!(emu.maps.write_dword(size, required - 1));
    assert!(emu.maps.write_qword(data, u64::MAX));
    assert_eq!(query(&mut emu, data), STATUS_BUFFER_TOO_SMALL);
    assert_eq!(emu.maps.read_qword(data), Some(u64::MAX));
    assert_eq!(emu.maps.read_dword(size), Some(required));
    assert_eq!(query(&mut emu, u64::MAX - 1), STATUS_ACCESS_VIOLATION);
    assert_eq!(query(&mut emu, data), STATUS_SUCCESS);
    assert_eq!(
        emu.maps.read_dword(data + DEFAULT_LANGUAGE),
        Some(EN_US_LOCALE)
    );
    let locales = emu.maps.read_qword(data + LANGUAGE_TABLE).unwrap();
    let names = emu.maps.read_qword(data + NAME_TABLE).unwrap();
    assert!(locales < names && names < required as u64);
    assert_eq!(emu.maps.read_word(data + locales + RECORD_COUNT), Some(1));
    let offset = emu.maps.read_word(data + names + 8).unwrap() as u64;
    assert_eq!(
        emu.maps.read_wide_string(data + names + offset + 2),
        "en-US"
    );
}

#[test]
fn ksec_resolves_a_user_mode_provider_in_the_caller_buffer() {
    const IOCTL_CONFIG: u64 = 0x0039_0400;
    const RESOLVE: u32 = 0x20000;
    const HEADER: u32 = 0x1a2b_3c4d;
    const FUNCTION: u64 = 48;
    const REQUEST: u64 = 64;
    let mut emu = setup_emu64_syscall();
    let input = emu.sp() + 0x200;
    let output = input + 128;
    let io = output + 512;
    let handle = emu
        .handle_management
        .insert_native_object(NativeObject::KsecDevice {
            access: FILE_READ_DATA | FILE_WRITE_DATA,
            attributes: 0,
        });
    emu.maps.write_dword(input, HEADER);
    emu.maps.write_dword(input + 4, RESOLVE);
    emu.maps.write_qword(input + 8, u64::MAX);
    emu.maps.write_qword(input + 24, FUNCTION);
    emu.maps.write_qword(input + 32, u64::MAX);
    emu.maps.write_dword(input + 40, CRYPT_UM);
    emu.maps.write_dword(input + 44, CRYPT_ALL_PROVIDERS);
    emu.maps.write_wide_string(input + FUNCTION, "SHA256");
    let query = |emu: &mut emu::Emu, size, capacity| {
        native_test_call(
            emu,
            WIN64_NTDEVICEIOCONTROLFILE,
            &[
                handle,
                0,
                0,
                0,
                io,
                IOCTL_CONFIG,
                input,
                size,
                output,
                capacity,
            ],
        )
    };
    assert_eq!(query(&mut emu, REQUEST, 384), STATUS_SUCCESS);
    let used = emu.maps.read_qword(io + 8).unwrap();
    assert!(used <= 384);
    let ptr = |at| output + emu.maps.read_qword(at).unwrap();
    assert_eq!(emu.maps.read_dword(output), Some(1));
    let record = ptr(ptr(output + 8));
    assert_eq!(emu.maps.read_dword(record), Some(BCRYPT_HASH_INTERFACE));
    assert_eq!(emu.maps.read_wide_string(ptr(record + 8)), "SHA256");
    assert_eq!(
        emu.maps.read_wide_string(ptr(record + 16)),
        MS_PRIMITIVE_PROVIDER
    );
    assert_eq!(
        emu.maps.read_wide_string(ptr(ptr(record + 40))),
        "bcryptprimitives.dll"
    );
    assert!(emu.maps.write_qword(output, u64::MAX));
    assert_eq!(query(&mut emu, REQUEST, used - 1), STATUS_BUFFER_TOO_SMALL);
    assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));
    assert_eq!(
        query(&mut emu, FUNCTION + 12, 384),
        STATUS_INVALID_PARAMETER
    );
    emu.maps.write_wide_string(input + FUNCTION, "AES");
    let cipher_request = FUNCTION + 4 * size_of::<u16>() as u64;
    assert_eq!(query(&mut emu, cipher_request, 384), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_dword(record), Some(BCRYPT_CIPHER_INTERFACE));
    assert_eq!(emu.maps.read_dword(record + 24), Some(1));
    let ptr = |at| output + emu.maps.read_qword(at).unwrap();
    let property = ptr(ptr(record + 32));
    assert_eq!(emu.maps.read_wide_string(ptr(property)), "KeyLength");
    assert_eq!(emu.maps.read_dword(ptr(property + 16)), Some(128));
    emu.maps.write_dword(input + 16, BCRYPT_HASH_INTERFACE);
    assert_eq!(query(&mut emu, cipher_request, 384), STATUS_NOT_IMPLEMENTED);
    emu.maps.write_dword(input + 16, 0);
    assert!(emu.maps.write_qword(output, u64::MAX));
    emu.maps.write_qword(input + 24, u64::MAX - 1);
    assert_eq!(query(&mut emu, REQUEST, 384), STATUS_INVALID_PARAMETER);
    assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));
}

#[test]
fn ksec_configuration_notifications_use_the_callers_event() {
    const IOCTL_CONFIG: u64 = 0x0039_0400;
    const HEADER: u32 = 0x1a2b_3c4d;
    const REGISTER: u32 = 0x10500;
    const UNREGISTER: u32 = 0x10501;
    const SIZE: u64 = 104;
    const EVENT_OFFSET: u64 = 96;
    let mut emu = setup_emu64_syscall();
    let request = emu.sp() + 0x200;
    let iosb = request + SIZE;
    let scratch = iosb + 16;
    let handle = emu
        .handle_management
        .insert_native_object(NativeObject::KsecDevice {
            access: SYNCHRONIZE | FILE_READ_DATA | FILE_WRITE_DATA,
            attributes: 0,
        });
    assert_eq!(
        native_test_call(
            &mut emu,
            WIN64_NTCREATEEVENT,
            &[scratch, SYNCHRONIZE as u64, 0, 1, 0]
        ),
        STATUS_SUCCESS
    );
    let event = emu.maps.read_qword(scratch).unwrap();
    assert!(emu.maps.write_bytes(request, &[0; SIZE as usize]));
    assert!(emu.maps.write_dword(request, HEADER));
    assert!(emu.maps.write_qword(iosb + 8, u64::MAX));
    let invoke = |emu: &mut emu::Emu, op, object, size, status| {
        assert!(emu.maps.write_dword(request + 4, op));
        assert!(emu.maps.write_qword(request + EVENT_OFFSET, object));
        native_test_call(
            emu,
            WIN64_NTDEVICEIOCONTROLFILE,
            &[
                handle,
                0,
                0,
                0,
                status,
                IOCTL_CONFIG,
                request,
                size,
                scratch,
                8,
            ],
        )
    };
    assert_eq!(
        invoke(&mut emu, REGISTER, event, SIZE, 0),
        STATUS_ACCESS_VIOLATION
    );
    assert_eq!(
        invoke(&mut emu, REGISTER, event, SIZE - 1, iosb),
        STATUS_INVALID_PARAMETER
    );
    assert_eq!(
        invoke(&mut emu, REGISTER, 0, SIZE, iosb),
        STATUS_INVALID_HANDLE
    );
    assert_eq!(
        invoke(&mut emu, REGISTER, event, SIZE, iosb),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(iosb), Some(STATUS_SUCCESS));
    assert_eq!(emu.maps.read_qword(iosb + 8), Some(0));
    assert_eq!(emu.maps.read_qword(scratch), Some(event));
    assert_eq!(
        invoke(&mut emu, u32::MAX, event, SIZE, iosb),
        STATUS_NOT_IMPLEMENTED
    );
    assert_eq!(
        invoke(&mut emu, UNREGISTER, event, SIZE, iosb),
        STATUS_SUCCESS
    );
    assert_eq!(
        invoke(&mut emu, UNREGISTER, event, SIZE, iosb),
        STATUS_INVALID_PARAMETER
    );
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[event]),
        STATUS_SUCCESS
    );
    assert_eq!(
        invoke(&mut emu, REGISTER, event, SIZE, iosb),
        STATUS_INVALID_HANDLE
    );
}

#[test]
fn cng_random_output_respects_the_caller_buffer_and_completion_record() {
    const IOCTL_KSEC_RNG: u64 = 0x0039_0008;
    const SIZE: u64 = 48;
    let mut emu = setup_emu64_syscall();
    let io = emu.sp() + 0x200;
    let buffer = io + 0x40;
    let handle = emu
        .handle_management
        .insert_native_object(NativeObject::CngDevice {
            access: SYNCHRONIZE | FILE_READ_DATA,
            attributes: 0,
        });
    let invoke = |emu: &mut emu::Emu, io, output, len| {
        native_test_call(
            emu,
            WIN64_NTDEVICEIOCONTROLFILE,
            &[handle, 0, 0, 0, io, IOCTL_KSEC_RNG, 0, 0, output, len],
        )
    };
    assert!(emu.maps.write_bytes(buffer, &[0; SIZE as usize]));
    assert!(emu.maps.write_byte(buffer + SIZE, 0xaa));
    assert_eq!(invoke(&mut emu, 0, buffer, SIZE), STATUS_ACCESS_VIOLATION);
    assert_eq!(emu.maps.read_qword(buffer), Some(0));
    assert_eq!(
        invoke(&mut emu, io, u64::MAX - 1, SIZE),
        STATUS_ACCESS_VIOLATION
    );
    assert_eq!(invoke(&mut emu, io, buffer, SIZE), STATUS_SUCCESS);
    assert_eq!(emu.maps.read_qword(io), Some(STATUS_SUCCESS));
    assert_eq!(emu.maps.read_qword(io + 8), Some(SIZE));
    assert_ne!(
        emu.maps
            .try_read_bytes(buffer, SIZE as usize)
            .unwrap()
            .as_ref(),
        &[0; SIZE as usize]
    );
    assert_eq!(emu.maps.read_byte(buffer + SIZE), Some(0xaa));
}

#[test]
fn native_device_opens_distinguish_cng_and_ksec_from_files_and_console_requests() {
    let mut emu = setup_emu64_syscall();
    let out = emu.sp() + 0x200;
    let iosb = out + 0x10;
    let attributes = out + 0x40;
    let descriptor = out + 0x80;
    emu.maps.write_dword(attributes, 48);
    emu.maps.write_qword(attributes + 16, descriptor);
    emu.maps.write_dword(attributes + 24, OBJ_CASE_INSENSITIVE);
    for (name, access) in [
        (
            r"\Device\KsecDD",
            SYNCHRONIZE | FILE_READ_DATA | FILE_WRITE_DATA,
        ),
        (r"\Device\CNG", SYNCHRONIZE | FILE_READ_DATA),
    ] {
        emu.maps.write_qword(out, 0);
        native_name(&mut emu, descriptor, name);
        let access = access as u64;
        let mut open = [
            out,
            access,
            attributes,
            0,
            0,
            FILE_SYNCHRONOUS_IO_NONALERT as u64,
        ];
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTOPENFILE, &open),
            STATUS_ACCESS_VIOLATION
        );
        assert_eq!(emu.maps.read_qword(out), Some(0));
        open[3] = iosb;
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTOPENFILE, &open),
            STATUS_SUCCESS
        );
        let handle = emu.maps.read_qword(out).unwrap();
        assert_ne!(handle, 0);
        let object = emu.handle_management.native_object(handle);
        assert!(object.is_some());
        assert_eq!(
            matches!(object, Some(NativeObject::KsecDevice { .. })),
            name == r"\Device\KsecDD"
        );
        assert_eq!(emu.maps.read_qword(iosb), Some(STATUS_SUCCESS));
        assert_eq!(emu.maps.read_qword(iosb + 8), Some(FILE_OPENED));
        assert!(!emu.file_handles.contains_key(&handle));
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTDEVICEIOCONTROLFILE,
                &[handle, 0, 0, 0, iosb, 0, 0, 0, 0, 0]
            ),
            STATUS_NOT_IMPLEMENTED
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTCLOSE, &[handle]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.handle_management.native_object(handle), None);
        native_name(&mut emu, descriptor, &format!(r"{name}\unknown"));
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTOPENFILE, &open),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
    }
}

fn native_file_buffers(emu: &mut emu::Emu) -> [u64; 5] {
    let out = emu.sp() + 0x200;
    let iosb = out + 0x10;
    let attributes = out + 0x40;
    let descriptor = out + 0x80;
    let buffer = out + 0x100;
    emu.maps.write_dword(attributes, 48);
    emu.maps.write_qword(attributes + 16, descriptor);
    emu.maps.write_dword(attributes + 24, OBJ_CASE_INSENSITIVE);
    [out, iosb, attributes, descriptor, buffer]
}

fn guest_drive() -> (tempfile::TempDir, emu::Emu) {
    let root = tempfile::tempdir().unwrap();
    let drive = root.path().join("c");
    fs::create_dir(&drive).unwrap();
    fs::write(drive.join("app.exe"), b"guest").unwrap();
    let mut emu = setup_emu64_syscall();
    emu.init_file_system(Some(root.path())).unwrap();
    (root, emu)
}

#[test]
fn native_directory_queries_report_the_drive_and_keep_the_filter_until_restart() {
    let (_root, mut emu) = guest_drive();
    let [out, iosb, attributes, descriptor, buffer] = native_file_buffers(&mut emu);
    native_name(&mut emu, descriptor, r"\??\C:\");
    let traverse = [
        out,
        (SYNCHRONIZE | FILE_TRAVERSE) as u64,
        attributes,
        iosb,
        FILE_SHARE_READ as u64,
        (FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT) as u64,
    ];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTOPENFILE, &traverse),
        STATUS_SUCCESS
    );
    let directory = emu.maps.read_qword(out).unwrap();
    let device_info = [
        directory,
        iosb,
        buffer,
        size_of::<[u32; 2]>() as u64,
        FILE_FS_DEVICE_INFORMATION as u64,
    ];
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTQUERYVOLUMEINFORMATIONFILE, &device_info),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_dword(buffer), Some(FILE_DEVICE_DISK));
    assert_eq!(
        emu.maps.read_dword(buffer + 4),
        Some(FILE_DEVICE_IS_MOUNTED)
    );
    assert_eq!(emu.maps.read_qword(iosb + 8), Some(device_info[3]));
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[directory]),
        STATUS_SUCCESS
    );
    let mut list = traverse;
    list[1] = (FILE_LIST_DIRECTORY | SYNCHRONIZE) as u64;
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTOPENFILE, &list),
        STATUS_SUCCESS
    );
    let handle = emu.maps.read_qword(out).unwrap();
    let mut query = [
        handle,
        0,
        0,
        0,
        iosb,
        buffer,
        256,
        FILE_BOTH_DIRECTORY_INFORMATION as u64,
        SL_RETURN_SINGLE_ENTRY as u64,
        descriptor,
    ];
    native_name(&mut emu, descriptor, "missing");
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTQUERYDIRECTORYFILEEX, &query),
        STATUS_NO_SUCH_FILE
    );
    native_name(&mut emu, descriptor, "*.EXE");
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTQUERYDIRECTORYFILEEX, &query),
        STATUS_NO_MORE_FILES
    );
    query[8] |= SL_RESTART_SCAN as u64;
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTQUERYDIRECTORYFILEEX, &query),
        STATUS_SUCCESS
    );
    const NAME_OFFSET: u64 = 94;
    assert_eq!(emu.maps.read_wide_string(buffer + NAME_OFFSET), "app.exe");

    for (pattern, expected) in [
        ("<.EXE", STATUS_SUCCESS),
        ("<.xupd", STATUS_NO_MORE_FILES),
        ("a>>>\"exe", STATUS_SUCCESS),
        ("a>.exe", STATUS_NO_MORE_FILES),
        ("a<exe", STATUS_SUCCESS),
        ("a<xe", STATUS_NO_MORE_FILES),
    ] {
        native_name(&mut emu, descriptor, pattern);
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTQUERYDIRECTORYFILEEX, &query),
            expected,
            "{pattern}"
        );
        if expected == STATUS_SUCCESS {
            assert_eq!(emu.maps.read_wide_string(buffer + NAME_OFFSET), "app.exe");
        }
    }
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCLOSE, &[handle]),
        STATUS_SUCCESS
    );
}

fn check_native_file_position(emu: &mut emu::Emu, file: u64, iosb: u64, buffer: u64) {
    const SIZE: u64 = size_of::<i64>() as u64;
    let mut args = [file, iosb, buffer, SIZE, FILE_POSITION_INFORMATION as u64];
    assert_eq!(
        native_test_call(emu, WIN64_NTQUERYINFORMATIONFILE, &args),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(iosb + 8), Some(SIZE));
    assert_eq!(emu.maps.read_qword(buffer), Some(5));

    emu.maps.write_qword(buffer, 2);
    assert_eq!(
        native_test_call(emu, WIN64_NTSETINFORMATIONFILE, &args),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.read_qword(iosb + 8), Some(0));
    emu.maps.write_qword(buffer, u64::MAX);
    assert_eq!(
        native_test_call(emu, WIN64_NTSETINFORMATIONFILE, &args),
        STATUS_INVALID_PARAMETER
    );
    args[3] = SIZE - 1;
    for service in [WIN64_NTQUERYINFORMATIONFILE, WIN64_NTSETINFORMATIONFILE] {
        assert_eq!(
            native_test_call(emu, service, &args),
            STATUS_INFO_LENGTH_MISMATCH
        );
        assert_eq!(emu.maps.read_qword(buffer), Some(u64::MAX));
    }
    assert_eq!(
        native_test_call(
            emu,
            WIN64_NTREADFILE,
            &[file, 0, 0, 0, iosb, buffer, 3, 0, 0]
        ),
        STATUS_SUCCESS
    );
    assert_eq!(emu.maps.try_read_bytes(buffer, 3).unwrap().as_ref(), b"est");
}

#[test]
fn native_file_calls_use_guest_paths_instead_of_searching_the_dll_cache_by_basename() {
    let (_root, mut emu) = guest_drive();
    let [out, iosb, attributes, descriptor, buffer] = native_file_buffers(&mut emu);
    let cache = tempfile::tempdir().unwrap();
    fs::write(cache.path().join("other.dll"), b"cache").unwrap();
    emu.cfg.maps_folder = cache.path().to_string_lossy().into();
    const QOS_OFFSET: u64 = offset_of!(ObjectAttributes<u64>, qos) as u64;
    let qos = buffer + 128;
    emu.maps.write_dword(qos, SECURITY_QOS_SIZE as u32);
    emu.maps
        .write_dword(qos + 4, IMPERSONATION_LEVEL_IMPERSONATION);
    emu.maps.write_byte(qos + 8, SECURITY_DYNAMIC_TRACKING);
    emu.maps.write_byte(qos + 9, 1);
    let access = (SYNCHRONIZE | GENERIC_READ) as u64;
    let share = FILE_SHARE_READ as u64;
    let options =
        (FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE | FILE_DISALLOW_EXCLUSIVE) as u64;
    let open = [out, access, attributes, iosb, share, options];
    let create = [
        out,
        access,
        attributes,
        iosb,
        0,
        0,
        share,
        FILE_OPEN as u64,
        options,
        0,
        0,
    ];
    native_name(&mut emu, descriptor, r"\??\C:\app.exe");
    emu.maps.write_qword(attributes + QOS_OFFSET, u64::MAX);
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTCREATEFILE, &create),
        STATUS_ACCESS_VIOLATION
    );
    emu.maps.write_qword(attributes + QOS_OFFSET, qos);
    for (number, args) in [
        (WIN64_NTCREATEFILE, create.as_slice()),
        (WIN64_NTOPENFILE, open.as_slice()),
    ] {
        native_name(&mut emu, descriptor, r"\??\C:\app.exe");
        assert_eq!(native_test_call(&mut emu, number, args), STATUS_SUCCESS);
        let file = emu.maps.read_qword(out).unwrap();
        assert!(emu.handle_management.file_handle(file).is_some());
        assert_eq!(
            native_test_call(
                &mut emu,
                WIN64_NTREADFILE,
                &[file, 0, 0, 0, iosb, buffer, 5, 0, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            emu.maps.try_read_bytes(buffer, 5).unwrap().as_ref(),
            b"guest"
        );
        check_native_file_position(&mut emu, file, iosb, buffer);
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTCLOSE, &[file]),
            STATUS_SUCCESS
        );
        native_name(&mut emu, descriptor, r"\??\C:\other.dll");
        assert_eq!(
            native_test_call(&mut emu, number, args),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTQUERYATTRIBUTESFILE, &[attributes, buffer]),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
        native_name(&mut emu, descriptor, r"\??\C:\Windows\System32\other.dll");
        assert_eq!(native_test_call(&mut emu, number, args), STATUS_SUCCESS);
        let file = emu.maps.read_qword(out).unwrap();
        assert_eq!(
            emu.file_handles.get(&file).map(String::as_str),
            Some("other.dll")
        );
        assert_eq!(
            native_test_call(&mut emu, WIN64_NTCLOSE, &[file]),
            STATUS_SUCCESS
        );
    }

    const TIMESTAMP: u64 = 0x01DA_0000_0000_0000;
    const ATTRIBUTES_OFFSET: u64 = 32;
    const BASIC_INFO_SIZE: u64 = 40;
    native_name(&mut emu, descriptor, r"\??\C:\Windows\System32\other.dll");
    assert!(emu.maps.write_qword(buffer + ATTRIBUTES_OFFSET, u64::MAX));
    assert!(emu.maps.write_byte(buffer + BASIC_INFO_SIZE, u8::MAX));
    assert_eq!(
        native_test_call(&mut emu, WIN64_NTQUERYATTRIBUTESFILE, &[attributes, buffer]),
        STATUS_SUCCESS
    );
    for offset in (0..ATTRIBUTES_OFFSET).step_by(size_of::<u64>()) {
        assert_eq!(emu.maps.read_qword(buffer + offset), Some(TIMESTAMP));
    }
    assert_eq!(
        emu.maps.read_qword(buffer + ATTRIBUTES_OFFSET),
        Some(FILE_ATTRIBUTE_NORMAL as u64)
    );
    assert_eq!(emu.maps.read_byte(buffer + BASIC_INFO_SIZE), Some(u8::MAX));
}

#[test]
fn native_file_calls_reject_incomplete_object_names() {
    for number in [
        WIN64_NTQUERYATTRIBUTESFILE,
        WIN64_NTOPENFILE,
        WIN64_NTCREATEFILE,
    ] {
        let mut emu = setup_emu64_syscall();
        let attributes = emu.maps.get_map_by_name("stack").unwrap().get_bottom() - 8;
        let output = emu.regs().rsp;
        assert!(emu.maps.write_qword(output, u64::MAX));
        let regs = emu.regs_mut();
        regs.rax = number;
        regs.rcx = if number == WIN64_NTQUERYATTRIBUTESFILE {
            attributes
        } else {
            output
        };
        regs.r10 = regs.rcx;
        regs.rdx = output;
        regs.r8 = attributes;
        syscall64::gateway(&mut emu);
        assert_eq!(
            emu.regs().rax,
            STATUS_ACCESS_VIOLATION,
            "service {number:#x}"
        );
        assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));
    }
}

#[test]
fn native_outputs_must_be_fully_writable() {
    for number in [WIN64_NTQUERYSECURITYATTRIBUTESTOKEN, WIN64_NTRAISEHARDERROR] {
        let mut emu = setup_emu64_syscall();
        let rsp = emu.regs().rsp;
        let output = emu.maps.get_map_by_name("stack").unwrap().get_bottom() - 2;
        assert!(emu.maps.write_word(output, 77));
        assert!(emu.maps.write_qword(rsp + 0x28, 16));
        assert!(emu.maps.write_qword(
            rsp + 0x30,
            if number == WIN64_NTRAISEHARDERROR {
                output
            } else {
                0
            }
        ));
        let regs = emu.regs_mut();
        regs.rax = number;
        regs.r9 = if number == WIN64_NTQUERYSECURITYATTRIBUTESTOKEN {
            output
        } else {
            0
        };
        syscall64::gateway(&mut emu);
        assert_eq!(emu.regs().rax, STATUS_ACCESS_VIOLATION);
        assert_eq!(emu.maps.read_word(output), Some(77));
    }
}

#[test]
fn native_queries_stop_on_incomplete_stack_arguments() {
    for number in [
        WIN64_NTQUERYSYSTEMINFORMATIONEX,
        WIN64_NTDEVICEIOCONTROLFILE,
        WIN64_NTQUERYSECURITYATTRIBUTESTOKEN,
        WIN64_NTRAISEHARDERROR,
    ] {
        let mut emu = setup_emu64_syscall();
        let rsp = emu.maps.get_map_by_name("stack").unwrap().get_bottom() - 0x28;
        emu.regs_mut().rsp = rsp;
        emu.regs_mut().rax = number;
        syscall64::gateway(&mut emu);
        assert!(emu.api_policy.stopped(), "syscall {number:#x}");
        assert_eq!((emu.regs().rsp, emu.regs().rax), (rsp, number));
    }
}
