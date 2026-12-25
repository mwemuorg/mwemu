use std::fs;

use goblin::pe::dll_characteristic::IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
use itertools::iproduct;
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;
use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386};
use tempfile::tempdir;

use crate::config::DepPolicy;
use crate::emu::Emu;
use crate::emu::object_handle::{HandleManagement, ServiceObject};
use crate::exception::types::ExceptionType;
use crate::maps::buffers::BufferKind;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE};
use crate::serialization::Serialization;
use crate::serialization::native::NativeSnapshotV5;
use crate::syscall::windows::ntapi::ntapi32;
use crate::syscall::windows::syscall64;
use crate::tests::helpers::{self, call_winapi_export as call, prepare_winapi, roundtrip_snapshot};
use crate::threading::context::ThreadContext;
use crate::winapi::catalog::Kernel32;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::common::{buffers, strings};
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::{
    EXCEPTION_CONTINUE_EXECUTION32, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_EXECUTE_HANDLER,
};
use crate::windows::constants::files::{
    MAX_PATH, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use crate::windows::constants::memory::HEAP_ENABLE_TERMINATION_ON_CORRUPTION;
use crate::windows::constants::process::*;
use crate::windows::constants::security::*;
use crate::windows::constants::syscalls::{
    WIN64_NTQUERYINFORMATIONPROCESS, WIN64_NTQUERYINFORMATIONTHREAD,
};
use crate::windows::constants::system::*;
use crate::windows::peb::{peb32, peb64};
use crate::windows::structures::{
    PebLdrData, PebLdrData64, RtlUserProcessParameters32, RtlUserProcessParameters64, Structure,
    TEB, TEB64, UnicodeString64,
};
use crate::{ApiMode, emu_aarch64, emu64};

const SYSTEM_BASIC_INFORMATION_SIZE_32: u64 = 44;
const SYSTEM_BASIC_INFORMATION_SIZE_64: u64 = 64;

#[test]
fn dll_shutdown_reads_the_loader_boolean_without_its_padding() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let offset = if is64 {
            peb64::init_peb(&mut emu).unwrap();
            PebLdrData64::SHUTDOWN_IN_PROGRESS_OFFSET
        } else {
            peb32::init_peb(&mut emu).unwrap();
            PebLdrData::SHUTDOWN_IN_PROGRESS_OFFSET
        };
        let ldr = emu.maps.get_map_by_name("ldr").unwrap().get_base();
        let query = |emu: &mut Emu| call(emu, "ntdll.dll", "RtlDllShutdownInProgress", &[]);
        assert_eq!(query(&mut emu), 0);
        assert!(emu.maps.write_dword(ldr + offset, 0xcccc_cc01));
        assert_eq!(query(&mut emu), 1);
        assert!(emu.maps.write_byte(ldr + offset, 0));
        assert_eq!(query(&mut emu), 0);
    }
}

#[test]
fn rtl_random_advances_only_the_seed_dword_and_replays_with_the_emulator_seed() {
    for is64 in [false, true] {
        let (mut emu, seed) = prepare_winapi(is64);
        let mut sample = |api| {
            emu.set_seed(7);
            assert!(emu.maps.write_qword(seed, 0xaabb_ccdd_0000_002a));
            let result = call(&mut emu, "ntdll.dll", api, &[seed]);
            assert_eq!(emu.maps.read_qword(seed), Some(0xaabb_ccdd_7fff_fccf));
            result
        };
        assert_eq!(sample("RtlUniform"), 0x7fff_fccf);
        for api in ["RtlRandom", "RtlRandomEx"] {
            let first = sample(api);
            assert!(first < i32::MAX as u64);
            assert_eq!(first, sample(api));
        }
    }
}

#[test]
fn memory_notifications_are_waitable_and_report_the_guest_memory_profile() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let create = "CreateMemoryResourceNotification";
        let query = "QueryMemoryResourceNotification";
        let library = "kernel32.dll";
        assert_eq!(call(&mut emu, library, create, &[2]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        for (condition, signaled, wait) in [
            (LOW_MEMORY_RESOURCE_NOTIFICATION, 0, WAIT_TIMEOUT),
            (HIGH_MEMORY_RESOURCE_NOTIFICATION, 1, WAIT_OBJECT_0),
        ] {
            let handle = call(&mut emu, library, create, &[condition as u64]);
            assert_ne!(handle, 0);
            for _ in 0..2 {
                assert_eq!(
                    call(&mut emu, library, "WaitForSingleObject", &[handle, 0]),
                    wait
                );
            }
            assert!(emu.maps.write_dword(data, u32::MAX));
            assert_eq!(call(&mut emu, library, query, &[handle, data]), 1);
            assert_eq!(emu.maps.read_dword(data), Some(signaled));
            assert_eq!(call(&mut emu, library, "CloseHandle", &[handle]), 1);
            assert_eq!(call(&mut emu, library, query, &[handle, data]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
    }
}

#[test]
fn process_dep_policy_tracks_opt_in_and_permanent_settings() {
    let call = helpers::call_winapi_export;
    let dll = "kernel32.dll";
    let (mut emu, out) = helpers::prepare_winapi(false);
    let query = [NT_CURRENT_PROCESS, out, out + 4];
    assert_eq!(
        call(&mut emu, dll, "GetSystemDEPPolicy", &[]),
        DepPolicy::OptIn as u64
    );
    assert_eq!(call(&mut emu, dll, "GetProcessDEPPolicy", &query), 1);
    assert_eq!(emu.maps.read_dword(out), Some(0));
    assert_eq!(emu.maps.read_dword(out + 4), Some(0));

    for (flags, result, error) in [
        (0, 1, ERROR_ENVVAR_NOT_FOUND),
        (
            PROCESS_DEP_DISABLE_ATL_THUNK_EMULATION,
            0,
            ERROR_INVALID_PARAMETER,
        ),
        (4, 0, ERROR_INVALID_PARAMETER),
        (PROCESS_DEP_ENABLE, 1, ERROR_ENVVAR_NOT_FOUND),
        (0, 0, ERROR_ACCESS_DENIED),
        (PROCESS_DEP_ENABLE, 0, ERROR_ACCESS_DENIED),
    ] {
        emu.set_last_error(ERROR_ENVVAR_NOT_FOUND);
        assert_eq!(
            call(&mut emu, dll, "SetProcessDEPPolicy", &[flags.into()]),
            result
        );
        assert_eq!(emu.get_last_error(), error);
    }
    let mut restored = roundtrip_snapshot(&emu);
    assert_eq!(call(&mut restored, dll, "GetProcessDEPPolicy", &query), 1);
    assert_eq!(restored.maps.read_dword(out), Some(PROCESS_DEP_ENABLE));
    assert_eq!(restored.maps.read_dword(out + 4), Some(1));
}

#[test]
fn system_dep_policy_controls_image_defaults_and_process_overrides() {
    let dll = "kernel32.dll";
    for (policy, nx, enabled, permanent) in [
        (DepPolicy::AlwaysOff, true, false, true),
        (DepPolicy::AlwaysOn, false, true, true),
        (DepPolicy::OptIn, false, false, false),
        (DepPolicy::OptIn, true, true, true),
        (DepPolicy::OptOut, false, true, false),
        (DepPolicy::OptOut, true, true, true),
    ] {
        let (mut emu, data) = prepare_winapi(false);
        emu.cfg.set_dep_policy(policy);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(emu.cfg.dep_policy, policy);
        let mut pe = PE32::parse("policy.exe", helpers::LOADER32).unwrap();
        pe.opt.dll_characteristics &= !IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
        if nx {
            pe.opt.dll_characteristics |= IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
        }
        emu.pe32 = Some(pe);
        let query = [NT_CURRENT_PROCESS, data, data + 4];
        assert_eq!(
            call(&mut emu, dll, "GetSystemDEPPolicy", &[]),
            policy as u64
        );
        assert_eq!(call(&mut emu, dll, "GetProcessDEPPolicy", &query), 1);
        assert_eq!(
            emu.maps.read_dword(data).unwrap() & PROCESS_DEP_ENABLE != 0,
            enabled
        );
        assert_eq!(emu.maps.read_dword(data + 4), Some(permanent as u32));
        let requested = if enabled {
            0
        } else {
            PROCESS_DEP_ENABLE as u64
        };
        let success = call(&mut emu, dll, "SetProcessDEPPolicy", &[requested]);
        assert_eq!(success != 0, !permanent, "{policy:?}, NX={nx}");
        if permanent {
            assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        }
        assert_eq!(call(&mut emu, dll, "GetProcessDEPPolicy", &query), 1);
        let active = emu.maps.read_dword(data).unwrap() & PROCESS_DEP_ENABLE != 0;
        assert_eq!(active, if permanent { enabled } else { !enabled });
    }
}

#[test]
fn process_execute_flags_share_dep_state_with_win32() {
    let (mut emu, data) = helpers::prepare_winapi(false);
    let call = helpers::call_winapi_export;
    let size = size_of::<u32>() as u64;
    let returned = data + size;
    let set = [NT_CURRENT_PROCESS, PROCESS_EXECUTE_FLAGS, data, size];
    let query = [
        NT_CURRENT_PROCESS,
        PROCESS_EXECUTE_FLAGS,
        data,
        size,
        returned,
    ];
    let win32 = [NT_CURRENT_PROCESS, data, returned];
    for (options, expected, permanent) in [
        (MEM_EXECUTE_OPTION_DISABLE, PROCESS_DEP_ENABLE, 0),
        (MEM_EXECUTE_OPTION_ENABLE, 0, 0),
        (
            MEM_EXECUTE_OPTION_DISABLE | MEM_EXECUTE_OPTION_PERMANENT,
            PROCESS_DEP_ENABLE,
            1,
        ),
    ] {
        emu.maps.write_dword(data, options);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtSetInformationProcess", &set),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetProcessDEPPolicy", &win32),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(expected));
        assert_eq!(emu.maps.read_dword(returned), Some(permanent));
        assert_eq!(
            call(&mut emu, "ntdll.dll", "ZwQueryInformationProcess", &query),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(data), Some(options));
        assert_eq!(emu.maps.read_dword(returned), Some(size as u32));
    }
    let mut emu = roundtrip_snapshot(&emu);
    emu.maps.write_dword(data, MEM_EXECUTE_OPTION_ENABLE);
    assert_eq!(
        call(&mut emu, "ntdll.dll", "ZwSetInformationProcess", &set),
        STATUS_ACCESS_DENIED
    );
}

#[test]
fn process_execute_flags_reject_invalid_updates() {
    let call = helpers::call_winapi_export;
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let size = size_of::<u32>() as u64;
        for (flags, handle, buffer, length, status) in [
            (
                0,
                NT_CURRENT_PROCESS,
                data,
                size - 1,
                STATUS_INFO_LENGTH_MISMATCH,
            ),
            (0, NT_CURRENT_PROCESS, 0, size, STATUS_ACCESS_VIOLATION),
            (
                MEM_EXECUTE_OPTION_DISABLE,
                0,
                data,
                size,
                STATUS_INVALID_HANDLE,
            ),
            (0, NT_CURRENT_PROCESS, data, size, STATUS_INVALID_PARAMETER),
            (
                MEM_EXECUTE_OPTION_ENABLE | MEM_EXECUTE_OPTION_DISABLE,
                NT_CURRENT_PROCESS,
                data,
                size,
                STATUS_INVALID_PARAMETER,
            ),
        ] {
            emu.maps.write_dword(data, flags);
            let args = [handle, PROCESS_EXECUTE_FLAGS, buffer, length];
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtSetInformationProcess", &args),
                status
            );
        }
    }
}

#[test]
fn process_dep_policy_checks_image_process_and_outputs() {
    let call = helpers::call_winapi_export;
    let dll = "kernel32.dll";
    let both = PROCESS_DEP_ENABLE | PROCESS_DEP_DISABLE_ATL_THUNK_EMULATION;
    for is64 in [false, true] {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        if !is64 {
            let mut image = PE32::parse("nx.exe", helpers::LOADER32).expect("valid PE fixture");
            image.opt.dll_characteristics |= IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
            emu.pe32 = Some(image);
        }
        assert_eq!(
            call(&mut emu, dll, "SetProcessDEPPolicy", &[both.into()]),
            0
        );
        assert_eq!(
            emu.get_last_error(),
            if is64 {
                ERROR_NOT_SUPPORTED
            } else {
                ERROR_ACCESS_DENIED
            }
        );
        let query = [NT_CURRENT_PROCESS, out, out + 4];
        assert_eq!(call(&mut emu, dll, "GetProcessDEPPolicy", &query), 1);
        assert_eq!(emu.maps.read_dword(out), Some(both));
        assert_eq!(emu.maps.read_dword(out + 4), Some(1));

        let pid = call(&mut emu, dll, "GetCurrentProcessId", &[]);
        let handle = call(
            &mut emu,
            dll,
            "OpenProcess",
            &[PROCESS_QUERY_LIMITED_INFORMATION.into(), 0, pid],
        );
        assert_ne!(handle, 0);
        for (handle, error) in [(handle, ERROR_ACCESS_DENIED), (0, ERROR_INVALID_HANDLE)] {
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    "GetProcessDEPPolicy",
                    &[handle, out, out + 4]
                ),
                0
            );
            assert_eq!(emu.get_last_error(), error);
        }
    }

    let (mut emu, out) = helpers::prepare_winapi(false);
    assert_eq!(
        call(&mut emu, dll, "SetProcessDEPPolicy", &[both.into()]),
        1
    );
    emu.set_hook_on_exception(|_, _, _| false);
    helpers::with_winapi_args(
        &mut emu,
        |emu| helpers::invoke_winapi_export(emu, dll, "GetProcessDEPPolicy"),
        &[NT_CURRENT_PROCESS, out, 0],
    );
    assert_eq!(emu.fault_count, 1);
    assert_eq!(emu.maps.read_dword(out), Some(both));
}

#[test]
fn close_handle_preserves_objects_owned_by_other_subsystems() {
    for wide in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(wide);
        let service = emu
            .handle_management
            .open_service_object(ServiceObject::Manager { access: 0 });
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[service]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert!(emu.handle_management.close_service_object(service));
    }
}

#[test]
fn top_level_filter_shares_registration_and_returns_the_guest_disposition() {
    for is64 in [false, true] {
        let (mut emu, info) = helpers::prepare_winapi(is64);
        let record = info + 0x100;
        let context = info + 0x200;
        let callback = info + 0x1000;
        emu.maps
            .create_map("filter", callback, 0x1000, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        let width = if is64 { 8 } else { 4 };
        assert!(write_pointer(&mut emu, info, record));
        assert!(write_pointer(&mut emu, info + width, context));
        emu.maps.write_dword(record, STATUS_ILLEGAL_INSTRUCTION);

        // The guest increments a counter at ContextRecord+4 and returns the LONG at ContextRecord.
        let body: &[u8] = if is64 {
            &[0x48, 0x8b, 0x49, 8, 0xff, 0x41, 4, 0x8b, 0x01, 0xc3]
        } else {
            &[
                0x8b, 0x4c, 0x24, 4, 0x8b, 0x49, 4, 0xff, 0x41, 4, 0x8b, 0x01, 0xc2, 4, 0,
            ]
        };
        emu.maps.write_bytes(callback, body);
        let filter = "UnhandledExceptionFilter";
        let set = "SetUnhandledExceptionFilter";
        let execute = u64::from(EXCEPTION_EXECUTE_HANDLER);
        assert_eq!(call(&mut emu, "kernelbase.dll", filter, &[info]), execute);
        assert_eq!(call(&mut emu, "kernel32.dll", set, &[callback]), 0);

        let stack = emu.sp();
        emu.threads.push(ThreadContext::new(17, emu.cfg.arch));
        emu.current_thread_id = 1;
        emu.regs_mut().rsp = stack;
        emu.regs_mut().rip = callback + 64;
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(call(&mut emu, "kernelbase.dll", set, &[callback]), callback);
        for (index, (result, expected)) in [
            (
                EXCEPTION_CONTINUE_EXECUTION32,
                EXCEPTION_CONTINUE_EXECUTION32,
            ),
            (EXCEPTION_EXECUTE_HANDLER, EXCEPTION_EXECUTE_HANDLER),
            (EXCEPTION_CONTINUE_SEARCH, EXCEPTION_EXECUTE_HANDLER),
        ]
        .into_iter()
        .enumerate()
        {
            emu.maps.write_dword(context, result);
            assert_eq!(
                call(&mut emu, "kernel32.dll", filter, &[info]),
                u64::from(expected)
            );
            assert_eq!(emu.maps.read_dword(context + 4), Some(index as u32 + 1));
        }

        let peb = callback + 0x1000;
        emu.maps
            .create_map("peb", peb, 0x1000, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_byte(peb + PEB_BEING_DEBUGGED_OFFSET, 1);
        assert_eq!(
            call(&mut emu, "kernelbase.dll", filter, &[info]),
            u64::from(EXCEPTION_CONTINUE_SEARCH)
        );
        assert_eq!(emu.maps.read_dword(context + 4), Some(3));
        assert_eq!(call(&mut emu, "kernelbase.dll", set, &[0]), callback);
        emu.current_thread_id = 0;
        assert_eq!(emu.uef(), 0);
    }
}

#[test]
fn top_level_filter_recovers_the_active_threads_legacy_registration() {
    let (mut emu, first_filter) = helpers::prepare_winapi(false);
    let worker_filter = first_filter + 64;
    emu.set_uef(first_filter);
    emu.threads.push(ThreadContext::new(17, emu.cfg.arch));
    emu.current_thread_id = 1;
    emu.current_thread_mut().windows.top_level_filter = worker_filter;
    let mut legacy = b"MWEMU\0\x05\0".to_vec();
    legacy.extend(bitcode::serialize(&NativeSnapshotV5::from(&emu)).unwrap());
    let mut restored = Serialization::deserialize(&legacy).expect("restore test snapshot");
    assert_eq!(restored.uef(), worker_filter);
    restored.current_thread_id = 0;
    assert_eq!(restored.uef(), worker_filter);
}

#[test]
fn arm64_registers_top_level_filters_but_leaves_dispatch_to_policy() {
    let mut emu = emu_aarch64();
    let first = 0x1_0000_1000;
    let second = first + 64;
    emu.regs_aarch64_mut().x[0] = first;
    helpers::invoke_winapi_export(&mut emu, "ntdll.dll", "RtlSetUnhandledExceptionFilter");
    assert!(!emu.api_stopped());
    assert_eq!(emu.uef(), first);

    let mut emu = roundtrip_snapshot(&emu);
    emu.regs_aarch64_mut().x[0] = second;
    helpers::invoke_winapi_export(&mut emu, "kernelbase.dll", "SetUnhandledExceptionFilter");
    assert!(!emu.api_stopped());
    assert_eq!(emu.regs_aarch64().x[0], first);
    assert_eq!(emu.uef(), second);

    helpers::invoke_winapi_export(&mut emu, "kernel32.dll", "UnhandledExceptionFilter");
    assert!(emu.api_stopped());
}

#[test]
fn output_debug_string_a() {
    helpers::setup();
    let mut emu = emu64();

    let msg_addr = 0x100000u64;
    emu.maps
        .create_map("dbgmsg", msg_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(msg_addr, "Debug message");

    let ret = helpers::call_winapi(&mut emu, Kernel32::OutputDebugStringA, &[msg_addr]);
    assert_eq!(ret, 0);
}

#[test]
fn nt_query_system_information() {
    for (is64, api) in iproduct!(
        [false, true],
        ["NtQuerySystemInformation", "ZwQuerySystemInformation"]
    ) {
        let (mut emu, output) = prepare_winapi(is64);
        let returned = output + 128;
        let size = if is64 {
            SYSTEM_BASIC_INFORMATION_SIZE_64
        } else {
            SYSTEM_BASIC_INFORMATION_SIZE_32
        };
        let pointer = pointer_size(&emu);
        let minimum = output + size - 4 * pointer;
        let system_info = output + 256;
        helpers::call_winapi(&mut emu, Kernel32::GetSystemInfo, &[system_info]);
        let mask = read_pointer(&emu, system_info + 8 + 2 * pointer).unwrap();
        let processors = emu.maps.read_dword(system_info + 8 + 3 * pointer).unwrap();
        assert_eq!(processors, 4);
        assert_eq!(mask, 0b1111);
        for invoke in [helpers::call_winapi_import, helpers::call_winapi_export] {
            emu.maps.memset(output, 0xa5, size as usize + 1);
            let mut args = [SYSTEM_BASIC_INFORMATION, output, size - 1, returned];
            assert_eq!(
                invoke(&mut emu, "ntdll.dll", api, &args),
                STATUS_INFO_LENGTH_MISMATCH
            );
            assert_eq!(emu.maps.read_dword(returned), Some(size as u32));
            assert_eq!(emu.maps.read_byte(output), Some(0xa5));
            args[2] = size;
            assert_eq!(invoke(&mut emu, "ntdll.dll", api, &args), STATUS_SUCCESS);
            assert_eq!(emu.maps.read_dword(returned), Some(size as u32));
            assert_eq!(read_pointer(&emu, minimum), Some(ALLOCATION_GRANULARITY));
            assert_eq!(read_pointer(&emu, minimum + 2 * pointer), Some(mask));
            assert_eq!(
                emu.maps.read_byte(minimum + 3 * pointer),
                Some(processors as u8)
            );
            assert_eq!(emu.maps.read_byte(output + size), Some(0xa5));
        }
    }
}

#[test]
fn current_handles_have_guest_pointer_width_and_preserve_last_error() {
    const LAST_ERROR_MARKER: u64 = 1234;
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for (api, handle) in [
            ("GetCurrentProcess", NT_CURRENT_PROCESS),
            ("GetCurrentThread", NT_CURRENT_THREAD),
        ] {
            emu.set_last_error(LAST_ERROR_MARKER);
            let expected = if is64 { handle } else { handle as u32 as u64 };
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, api, &[]),
                expected
            );
            assert_eq!(emu.get_last_error(), LAST_ERROR_MARKER);
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, "CloseHandle", &[expected]),
                1
            );
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, api, &[]),
                expected
            );
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ProcessQueryEntry {
    Hook(&'static str),
    Syscall,
    Sysenter,
}

const PROCESS_QUERY_ENTRIES: [(bool, ProcessQueryEntry); 6] = [
    (false, ProcessQueryEntry::Hook("NtQueryInformationProcess")),
    (false, ProcessQueryEntry::Hook("ZwQueryInformationProcess")),
    (true, ProcessQueryEntry::Hook("NtQueryInformationProcess")),
    (true, ProcessQueryEntry::Hook("ZwQueryInformationProcess")),
    (true, ProcessQueryEntry::Syscall),
    (false, ProcessQueryEntry::Sysenter),
];

fn process_query(emu: &mut Emu, entry: ProcessQueryEntry, args: [u64; 5]) -> u64 {
    nt_information_query(
        emu,
        entry,
        "NtQueryInformationProcess",
        WIN64_NTQUERYINFORMATIONPROCESS,
        args,
    )
}

fn nt_information_query(
    emu: &mut Emu,
    entry: ProcessQueryEntry,
    service: &str,
    number: u64,
    args: [u64; 5],
) -> u64 {
    let sp = emu.sp();
    match entry {
        ProcessQueryEntry::Hook(name) => {
            return helpers::call_winapi_export(emu, "ntdll.dll", name, &args);
        }
        ProcessQueryEntry::Syscall => {
            emu.regs_mut().rax = number;
            emu.regs_mut().rcx = args[0];
            emu.regs_mut().rdx = args[1];
            emu.regs_mut().r8 = args[2];
            emu.regs_mut().r9 = args[3];
            assert!(emu.maps.write_qword(sp + 0x28, args[4]));
            syscall64::gateway(emu);
        }
        ProcessQueryEntry::Sysenter => {
            const SERVICE: u64 = 0x200;
            emu.syscall_name_by_real.insert(SERVICE, service.into());
            emu.regs_mut().rdx = sp;
            for (index, value) in args.into_iter().enumerate() {
                assert!(
                    emu.maps
                        .write_dword(sp + 8 + index as u64 * 4, value as u32)
                );
            }
            ntapi32::gateway(SERVICE, sp, emu);
        }
    }
    assert_eq!(emu.sp(), sp);
    assert!(!emu.api_policy.stopped());
    emu.regs().rax
}

#[test]
fn process_queries_share_layouts_and_preserve_output_boundaries() {
    const MARKER: u8 = 0xcc;
    const LAST_ERROR: u64 = 0x1234;
    for (is64, entry) in PROCESS_QUERY_ENTRIES {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let width = if is64 { 8 } else { 4 };
        let basic_size = if is64 { 48 } else { 24 };
        let extended_size = if is64 { 64 } else { 32 };
        let output = data + 0x100;
        let returned = data + 0x200;
        let peb = data + 0x1000;
        emu.maps
            .create_map("peb", peb, 0x1000, Permission::READ_WRITE)
            .unwrap();
        let pid = helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        for (class, size, expected_status) in [
            (
                PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION,
                basic_size,
                STATUS_SUCCESS,
            ),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION,
                extended_size,
                STATUS_SUCCESS,
            ),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_PORT,
                width,
                STATUS_SUCCESS,
            ),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_WOW64_INFORMATION,
                width,
                STATUS_SUCCESS,
            ),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_BREAK_ON_TERMINATION,
                4,
                STATUS_SUCCESS,
            ),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_FLAGS,
                4,
                STATUS_SUCCESS,
            ),
            (PROCESS_INFORMATION_CLASS_PROCESS_COOKIE, 4, STATUS_SUCCESS),
            (
                PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_OBJECT_HANDLE,
                width,
                STATUS_PORT_NOT_SET,
            ),
        ] {
            assert!(emu.maps.write_bytes(output - 1, &[MARKER; 80]));
            assert!(emu.maps.write_bytes(returned, &[MARKER; 8]));
            emu.set_last_error(LAST_ERROR);
            assert_eq!(
                process_query(
                    &mut emu,
                    entry,
                    [NT_CURRENT_PROCESS, class, output, size, returned]
                ),
                expected_status,
                "{entry:?}, class={class}, size={size}"
            );
            assert_eq!(emu.maps.read_dword(returned), Some(size as u32));
            assert_eq!(
                emu.maps.read_dword(returned + 4),
                Some(u32::from_le_bytes([MARKER; 4]))
            );
            assert_eq!(emu.maps.read_byte(output - 1), Some(MARKER));
            assert_eq!(emu.maps.read_byte(output + size), Some(MARKER));
            assert_eq!(emu.get_last_error(), LAST_ERROR);
            if class == PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION {
                let basic = output + if size == extended_size { width } else { 0 };
                assert_eq!(emu.maps.read_dword(basic), Some(STATUS_PENDING as u32));
                assert_eq!(read_pointer(&emu, basic + width), Some(peb));
                assert_eq!(read_pointer(&emu, basic + 4 * width), Some(pid));
                assert_eq!(
                    read_pointer(&emu, basic + 5 * width),
                    Some(SYSTEM_PROCESS_ID as u64)
                );
            } else if class == PROCESS_INFORMATION_CLASS_PROCESS_DEBUG_FLAGS {
                assert_eq!(emu.maps.read_dword(output), Some(1));
            } else if class != PROCESS_INFORMATION_CLASS_PROCESS_COOKIE {
                assert!(
                    emu.maps
                        .read_bytes(output, size as usize)
                        .iter()
                        .all(|b| *b == 0)
                );
            }
        }
    }
}

#[test]
fn process_query_errors_preserve_outputs_and_check_complete_ranges() {
    const MARKER: u8 = 0xcc;
    for (is64, entry) in PROCESS_QUERY_ENTRIES {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let size = if is64 { 48 } else { 24 };
        let output = data + 0x100;
        let returned = data + 0x200;
        let basic = PROCESS_INFORMATION_CLASS_PROCESS_BASIC_INFORMATION;
        for (handle, class, buffer, length, return_length, status) in [
            (
                NT_CURRENT_PROCESS,
                basic,
                output,
                size - 1,
                returned,
                STATUS_INFO_LENGTH_MISMATCH,
            ),
            (
                NT_CURRENT_PROCESS,
                basic,
                output,
                size + 1,
                returned,
                STATUS_INFO_LENGTH_MISMATCH,
            ),
            (0, basic, output, size, returned, STATUS_INVALID_HANDLE),
            (
                NT_CURRENT_THREAD,
                basic,
                output,
                size,
                returned,
                STATUS_INVALID_HANDLE,
            ),
            (
                NT_CURRENT_PROCESS,
                basic,
                0,
                size,
                returned,
                STATUS_ACCESS_VIOLATION,
            ),
            (
                NT_CURRENT_PROCESS,
                basic,
                output,
                size,
                1,
                STATUS_ACCESS_VIOLATION,
            ),
            (
                NT_CURRENT_PROCESS,
                u32::MAX as u64,
                output,
                size,
                returned,
                STATUS_NOT_IMPLEMENTED,
            ),
        ] {
            assert!(emu.maps.write_bytes(output, &[MARKER; 80]));
            assert!(emu.maps.write_bytes(returned, &[MARKER; 8]));
            assert_eq!(
                process_query(
                    &mut emu,
                    entry,
                    [handle, class, buffer, length, return_length]
                ),
                status,
                "{entry:?}, class={class}, length={length}"
            );
            assert_eq!(emu.maps.read_bytes(output, 80).as_ref(), &[MARKER; 80]);
            assert_eq!(emu.maps.read_bytes(returned, 8).as_ref(), &[MARKER; 8]);
        }
        let hole = data + 0x2000;
        emu.maps
            .create_map("short_query_output", hole, size - 1, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(
            process_query(
                &mut emu,
                entry,
                [NT_CURRENT_PROCESS, basic, hole, size, returned]
            ),
            STATUS_ACCESS_VIOLATION
        );
        assert_eq!(
            emu.maps.read_bytes(hole, size as usize - 1).as_ref(),
            vec![0; size as usize - 1]
        );
    }
}

#[test]
fn toolhelp_lists_share_native_layouts_and_snapshot_cursors() {
    const IMAGE_BASE: u64 = 0x0040_0000;
    const IMAGE_SIZE: u64 = 0x2000;
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        emu.base = IMAGE_BASE;
        emu.cfg.exe_name = "snapshot.exe".to_owned();
        emu.maps
            .create_map(
                "snapshot.exe",
                IMAGE_BASE,
                IMAGE_SIZE,
                Permission::READ_EXECUTE,
            )
            .unwrap();
        let pid = helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        let cases = [
            (
                "Process32First",
                "Process32Next",
                TH32CS_SNAPPROCESS,
                if is64 { 304 } else { 296 },
                false,
            ),
            (
                "Process32FirstW",
                "Process32NextW",
                TH32CS_SNAPPROCESS,
                if is64 { 568 } else { 556 },
                true,
            ),
            (
                "Module32First",
                "Module32Next",
                TH32CS_SNAPMODULE,
                if is64 { 568 } else { 548 },
                false,
            ),
            (
                "Module32FirstW",
                "Module32NextW",
                TH32CS_SNAPMODULE,
                if is64 { 1080 } else { 1064 },
                true,
            ),
            (
                "Thread32First",
                "Thread32Next",
                TH32CS_SNAPTHREAD,
                28,
                false,
            ),
        ];
        for (first, next, flags, size, wide) in cases {
            let handle = helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "CreateToolhelp32Snapshot",
                &[flags as u64, 0],
            );
            assert!(emu.maps.write_bytes(output, &vec![0xcc; size + 16]));
            assert!(emu.maps.write_dword(output, size as u32));
            emu.set_last_error(ERROR_ACCESS_DENIED);
            // Next on a new snapshot starts at its first entry; First rewinds it.
            for api in [next, first] {
                assert_eq!(
                    helpers::call_winapi_export(&mut emu, "kernel32.dll", api, &[handle, output]),
                    1,
                    "{api} is64={is64}"
                );
                assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
                assert_eq!(emu.maps.read_dword(output), Some(size as u32));
            }
            let mut count = 1;
            match flags {
                TH32CS_SNAPPROCESS => {
                    assert_eq!(emu.maps.read_dword(output + 8), Some(SYSTEM_PROCESS_ID));
                    assert_eq!(
                        helpers::call_winapi_export(
                            &mut emu,
                            "kernel32.dll",
                            next,
                            &[handle, output]
                        ),
                        1
                    );
                    count += 1;
                    assert_eq!(emu.maps.read_dword(output + 8), Some(pid as u32));
                    let parent_offset = if is64 { 32 } else { 24 };
                    assert_eq!(
                        emu.maps.read_dword(output + parent_offset),
                        Some(SYSTEM_PROCESS_ID)
                    );
                    let name = output + if is64 { 44 } else { 36 };
                    let actual = if wide {
                        emu.maps.read_wide_string(name)
                    } else {
                        emu.maps.read_string(name)
                    };
                    assert_eq!(actual, "snapshot.exe");
                }
                TH32CS_SNAPMODULE => {
                    assert_eq!(emu.maps.read_dword(output + 8), Some(pid as u32));
                    assert_eq!(
                        read_pointer(&emu, output + if is64 { 24 } else { 20 }),
                        Some(IMAGE_BASE)
                    );
                    assert_eq!(
                        emu.maps.read_dword(output + if is64 { 32 } else { 24 }),
                        Some(IMAGE_SIZE as u32)
                    );
                    assert_eq!(
                        read_pointer(&emu, output + if is64 { 40 } else { 28 }),
                        Some(IMAGE_BASE)
                    );
                    let name = output + if is64 { 48 } else { 32 };
                    let actual = if wide {
                        emu.maps.read_wide_string(name)
                    } else {
                        emu.maps.read_string(name)
                    };
                    assert_eq!(actual, "snapshot.exe");
                }
                TH32CS_SNAPTHREAD => {
                    assert_eq!(
                        emu.maps.read_dword(output + 8),
                        Some(emu.current_thread().id as u32)
                    );
                    assert_eq!(emu.maps.read_dword(output + 12), Some(pid as u32));
                }
                _ => unreachable!(),
            }
            assert_eq!(
                emu.maps.read_bytes(output + size as u64, 16).as_ref(),
                [0xcc; 16]
            );
            while helpers::call_winapi_export(&mut emu, "kernel32.dll", next, &[handle, output])
                != 0
            {
                count += 1;
                assert!(count <= 3, "{next} must terminate");
            }
            assert_eq!(emu.get_last_error(), ERROR_NO_MORE_FILES);
            assert_eq!(count, if flags == TH32CS_SNAPTHREAD { 1 } else { 2 });
            let exhausted = emu.maps.read_bytes(output, size + 16).to_vec();
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "kernel32.dll", next, &[handle, output]),
                0
            );
            assert_eq!(emu.maps.read_bytes(output, size + 16).as_ref(), exhausted);
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[handle]),
                1
            );
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "kernel32.dll", first, &[handle, output]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
    }
}

#[test]
fn toolhelp_validates_buffers_flags_and_serializes_independent_cursors() {
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        let size = if is64 { 568 } else { 556 };
        let flags = TH32CS_SNAPPROCESS | TH32CS_SNAPTHREAD;
        let snapshot = helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "CreateToolhelp32Snapshot",
            &[flags as u64, 0],
        );
        for supplied_size in [0, size - 1, size + 1] {
            assert!(emu.maps.write_bytes(output, &vec![0xcc; size + 16]));
            assert!(emu.maps.write_dword(output, supplied_size as u32));
            let before = emu.maps.read_bytes(output, size + 16).to_vec();
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    "kernel32.dll",
                    "Process32FirstW",
                    &[snapshot, output]
                ),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
            assert_eq!(emu.maps.read_bytes(output, size + 16).as_ref(), before);
        }
        let short = output + 0x1000 - 4;
        assert!(emu.maps.write_dword(short, size as u32));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Process32NextW",
                &[snapshot, short]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.maps.read_dword(short), Some(size as u32));
        assert!(emu.maps.write_dword(output, size as u32));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Process32NextW",
                &[snapshot, output]
            ),
            1
        );
        let saved = Serialization::serialize(&emu).expect("serialize test snapshot");
        emu = Serialization::deserialize(&saved).expect("restore test snapshot");
        assert_eq!(emu.maps.read_dword(output + 8), Some(SYSTEM_PROCESS_ID));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Process32NextW",
                &[snapshot, output]
            ),
            1
        );
        assert_ne!(emu.maps.read_dword(output + 8), Some(SYSTEM_PROCESS_ID));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Process32NextW",
                &[snapshot, output]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NO_MORE_FILES);
        assert!(emu.maps.write_dword(output, 28));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Thread32Next",
                &[snapshot, output]
            ),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "Module32FirstW",
                &[snapshot, output]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NO_MORE_FILES);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[snapshot]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "CloseHandle", &[snapshot]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        for (flags, error) in [
            (0, ERROR_INVALID_PARAMETER),
            (TH32CS_SNAPHEAPLIST, ERROR_CALL_NOT_IMPLEMENTED),
        ] {
            let result = helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "CreateToolhelp32Snapshot",
                &[flags as u64, 0],
            );
            assert_eq!(
                result,
                if is64 {
                    INVALID_HANDLE_VALUE_64
                } else {
                    INVALID_HANDLE_VALUE_32
                }
            );
            assert_eq!(emu.get_last_error(), error);
        }
    }
}

#[test]
fn environment_variables_share_routes_widths_and_owned_state() {
    for (is64, library, wide) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let name = data;
        let value = data + 0x100;
        let output = data + 0x200;
        let suffix = if wide { "W" } else { "A" };
        let set = format!("SetEnvironmentVariable{suffix}");
        let get = format!("GetEnvironmentVariable{suffix}");
        strings::write_string(&mut emu, name, "MWEMU_ENVIRONMENT", wide);
        strings::write_string(&mut emu, value, "value", wide);
        emu.set_last_error(0x1234);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, &set, &[name, value]),
            1
        );
        strings::write_string(&mut emu, name, "mwemu_environment", wide);
        for capacity in [0, 1, 5, 6] {
            assert!(emu.maps.fill_range(output, 0xcc, 32));
            let result =
                helpers::call_winapi_export(&mut emu, library, &get, &[name, output, capacity]);
            assert_eq!(result, if capacity < 6 { 6 } else { 5 });
            let bytes = if capacity < 6 {
                0
            } else if wide {
                12
            } else {
                6
            };
            assert_eq!(emu.maps.read_byte(output + bytes), Some(0xcc));
            if capacity == 6 {
                assert_eq!(strings::read_text(&emu, output, wide), "value");
            }
            assert_eq!(emu.get_last_error(), 0x1234);
        }
        let (mut independent, other) = helpers::prepare_winapi(is64);
        strings::write_string(&mut independent, other, "MWEMU_ENVIRONMENT", wide);
        assert_eq!(
            helpers::call_winapi_export(&mut independent, library, &get, &[other, 0, 0]),
            0
        );
        assert_eq!(independent.get_last_error(), ERROR_ENVVAR_NOT_FOUND);
        emu = roundtrip_snapshot(&emu);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, &get, &[name, 0, 0]),
            6
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, &set, &[name, 0]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, &get, &[name, 0, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ENVVAR_NOT_FOUND);
    }
}

#[test]
fn environment_blocks_encoding_expansion_and_release_share_one_model() {
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let env_slot = if is64 {
            peb64::init_arguments(&mut emu).unwrap()
                + RtlUserProcessParameters64::ENVIRONMENT_OFFSET
        } else {
            peb32::init_arguments(&mut emu).unwrap()
                + RtlUserProcessParameters32::ENVIRONMENT_OFFSET
        };
        let read_environment = |emu: &Emu| {
            if is64 {
                emu.maps.read_qword(env_slot)
            } else {
                emu.maps.read_dword(env_slot).map(u64::from)
            }
        };
        let original = read_environment(&emu).unwrap();
        assert!(!emu.maps.read_wide_string(original).is_empty());
        let output = data + 0x200;
        emu.maps.write_wide_string(data, "NAME=café €\0EMPTY=\0\0");
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SetEnvironmentStringsW", &[data]),
            1
        );
        let process_block = read_environment(&emu).unwrap();
        let expected: Vec<u8> = "NAME=café €\0EMPTY=\0\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            emu.maps
                .try_read_bytes(process_block, expected.len())
                .as_deref(),
            Some(expected.as_slice())
        );
        assert!(emu.maps.write_bytes(data, b"name\0"));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "GetEnvironmentVariableA",
                &[data, output, 7]
            ),
            6
        );
        assert_eq!(emu.maps.read_bytes(output, 7).as_ref(), b"caf\xe9 \x80\0");
        for api in [
            "GetEnvironmentStrings",
            "GetEnvironmentStringsA",
            "GetEnvironmentStringsW",
        ] {
            let block = helpers::call_winapi_export(&mut emu, library, api, &[]);
            assert_ne!(block, 0);
            let wide = api.ends_with('W');
            if wide {
                assert_eq!(emu.maps.read_wide_string(block), "NAME=café €");
            } else {
                assert_eq!(
                    emu.maps.read_bytes(block, 12).as_ref(),
                    b"NAME=caf\xe9 \x80\0"
                );
            }
            let free = if wide {
                "FreeEnvironmentStringsW"
            } else {
                "FreeEnvironmentStringsA"
            };
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, free, &[data]),
                0
            );
            assert!(emu.maps.is_mapped(data));
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, free, &[block]),
                1
            );
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, free, &[block]),
                0
            );
        }
        emu.maps.write_wide_string(data, "%nAmE%/%UNKNOWN%/%%");
        let expected = "café €/%UNKNOWN%/%%";
        let required = expected.encode_utf16().count() as u64 + 1;
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "ExpandEnvironmentStringsW",
                &[data, 0, 0]
            ),
            required
        );
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "ExpandEnvironmentStringsW",
                &[data, output, required]
            ),
            required
        );
        assert_eq!(emu.maps.read_wide_string(output), expected);
        emu.maps
            .write_wide_string(data, "NAME=changed\0MALFORMED\0\0");
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SetEnvironmentStringsW", &[data]),
            0
        );
        emu.maps.write_string(data, "NAME");
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "GetEnvironmentVariableA",
                &[data, output, 7]
            ),
            6
        );
        assert_eq!(emu.maps.read_bytes(output, 7).as_ref(), b"caf\xe9 \x80\0");
        emu.maps.write_wide_string(data, "SUPPLEMENTARY");
        emu.maps.write_wide_string(data + 0x100, "A😀B");
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "SetEnvironmentVariableW",
                &[data, data + 0x100]
            ),
            1
        );
        emu.maps.write_string(data, "SUPPLEMENTARY");
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "GetEnvironmentVariableA",
                &[data, output, 4]
            ),
            3
        );
        assert_eq!(emu.maps.read_bytes(output, 4).as_ref(), b"A?B\0");
        emu.maps.write_wide_string(data, "\0");
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SetEnvironmentStringsW", &[data]),
            1
        );
        assert_eq!(
            emu.maps.read_dword(read_environment(&emu).unwrap()),
            Some(0)
        );
    }
}

#[test]
fn environment_queries_validate_complete_output_ranges() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.maps.write_string(data, "LIMITED");
        emu.maps.write_string(data + 0x100, "value");
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "SetEnvironmentVariableA",
            &[data, data + 0x100],
        );
        let tail = 0x900000;
        emu.maps
            .create_map("environment_tail", tail, 2, Permission::READ_WRITE)
            .unwrap();
        assert!(emu.maps.write_bytes(tail, &[0xcc, 0xcc]));
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "GetEnvironmentVariableA",
                &[data, tail, 6]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.maps.read_bytes(tail, 2).as_ref(), vec![0xcc, 0xcc]);
        emu.maps
            .create_map("environment_tail_rest", tail + 2, 4, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "kernelbase.dll",
                "GetEnvironmentVariableA",
                &[data, tail, 6]
            ),
            5
        );
        for (index, byte) in b"value\0".iter().enumerate() {
            assert_eq!(emu.maps.read_byte(tail + index as u64), Some(*byte));
        }
    }
}

#[test]
fn access_mask_exports_expand_generic_bits_and_distinguish_all_from_any() {
    for is64 in [false, true] {
        let (mut emu, mask) = helpers::prepare_winapi(is64);
        let mapping = mask + 16;
        for (i, rights) in [1, 2, 4, 7].into_iter().enumerate() {
            assert!(emu.maps.write_dword(mapping + i as u64 * 4, rights));
        }
        for (dll, prefix) in [
            ("advapi32.dll", ""),
            ("kernelbase.dll", ""),
            ("ntdll.dll", "Rtl"),
        ] {
            for (granted, desired, all, any) in
                [(3, 0, 1, 0), (3, 1, 1, 1), (3, 5, 0, 1), (3, 4, 0, 0)]
            {
                assert_eq!(
                    call(
                        &mut emu,
                        dll,
                        &format!("{prefix}AreAllAccessesGranted"),
                        &[granted, desired]
                    ),
                    all
                );
                assert_eq!(
                    call(
                        &mut emu,
                        dll,
                        &format!("{prefix}AreAnyAccessesGranted"),
                        &[granted, desired]
                    ),
                    any
                );
            }
            for (value, expected) in [
                (GENERIC_READ | GENERIC_WRITE | 16, 19),
                (GENERIC_EXECUTE, 4),
                (GENERIC_ALL, 7),
            ] {
                emu.set_last_error(ERROR_INVALID_PARAMETER);
                assert!(emu.maps.write_dword(mask, value));
                call(
                    &mut emu,
                    dll,
                    &format!("{prefix}MapGenericMask"),
                    &[mask, mapping],
                );
                assert_eq!(emu.maps.read_dword(mask), Some(expected));
                assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
            }
        }
    }
}

#[test]
fn acl_exports_report_used_space_and_return_an_entry_in_the_callers_buffer() {
    for is64 in [false, true] {
        let (mut emu, base) = helpers::prepare_winapi(is64);
        let output = base + 0x100;
        for (dll, create, query, ace, native) in [
            (
                "advapi32.dll",
                "InitializeAcl",
                "GetAclInformation",
                "GetAce",
                false,
            ),
            (
                "kernelbase.dll",
                "InitializeAcl",
                "GetAclInformation",
                "GetAce",
                false,
            ),
            (
                "ntdll.dll",
                "RtlCreateAcl",
                "RtlQueryInformationAcl",
                "RtlGetAce",
                true,
            ),
        ] {
            let success = if native { STATUS_SUCCESS } else { 1 };
            emu.set_last_error(ERROR_FILE_NOT_FOUND);
            assert!(emu.maps.write_bytes(base, &[0xcc; 48]));
            assert_eq!(
                call(&mut emu, dll, create, &[base, 43, ACL_REVISION as u64]),
                success
            );
            assert_eq!(
                emu.maps.read_bytes(base, 9).as_ref(),
                &[2, 0, 40, 0, 0, 0, 0, 0, 0xcc]
            );
            assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
            // ACCESS_ALLOWED_ACE with a 12-byte S-1-5-18 SID.
            let entry = [0, 0, 20, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
            assert!(emu.maps.write_bytes(base + 8, &entry));
            assert!(emu.maps.write_word(base + 4, 1));
            assert!(emu.maps.write_bytes(output, &[0xcc; 16]));
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    query,
                    &[base, output, 12, ACL_SIZE_INFORMATION as u64]
                ),
                success
            );
            assert_eq!(emu.maps.read_dword(output), Some(1));
            assert_eq!(emu.maps.read_dword(output + 4), Some(28));
            assert_eq!(emu.maps.read_dword(output + 8), Some(12));
            assert_eq!(emu.maps.read_dword(output + 12), Some(0xcccccccc));
            assert_eq!(call(&mut emu, dll, ace, &[base, 0, output]), success);
            assert_eq!(read_pointer(&emu, output), Some(base + 8));
            assert_eq!(
                call(&mut emu, dll, ace, &[base, 1, output]),
                if native { STATUS_INVALID_PARAMETER } else { 0 }
            );
            if !native {
                assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
            }
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    query,
                    &[base, output, 11, ACL_SIZE_INFORMATION as u64]
                ),
                if native { STATUS_BUFFER_TOO_SMALL } else { 0 }
            );
            assert_eq!(read_pointer(&emu, output), Some(base + 8));
            if !native {
                assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
            }
        }
    }
}

#[test]
fn shell_app_id_is_owned_by_the_process_and_returned_in_task_memory() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let out = data + 0x400;
        const GET: &str = "GetCurrentProcessExplicitAppUserModelID";
        const SET: &str = "SetCurrentProcessExplicitAppUserModelID";
        assert_eq!(call(&mut emu, "shell32.dll", GET, &[out]), E_FAIL);
        assert_eq!(read_pointer(&emu, out), Some(0));
        let id = "a".repeat(127);
        emu.maps.write_wide_string(data, &id);
        assert_eq!(call(&mut emu, "shell32.dll", SET, &[data]), S_OK);
        emu.maps.write_wide_string(data, &"a".repeat(128));
        assert_eq!(
            call(&mut emu, "shell32.dll", SET, &[data]),
            HRESULT_E_INVALID_ARG
        );
        assert_eq!(call(&mut emu, "shell32.dll", GET, &[out]), S_OK);
        let app_id = read_pointer(&emu, out).unwrap();
        assert_eq!(emu.maps.read_wide_string(app_id), id);
        assert_eq!(buffers::size(&emu, app_id, BufferKind::Task), Some(256));
        call(&mut emu, "ole32.dll", "CoTaskMemFree", &[app_id]);
        assert_eq!(buffers::size(&emu, app_id, BufferKind::Task), None);
        emu.maps.write_word(data, 0);
        assert_eq!(call(&mut emu, "shell32.dll", SET, &[data]), S_OK);
        assert_eq!(call(&mut emu, "shell32.dll", GET, &[out]), E_FAIL);
    }
}

#[test]
fn process_and_thread_error_modes_survive_dll_and_thread_switches() {
    for is64 in [false, true] {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        for (dll, other) in [
            ("kernel32.dll", "kernelbase.dll"),
            ("kernelbase.dll", "kernel32.dll"),
        ] {
            emu.set_last_error(ERROR_FILE_NOT_FOUND);
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    "SetErrorMode",
                    &[SEM_FAILCRITICALERRORS.into()]
                ),
                0
            );
            assert_eq!(
                call(&mut emu, other, "GetErrorMode", &[]),
                u64::from(SEM_FAILCRITICALERRORS)
            );
            assert_eq!(call(&mut emu, dll, "GetThreadErrorMode", &[]), 0);
            assert!(emu.maps.write_qword(out, u64::MAX));
            assert_eq!(
                call(
                    &mut emu,
                    other,
                    "SetThreadErrorMode",
                    &[SEM_NOGPFAULTERRORBOX.into(), out]
                ),
                1
            );
            assert_eq!(emu.maps.read_qword(out), Some(0xffff_ffff_0000_0000));
            assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    "SetThreadErrorMode",
                    &[SEM_NOALIGNMENTFAULTEXCEPT.into(), out]
                ),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
            assert_eq!(
                call(&mut emu, other, "SetThreadErrorMode", &[0, u32::MAX as u64]),
                0
            );
            assert_eq!(
                call(&mut emu, dll, "GetThreadErrorMode", &[]),
                u64::from(SEM_NOGPFAULTERRORBOX)
            );
            let second = emu.threads.len();
            emu.threads.push(ThreadContext::new(99, emu.cfg.arch));
            let test_stack = emu.regs().rsp;
            emu.current_thread_id = second;
            emu.regs_mut().rsp = test_stack;
            assert_eq!(call(&mut emu, dll, "GetThreadErrorMode", &[]), 0);
            emu.current_thread_id = 0;
            let mut restored = roundtrip_snapshot(&emu);
            assert_eq!(
                call(&mut restored, dll, "GetErrorMode", &[]),
                u64::from(SEM_FAILCRITICALERRORS)
            );
            assert_eq!(
                call(&mut restored, other, "GetThreadErrorMode", &[]),
                u64::from(SEM_NOGPFAULTERRORBOX)
            );
            assert_eq!(call(&mut emu, other, "SetThreadErrorMode", &[0, 0]), 1);
            assert_eq!(
                call(&mut emu, other, "SetErrorMode", &[0]),
                u64::from(SEM_FAILCRITICALERRORS)
            );
        }
        call(
            &mut emu,
            "kernel32.dll",
            "SetErrorMode",
            &[SEM_NOALIGNMENTFAULTEXCEPT.into()],
        );
        call(&mut emu, "kernelbase.dll", "SetErrorMode", &[0]);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetErrorMode", &[]),
            u64::from(SEM_NOALIGNMENTFAULTEXCEPT)
        );
    }
}

#[test]
fn process_and_thread_queries_validate_object_kind_and_exit_status() {
    for is64 in [false, true] {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        let pid = call(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        let process = call(
            &mut emu,
            "kernelbase.dll",
            "OpenProcess",
            &[PROCESS_QUERY_LIMITED_INFORMATION.into(), 0, pid],
        );
        assert_ne!(process, 0);
        for dll in ["kernel32.dll", "kernelbase.dll"] {
            let thread = call(&mut emu, dll, "GetCurrentThread", &[]);
            assert_eq!(call(&mut emu, dll, "GetProcessId", &[process]), pid);
            emu.maps.write_dword(out, 17);
            assert_eq!(
                call(&mut emu, dll, "CheckRemoteDebuggerPresent", &[process, out]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            assert_eq!(emu.maps.read_dword(out), Some(17));
            assert_eq!(call(&mut emu, dll, "IsWow64Process", &[process, out]), 1);
            assert_eq!(call(&mut emu, dll, "GetProcessIdOfThread", &[thread]), pid);
            assert_eq!(
                call(&mut emu, dll, "GetExitCodeProcess", &[process, out]),
                1
            );
            assert_eq!(emu.maps.read_dword(out), Some(STATUS_PENDING as u32));
            emu.current_thread_mut().exit_value = Some(17);
            assert_eq!(call(&mut emu, dll, "GetExitCodeThread", &[thread, out]), 1);
            assert_eq!(emu.maps.read_dword(out), Some(17));
            assert_eq!(call(&mut emu, dll, "GetExitCodeThread", &[process, out]), 0);
            assert_eq!(emu.maps.read_dword(out), Some(17));
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
        assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[process]), 1);
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "GetProcessId", &[process]),
            0
        );
    }
}

#[test]
fn thread_information_uses_the_selected_thread_and_a_dword_return_length() {
    for is64 in [false, true] {
        for entry in [
            ProcessQueryEntry::Hook("NtQueryInformationThread"),
            ProcessQueryEntry::Hook("ZwQueryInformationThread"),
            if is64 {
                ProcessQueryEntry::Syscall
            } else {
                ProcessQueryEntry::Sysenter
            },
        ] {
            let (mut emu, data) = helpers::prepare_winapi(is64);
            let width = if is64 { 8 } else { 4 };
            let size = 5 * width + 8;
            let length = data + 64;
            let handle = call(&mut emu, "kernel32.dll", "GetCurrentThread", &[]);
            let id = emu.current_thread().id;
            let query = |emu: &mut Emu, args: [u64; 5]| {
                nt_information_query(
                    emu,
                    entry,
                    "NtQueryInformationThread",
                    WIN64_NTQUERYINFORMATIONTHREAD,
                    args,
                )
            };
            assert!(emu.maps.write_qword(length, u64::MAX));
            assert_eq!(
                query(&mut emu, [handle, 0, data, size, length]),
                STATUS_SUCCESS
            );
            assert_eq!(read_pointer(&emu, data + 3 * width), Some(id));
            assert_eq!(
                emu.maps.read_qword(length),
                Some(0xffff_ffff_0000_0000 | size)
            );
            assert_eq!(
                query(&mut emu, [0, 0, data, size, length]),
                STATUS_INVALID_HANDLE
            );
            assert_eq!(
                query(&mut emu, [handle, 0, data, size - 1, length]),
                STATUS_INFO_LENGTH_MISMATCH
            );
            emu.current_thread_mut().windows_start_address = Some(data);
            assert_eq!(
                query(
                    &mut emu,
                    [
                        handle,
                        THREAD_INFORMATION_CLASS_THREAD_QUERY_SET_WIN32_START_ADDRESS,
                        data,
                        width,
                        length
                    ]
                ),
                STATUS_SUCCESS
            );
            assert_eq!(read_pointer(&emu, data), Some(data));
        }
    }
}

#[test]
fn system_exports_preserve_signed_arithmetic_and_probe_whole_guest_ranges() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let page = data + 0x10000;
        emu.maps
            .create_map("probe_read", page, 0x1000, Permission::READ)
            .unwrap();
        for dll in ["kernel32.dll", "kernelbase.dll"] {
            for (a, b, c, expected) in [
                (3, 1, 2, 2),
                (-3, 1, 2, -2),
                (3, 1, -2, -2),
                (2, 9, 3, 6),
                (1, 1, 0, -1),
                (i32::MAX, 2, 1, -1),
                (i32::MIN, 1, 1, -1),
            ] {
                let args = [a, b, c].map(|v| u64::from(v as u32));
                assert_eq!(call(&mut emu, dll, "MulDiv", &args) as u32 as i32, expected);
            }
            for (name, args, expected) in [
                ("IsBadCodePtr", vec![page], 0),
                ("IsBadCodePtr", vec![0], 1),
                ("IsBadWritePtr", vec![page, 1], 1),
                ("IsBadHugeWritePtr", vec![data, 4], 0),
                ("IsBadReadPtr", vec![page + 0xfff, 2], 1),
                ("IsBadHugeReadPtr", vec![0, 0], 0),
            ] {
                assert_eq!(call(&mut emu, dll, name, &args), expected, "{dll}!{name}");
            }
            for name in [
                "GetActiveProcessorGroupCount",
                "GetMaximumProcessorGroupCount",
            ] {
                assert_eq!(call(&mut emu, dll, name, &[]), 1);
            }
        }
    }
}

#[test]
fn native_module_lookup_uses_counted_names_and_never_loads_a_missing_dll() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let width = pointer_size(&emu);
        let (name, out) = (data + 64, data + 160);
        let actual = "ntdll.dll";
        emu.maps.write_wide_string(name, "ntdll.dll_ignored");
        let size = (actual.encode_utf16().count() * 2) as u16;
        emu.maps.write_word(data, size);
        emu.maps.write_word(data + 2, size);
        write_pointer(&mut emu, data + width, name);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "LdrGetDllHandleEx",
                &[1, 0, 0, data, out]
            ),
            STATUS_SUCCESS
        );
        let base = read_pointer(&emu, out).unwrap();
        assert_ne!(base, 0);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "LdrLoadDll", &[0, 0, data, out]),
            STATUS_SUCCESS
        );
        assert_eq!(read_pointer(&emu, out), Some(base));
        emu.maps.write_wide_string(name, "ghost.dll");
        write_pointer(&mut emu, out, 0);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "LdrGetDllHandleEx",
                &[1, 0, 0, data, out]
            ),
            STATUS_DLL_NOT_FOUND
        );
        assert_eq!(read_pointer(&emu, out), Some(0));
    }
}

#[test]
fn native_and_win32_heap_enumeration_share_counts_and_pointer_arrays() {
    for is64 in [false, true] {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        let process = call(&mut emu, "kernel32.dll", "GetProcessHeap", &[]);
        let other = call(&mut emu, "kernel32.dll", "HeapCreate", &[0, 0, 0]);
        assert_ne!(process, other);
        let width = pointer_size(&emu);
        for (dll, api) in [
            ("ntdll.dll", "RtlGetProcessHeaps"),
            ("kernel32.dll", "GetProcessHeaps"),
            ("kernelbase.dll", "GetProcessHeaps"),
        ] {
            emu.maps.write_bytes(out, &[0xa5; 32]);
            assert_eq!(call(&mut emu, dll, api, &[1, out]), 2);
            assert_eq!(emu.maps.read_byte(out), Some(0xa5));
            assert_eq!(call(&mut emu, dll, api, &[3, out]), 2);
            let stored = [
                read_pointer(&emu, out).unwrap(),
                read_pointer(&emu, out + width).unwrap(),
            ];
            assert!(stored.contains(&process));
            assert!(stored.contains(&other));
            assert_eq!(emu.maps.read_byte(out + 2 * width), Some(0xa5));
        }
    }
}

#[test]
fn kernel_priorities_and_luids_belong_to_the_emulated_machine() {
    for is64 in [false, true] {
        let (mut emu, out) = prepare_winapi(is64);
        let dll = "kernel32.dll";
        assert_eq!(
            call(&mut emu, dll, "GetPriorityClass", &[NT_CURRENT_PROCESS]),
            u64::from(NORMAL_PRIORITY_CLASS)
        );
        assert_eq!(
            call(
                &mut emu,
                dll,
                "SetPriorityClass",
                &[NT_CURRENT_PROCESS, u64::from(HIGH_PRIORITY_CLASS)]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, dll, "SetThreadPriority", &[NT_CURRENT_THREAD, 2]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "AllocateLocallyUniqueId",
                &[out]
            ),
            1
        );
        let first = emu.maps.read_qword(out).unwrap();
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "GetPriorityClass",
                &[NT_CURRENT_PROCESS]
            ),
            u64::from(HIGH_PRIORITY_CLASS)
        );
        assert_eq!(
            call(&mut emu, dll, "GetThreadPriority", &[NT_CURRENT_THREAD]),
            2
        );
        assert_eq!(
            call(&mut emu, "advapi32.dll", "AllocateLocallyUniqueId", &[out]),
            1
        );
        assert_eq!(emu.maps.read_qword(out), Some(first + 1));
    }
}

#[test]
fn service_handles_reopen_installed_names_across_encodings() {
    let dll = "advapi32.dll";
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let manager = call(&mut emu, dll, "OpenSCManagerW", &[0, 0, 2]);
        assert_ne!(manager, 0);
        emu.maps.write_string(data, "Example");
        let binary = data + 64;
        emu.maps.write_string(binary, "example.exe");
        assert_eq!(call(&mut emu, dll, "OpenServiceA", &[manager, data, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_SERVICE_DOES_NOT_EXIST);
        let created = call(
            &mut emu,
            dll,
            "CreateServiceA",
            &[manager, data, 0, 0, 0x10, 2, 1, binary, 0, 0, 0, 0, 0],
        );
        assert_ne!(created, 0);
        emu.maps.write_wide_string(data, "EXAMPLE");
        let opened = call(&mut emu, dll, "OpenServiceW", &[manager, data, 0]);
        assert_ne!(opened, 0);
        assert_ne!(created, opened);
        assert_eq!(call(&mut emu, dll, "OpenServiceW", &[created, data, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        for handle in [opened, created, manager] {
            assert_eq!(call(&mut emu, dll, "CloseServiceHandle", &[handle]), 1);
            assert_eq!(call(&mut emu, dll, "CloseServiceHandle", &[handle]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
    }
}

#[test]
fn system_queries_preserve_output_boundaries_and_report_the_guest_platform() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        for library in ["kernel32.dll", "kernelbase.dll"] {
            emu.maps.memset(data, 0xa5, 176);
            assert_eq!(
                call(
                    &mut emu,
                    library,
                    "GetTimeZoneInformationForYear",
                    &[2024, 0, data]
                ),
                1
            );
            assert_eq!(emu.maps.read_byte(data + 171), Some(0));
            assert_eq!(emu.maps.read_byte(data + 172), Some(0xa5));
            for api in [
                "GetCurrentPackagePath",
                "GetCurrentPackageId",
                "GetCurrentPackageFullName",
                "GetCurrentPackageFamilyName",
            ] {
                emu.maps.write_dword(data, 0);
                assert_eq!(
                    call(&mut emu, library, api, &[data, 0]),
                    APPMODEL_ERROR_NO_PACKAGE
                );
                emu.maps.write_dword(data, 8);
                assert_eq!(
                    call(&mut emu, library, api, &[data, 0]),
                    ERROR_INVALID_PARAMETER
                );
                assert_eq!(
                    call(&mut emu, library, api, &[data, data + 4]),
                    APPMODEL_ERROR_NO_PACKAGE
                );
                assert_eq!(emu.maps.read_dword(data), Some(8));
            }
            assert_eq!(call(&mut emu, library, "TerminateProcess", &[0, 15]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
            for api in ["GetNativeSystemInfo", "GetSystemInfo"] {
                emu.maps.memset(data, 0xa5, 64);
                emu.regs_mut().rax = 17;
                emu.set_last_error(31);
                assert_eq!(call(&mut emu, library, api, &[data]), 17);
                assert_eq!(emu.get_last_error(), 31);
                assert_eq!(
                    emu.maps.read_word(data),
                    Some(if is64 || api == "GetNativeSystemInfo" {
                        9
                    } else {
                        0
                    })
                );
                assert_eq!(emu.maps.read_dword(data + 4), Some(PAGE_SIZE as u32));
                assert_eq!(
                    emu.maps.read_dword(data + 8),
                    Some(ALLOCATION_GRANULARITY as u32)
                );
                let n = if is64 { 48 } else { 36 };
                assert_eq!(
                    emu.maps.read_dword(data + n - 8),
                    Some(ALLOCATION_GRANULARITY as u32)
                );
                assert_eq!(emu.maps.read_byte(data + n), Some(0xa5));
            }
            for api in ["IsWow64Process", "CheckRemoteDebuggerPresent"] {
                emu.maps.memset(data, 0xa5, 8);
                assert_eq!(call(&mut emu, library, api, &[NT_CURRENT_PROCESS, data]), 1);
                assert_eq!(
                    emu.maps.read_dword(data),
                    Some(u32::from(!is64 && api == "IsWow64Process"))
                );
                assert_eq!(emu.maps.read_byte(data + 4), Some(0xa5));
            }
            assert_eq!(
                call(
                    &mut emu,
                    library,
                    "IsWow64Process2",
                    &[NT_CURRENT_PROCESS, data, data + 2]
                ),
                1
            );
            assert_eq!(
                emu.maps.read_word(data),
                Some(if is64 { 0 } else { IMAGE_FILE_MACHINE_I386 })
            );
            assert_eq!(emu.maps.read_word(data + 2), Some(IMAGE_FILE_MACHINE_AMD64));
            assert_eq!(emu.maps.read_byte(data + 4), Some(0xa5));
        }
    }
}

#[test]
fn etw_provider_registrations_share_the_native_handle_and_qword_abi() {
    for (is64, native) in iproduct!([false, true], [false, true]) {
        let (mut emu, guid) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let (provider, register, set_info, unregister) = if native {
            (
                "ntdll.dll",
                "EtwEventRegister",
                "EtwEventSetInformation",
                "EtwEventUnregister",
            )
        } else {
            (
                "advapi32.dll",
                "EventRegister",
                "EventSetInformation",
                "EventUnregister",
            )
        };
        let output = guid + size_of::<u128>() as u64;
        let traits = output + 16;
        emu.maps.write_qword(output, u64::MAX);
        emu.maps.write_byte(output + 8, 0x7f);
        assert_eq!(
            call(&mut emu, provider, register, &[0, 0, 0, output]),
            ERROR_INVALID_PARAMETER
        );
        assert_eq!(emu.maps.read_qword(output), Some(u64::MAX));
        assert_eq!(
            call(&mut emu, provider, register, &[guid, 0, 0, output]),
            ERROR_SUCCESS
        );
        let handle = emu.maps.read_qword(output).unwrap();
        assert_ne!(handle, 0);
        assert_ne!(handle, u64::MAX);
        assert_eq!(emu.maps.read_byte(output + 8), Some(0x7f));
        let words = if is64 {
            vec![handle]
        } else {
            vec![handle & u32::MAX as u64, handle >> u32::BITS]
        };
        let mut args = words.clone();
        const SET_TRAITS: u64 = 2;
        emu.maps.write_bytes(traits, &[4, 0, b'A', 0]);
        args.extend([SET_TRAITS, traits, 4]);
        assert_eq!(call(&mut emu, provider, set_info, &args), ERROR_SUCCESS);
        let mut restored = roundtrip_snapshot(&emu);
        assert_eq!(
            call(&mut restored, provider, unregister, &words),
            ERROR_SUCCESS
        );
        assert_eq!(
            call(&mut restored, provider, unregister, &words),
            ERROR_INVALID_HANDLE
        );
    }
}

#[test]
fn event_log_queries_and_trace_handles_respect_output_widths() {
    const CONTEXT: u64 = 0x0123_4567_89ab_cdef;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let dll = "advapi32.dll";
        emu.maps.write_wide_string(data, "Application");
        let handle = call(&mut emu, dll, "OpenEventLogW", &[0, data]);
        assert_ne!(handle, 0);
        let buffer = data + 64;
        let needed = buffer + 8;
        emu.maps.write_qword(buffer, u64::MAX);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "GetEventLogInformation",
                &[handle, 0, buffer, 0, needed]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
        assert_eq!(emu.maps.read_dword(needed), Some(4));
        assert_eq!(
            call(
                &mut emu,
                dll,
                "GetEventLogInformation",
                &[handle, 0, buffer, 4, needed]
            ),
            1
        );
        assert_eq!(emu.maps.read_qword(buffer), Some(0xffff_ffff_0000_0000));
        let source = call(&mut emu, dll, "RegisterEventSourceW", &[0, data]);
        for (api, wide) in [("ReportEventW", true), ("ReportEventA", false)] {
            if wide {
                emu.maps.write_wide_string(data, "example");
            } else {
                emu.maps.write_string(data, "example");
            }
            write_pointer(&mut emu, needed, data);
            let mut args = [source, 1, 0, 100, 0, 1, 4, needed, 0];
            assert_eq!(call(&mut emu, dll, api, &args), 0);
            assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
            args[8] = buffer;
            assert_eq!(call(&mut emu, dll, api, &args), 1);
        }
        assert_eq!(call(&mut emu, dll, "DeregisterEventSource", &[source]), 1);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "GetNumberOfEventLogRecords",
                &[handle, buffer]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(buffer), Some(2));
        assert_eq!(call(&mut emu, dll, "DeregisterEventSource", &[handle]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(call(&mut emu, dll, "CloseEventLog", &[handle]), 1);
        emu.maps.write_qword(data + 8, CONTEXT);
        call(&mut emu, dll, "GetTraceLoggerHandle", &[data]);
        let value = if is64 {
            emu.regs().rax
        } else {
            emu.regs().get_eax() | (emu.regs().get_edx() << u32::BITS)
        };
        assert_eq!(value, CONTEXT);
    }
}

#[test]
fn process_outputs_match_guest_layout_and_queries_preserve_guards() {
    for (wide, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, data) = helpers::prepare_winapi(wide);
        let record_size = if wide { 104 } else { 68 };
        let ptr_size = if wide { 8 } else { 4 };
        emu.maps.write_dword(data + record_size, u32::MAX);
        helpers::call_winapi_export(&mut emu, library, "GetStartupInfoW", &[data]);
        assert_eq!(emu.maps.read_dword(data), Some(record_size as u32));
        assert_eq!(emu.maps.read_dword(data + record_size), Some(u32::MAX));
        let handle = if wide { u64::MAX } else { u32::MAX as u64 };
        emu.maps.fill_range(data, 0xff, 24);
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "GetProcessAffinityMask",
                &[handle, data, data + ptr_size]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(15));
        assert_eq!(emu.maps.read_dword(data + ptr_size), Some(15));
        assert_eq!(emu.maps.read_dword(data + 2 * ptr_size), Some(u32::MAX));
        for (process, job) in [(0, 0), (handle, handle)] {
            assert_eq!(
                call(&mut emu, library, "IsProcessInJob", &[process, job, data]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
            assert_eq!(emu.maps.read_dword(data), Some(15));
        }
        let membership = data + record_size + 8;
        emu.maps.fill_range(membership, 0xff, 8);
        assert_eq!(
            call(
                &mut emu,
                library,
                "IsProcessInJob",
                &[handle, 0, membership]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(membership), Some(0));
        assert_eq!(emu.maps.read_dword(membership + 4), Some(u32::MAX));
        const JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION: u64 = 15;
        let query = [0, JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION, data, 8, 0];
        assert_eq!(
            call(&mut emu, library, "QueryInformationJobObject", &query),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(emu.maps.read_dword(data), Some(15));
        let count = data + 2 * ptr_size;
        let groups = count + 4;
        emu.maps.write_word(count, 0);
        emu.maps.write_dword(groups, u32::MAX);
        assert_eq!(
            call(
                &mut emu,
                library,
                "GetProcessGroupAffinity",
                &[handle, count, 0]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
        assert_eq!(emu.maps.read_dword(count), Some(0xffff_0001));
        assert_eq!(
            call(
                &mut emu,
                library,
                "GetProcessGroupAffinity",
                &[handle, count, groups]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(groups), Some(0xffff_0000));
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "IsProcessCritical", &[handle, data]),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(0));
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "IsEnclaveTypeSupported", &[1]),
            0
        );
    }
}

#[test]
fn deleting_an_ace_moves_the_next_entry_with_its_flags_and_mask() {
    const INHERIT_TO_CHILD_OBJECTS: u64 = 1;
    const WRITE: u64 = 2;
    let library = "advapi32.dll";
    for is64 in [false, true] {
        let (mut emu, acl) = prepare_winapi(is64);
        let sid = acl + 128;
        let entry_out = sid + 32;
        emu.maps
            .write_bytes(sid, &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]);
        let rev = u64::from(ACL_REVISION);
        assert_eq!(call(&mut emu, library, "InitializeAcl", &[acl, 96, rev]), 1);
        assert_eq!(
            call(
                &mut emu,
                library,
                "AddAccessAllowedAce",
                &[acl, rev, 1, sid]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                library,
                "AddAccessDeniedAceEx",
                &[acl, rev, INHERIT_TO_CHILD_OBJECTS, WRITE, sid]
            ),
            1
        );
        assert_eq!(call(&mut emu, library, "DeleteAce", &[acl, 0]), 1);
        assert_eq!(emu.maps.read_word(acl + 4), Some(1));
        assert_eq!(call(&mut emu, library, "GetAce", &[acl, 0, entry_out]), 1);
        let entry = read_pointer(&emu, entry_out).unwrap();
        assert_eq!(emu.maps.read_byte(entry), Some(ACCESS_DENIED_ACE_TYPE));
        assert_eq!(
            emu.maps.read_byte(entry + 1),
            Some(INHERIT_TO_CHILD_OBJECTS as u8)
        );
        assert_eq!(emu.maps.read_dword(entry + 4), Some(WRITE as u32));
        assert_eq!(call(&mut emu, library, "DeleteAce", &[acl, 1]), 0);
        assert_eq!(call(&mut emu, library, "IsValidAcl", &[acl]), 1);
    }
}

#[test]
fn adjust_token_privileges_checks_rights_and_sizes_an_empty_previous_state() {
    const DLL: &str = "advapi32.dll";
    const API: &str = "AdjustTokenPrivileges";
    const MARKER: u32 = 0xabab_abab;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let new_state = data + 16;
        let previous = data + 64;
        let returned = previous + 32;
        assert!(emu.maps.write_dword(new_state, 0));
        assert_eq!(call(&mut emu, DLL, API, &[0, 0, new_state, 0, 0, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        for rights in [
            TOKEN_QUERY,
            TOKEN_ADJUST_PRIVILEGES,
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
        ] {
            assert_eq!(
                call(
                    &mut emu,
                    DLL,
                    "OpenProcessToken",
                    &[NT_CURRENT_PROCESS, u64::from(rights), data]
                ),
                1
            );
            let token = read_pointer(&emu, data).unwrap();
            assert!(emu.maps.write_dword(returned, MARKER));
            let result = call(&mut emu, DLL, API, &[token, 0, new_state, 0, 0, returned]);
            assert_eq!(result, u64::from(rights & TOKEN_ADJUST_PRIVILEGES != 0));
            assert_eq!(
                emu.get_last_error(),
                if result == 0 {
                    ERROR_ACCESS_DENIED
                } else {
                    ERROR_SUCCESS
                }
            );
            assert_eq!(emu.maps.read_dword(returned), Some(MARKER));
            for size in [4, 16] {
                emu.maps.fill_range(previous, 0xab, 20);
                let result = call(
                    &mut emu,
                    DLL,
                    API,
                    &[token, 0, new_state, size, previous, returned],
                );
                let expected = if rights != TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY {
                    ERROR_ACCESS_DENIED
                } else if size < 16 {
                    ERROR_INSUFFICIENT_BUFFER
                } else {
                    ERROR_SUCCESS
                };
                assert_eq!(result, u64::from(expected == ERROR_SUCCESS));
                assert_eq!(emu.get_last_error(), expected);
                assert_eq!(
                    emu.maps.read_dword(returned),
                    Some(if expected == ERROR_ACCESS_DENIED {
                        MARKER
                    } else {
                        16
                    })
                );
                assert_eq!(
                    emu.maps.read_dword(previous),
                    Some(if result == 0 { MARKER } else { 0 })
                );
                assert_eq!(
                    emu.maps.read_dword(previous + 12),
                    Some(if result == 0 { MARKER } else { 0 })
                );
                assert_eq!(emu.maps.read_dword(previous + 16), Some(MARKER));
            }
        }
    }
}

#[test]
fn duplicate_handle_produces_independent_process_handles() {
    for (wide, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, out) = helpers::prepare_winapi(wide);
        let current = if wide {
            NT_CURRENT_PROCESS
        } else {
            u32::MAX as u64
        };
        let pid = helpers::call_winapi_export(&mut emu, library, "GetCurrentProcessId", &[]);
        let duplicate = |emu: &mut Emu, source| {
            let result = helpers::call_winapi_export(
                emu,
                library,
                "DuplicateHandle",
                &[
                    current,
                    source,
                    current,
                    out,
                    0,
                    0,
                    u64::from(DUPLICATE_SAME_ACCESS),
                ],
            );
            let target = if wide {
                emu.maps.read_qword(out).unwrap()
            } else {
                u64::from(emu.maps.read_dword(out).unwrap())
            };
            (result, target)
        };
        let (success, first) = duplicate(&mut emu, current);
        assert_eq!(success, 1);
        assert_ne!(first, current);
        let (success, second) = duplicate(&mut emu, first);
        assert_eq!(success, 1);
        assert_ne!(first, second);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "CloseHandle", &[first]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetProcessId", &[second]),
            pid
        );
        assert_eq!(duplicate(&mut emu, 0x7fff0000), (0, 0));
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn process_invalid_close_policy_raises_for_stale_handles() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let current = if is64 {
            NT_CURRENT_PROCESS
        } else {
            NT_CURRENT_PROCESS as u32 as u64
        };
        let class = PROCESS_RAISE_UM_EXCEPTION_ON_INVALID_HANDLE_CLOSE;
        let returned = data + 16;
        let options = [current, class, data, 4];
        let query = |emu: &mut Emu| {
            emu.maps.write_dword(data, u32::MAX);
            emu.maps.write_dword(returned, u32::MAX);
            assert_eq!(
                call(
                    emu,
                    "ntdll.dll",
                    "NtQueryInformationProcess",
                    &[current, class, data, 4, returned]
                ),
                STATUS_SUCCESS
            );
            assert_eq!(emu.maps.read_dword(returned), Some(u32::MAX));
            emu.maps.read_dword(data).unwrap()
        };
        assert_eq!(query(&mut emu), 0);
        let event = call(&mut emu, "kernel32.dll", "CreateEventW", &[0, 0, 0, 0]);
        assert_ne!(event, 0);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[event]),
            STATUS_SUCCESS
        );
        let initial_faults = emu.fault_count;
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[event]),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(emu.fault_count, initial_faults);
        for (value, expected) in [(3, 0), (1, 1), (2, 1)] {
            emu.maps.write_dword(data, value);
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtSetInformationProcess", &options),
                STATUS_SUCCESS
            );
            assert_eq!(query(&mut emu), expected);
        }
        let pid = call(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        let limited = call(
            &mut emu,
            "kernel32.dll",
            "OpenProcess",
            &[PROCESS_QUERY_LIMITED_INFORMATION as u64, 0, pid],
        );
        assert_ne!(limited, 0);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtSetInformationProcess",
                &[limited, class, data, 4]
            ),
            STATUS_ACCESS_DENIED
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtQueryInformationProcess",
                &[limited, class, data, 4, 0]
            ),
            STATUS_SUCCESS
        );
        for (buffer, length, expected) in [
            (data, 8, STATUS_INFO_LENGTH_MISMATCH),
            (data + 1, 4, STATUS_DATATYPE_MISALIGNMENT),
            (0, 4, STATUS_ACCESS_VIOLATION),
        ] {
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "NtSetInformationProcess",
                    &[current, class, buffer, length]
                ),
                expected
            );
        }
        // Opening a process can reuse the event's former slot. Close it before testing a stale key.
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[limited]),
            STATUS_SUCCESS
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(query(&mut emu), 1);
        emu.set_hook_on_exception(|_, _, kind| {
            assert_eq!(kind, ExceptionType::InvalidHandle);
            false
        });
        let before = emu.fault_count;
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[0]),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[current]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.fault_count, before);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[limited]),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(emu.fault_count, before + 1);
        assert_eq!(call(&mut emu, "kernel32.dll", "CloseHandle", &[limited]), 0);
        assert_eq!(emu.fault_count, before + 2);
        emu.maps.write_dword(data, 0);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtSetInformationProcess", &options),
            STATUS_SUCCESS
        );
        assert_eq!(query(&mut emu), 0);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[limited]),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(emu.fault_count, before + 2);
    }
}

#[test]
fn process_and_event_duplicates_keep_per_handle_attributes_across_restore() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let current = if is64 {
            NT_CURRENT_PROCESS
        } else {
            NT_CURRENT_PROCESS as u32 as u64
        };
        let pid = call(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        let process = call(
            &mut emu,
            "kernel32.dll",
            "OpenProcess",
            &[PROCESS_DUP_HANDLE as u64, 1, pid],
        );
        let width = if is64 { 8 } else { 4 };
        let sa = data + 32;
        emu.maps.write_dword(sa, (3 * width) as u32);
        emu.maps.write_dword(sa + 2 * width, 1);
        let name = data + 96;
        emu.maps.write_wide_string(name, "inherited event");
        let event = call(&mut emu, "kernel32.dll", "CreateEventW", &[sa, 0, 0, name]);
        let opened = call(
            &mut emu,
            "kernel32.dll",
            "OpenEventW",
            &[SYNCHRONIZE as u64, 1, name],
        );
        let flags = data + 224;
        let returned = flags + 8;
        let query = |emu: &mut Emu, handle, buffer, capacity| {
            call(
                emu,
                "ntdll.dll",
                "NtQueryObject",
                &[
                    handle,
                    OBJECT_HANDLE_FLAG_INFORMATION as u64,
                    buffer,
                    capacity,
                    returned,
                ],
            )
        };
        let assert_inherit = |emu: &mut Emu, handle, inherit| {
            emu.maps.write_dword(flags, u32::MAX);
            assert_eq!(query(emu, handle, flags, 4), STATUS_SUCCESS);
            assert_eq!(emu.maps.read_word(flags), Some(u16::from(inherit)));
            assert_eq!(emu.maps.read_word(flags + 2), Some(u16::MAX));
            assert_eq!(emu.maps.read_dword(returned), Some(2));
        };
        for (buffer, capacity) in [(0, 0), (flags, 1)] {
            emu.maps.write_dword(flags, u32::MAX);
            assert_eq!(
                query(&mut emu, event, buffer, capacity),
                STATUS_INFO_LENGTH_MISMATCH
            );
            assert_eq!(emu.maps.read_dword(flags), Some(u32::MAX));
            assert_eq!(emu.maps.read_dword(returned), Some(2));
        }
        emu.maps.write_dword(returned, u32::MAX);
        assert_eq!(query(&mut emu, event, 0, 2), STATUS_ACCESS_VIOLATION);
        assert_eq!(emu.maps.read_dword(returned), Some(u32::MAX));
        assert_inherit(&mut emu, event, true);
        for value in [false, true] {
            assert_eq!(
                call(
                    &mut emu,
                    "kernel32.dll",
                    "SetHandleInformation",
                    &[
                        event,
                        HANDLE_FLAG_INHERIT as u64,
                        if value { HANDLE_FLAG_INHERIT as u64 } else { 0 }
                    ]
                ),
                1
            );
            assert_inherit(&mut emu, event, value);
            assert_inherit(&mut emu, opened, true);
            assert_eq!(
                call(
                    &mut emu,
                    "kernelbase.dll",
                    "GetHandleInformation",
                    &[event, flags]
                ),
                1
            );
            assert_eq!(emu.maps.read_dword(flags), Some(value as u32));
        }
        assert_inherit(&mut emu, current, false);
        assert_eq!(
            emu.handle_management.waitable_id(opened),
            emu.handle_management.waitable_id(event)
        );

        let sources = [(process, PROCESS_DUP_HANDLE), (opened, SYNCHRONIZE)];
        let copies = sources.map(|(source, rights)| {
            let args = [
                current,
                source,
                current,
                data,
                rights as u64,
                0,
                DUPLICATE_SAME_ATTRIBUTES as u64,
            ];
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtDuplicateObject", &args),
                STATUS_SUCCESS
            );
            let inherited = read_pointer(&emu, data).unwrap();
            assert_ne!(source, inherited);
            let mut args = args;
            args[6] = DUPLICATE_SAME_ACCESS as u64;
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtDuplicateObject", &args),
                STATUS_SUCCESS
            );
            let plain = read_pointer(&emu, data).unwrap();
            assert_ne!(inherited, plain);
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtClose", &[source]),
                STATUS_SUCCESS
            );
            assert_eq!(query(&mut emu, source, flags, 2), STATUS_INVALID_HANDLE);
            (inherited, plain)
        });
        let mut emu = roundtrip_snapshot(&emu);
        for (inherited, plain) in copies {
            assert_inherit(&mut emu, inherited, true);
            assert_inherit(&mut emu, plain, false);
        }
        let [(process, plain_process), (event, plain_event)] = copies;
        assert_eq!(
            emu.handle_management.process_access(process),
            Some(PROCESS_DUP_HANDLE)
        );
        assert_eq!(
            emu.handle_management
                .waitable_handle(event)
                .map(|(_, access)| access),
            Some(SYNCHRONIZE)
        );
        assert_eq!(
            call(&mut emu, "ntdll.dll", "NtClose", &[process]),
            STATUS_SUCCESS
        );
        let replacement = call(
            &mut emu,
            "kernel32.dll",
            "OpenProcess",
            &[PROCESS_DUP_HANDLE as u64, 0, pid],
        );
        assert_eq!(replacement, process);
        assert_inherit(&mut emu, replacement, false);

        // A null target process and output close only the selected source handle.
        for (plain, dll, api, success) in [
            (plain_process, "kernel32.dll", "DuplicateHandle", 1),
            (
                plain_event,
                "ntdll.dll",
                "NtDuplicateObject",
                STATUS_SUCCESS,
            ),
        ] {
            let close = [current, plain, 0, 0, 0, 0, DUPLICATE_CLOSE_SOURCE as u64];
            assert_eq!(call(&mut emu, dll, api, &close), success);
            assert_eq!(query(&mut emu, plain, flags, 2), STATUS_INVALID_HANDLE);
        }
        assert_inherit(&mut emu, replacement, false);
        assert_inherit(&mut emu, event, true);
    }
}

#[test]
fn nt_status_translation_returns_win32_codes_and_preserves_last_error() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let teb = emu.windows_teb().unwrap_or_else(|| {
            let base = 0x2000_0000;
            emu.maps
                .create_map("teb", base, 2 * PAGE_SIZE, Permission::READ_WRITE)
                .unwrap();
            base
        });
        let slot = teb
            + if is64 {
                TEB64::LAST_STATUS_VALUE_OFFSET
            } else {
                TEB::LAST_STATUS_VALUE_OFFSET
            };
        const UNKNOWN_STATUS: u64 = 0xc0fe_abcd;
        emu.set_last_error(ERROR_ACCESS_DENIED);
        for (status, code) in [
            (UNKNOWN_STATUS, ERROR_MR_MID_NOT_FOUND),
            (STATUS_SUCCESS, ERROR_SUCCESS),
            (STATUS_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION),
            (STATUS_BUFFER_TOO_SMALL, ERROR_INSUFFICIENT_BUFFER),
            (STATUS_NO_MEMORY, ERROR_NOT_ENOUGH_MEMORY),
            (STATUS_OBJECT_NAME_NOT_FOUND, ERROR_FILE_NOT_FOUND),
            (STATUS_OBJECT_PATH_NOT_FOUND, ERROR_PATH_NOT_FOUND),
            (STATUS_SHARING_VIOLATION, ERROR_SHARING_VIOLATION),
            (STATUS_DELETE_PENDING, ERROR_ACCESS_DENIED),
            (STATUS_DIRECTORY_NOT_EMPTY, ERROR_DIR_NOT_EMPTY),
            (STATUS_PIPE_BROKEN, ERROR_BROKEN_PIPE),
            (STATUS_ENTRYPOINT_NOT_FOUND, ERROR_PROC_NOT_FOUND),
            (STATUS_PROCESS_IS_TERMINATING, ERROR_ACCESS_DENIED),
            (STATUS_DISK_FULL, ERROR_DISK_FULL),
            (STATUS_MEDIA_WRITE_PROTECTED, ERROR_WRITE_PROTECT),
            (STATUS_DEVICE_NOT_READY, ERROR_NOT_READY),
            (STATUS_PIPE_DISCONNECTED, ERROR_PIPE_NOT_CONNECTED),
            (STATUS_IO_TIMEOUT, ERROR_SEM_TIMEOUT),
            (STATUS_ORDINAL_NOT_FOUND, ERROR_INVALID_ORDINAL),
        ] {
            for (dll, name, expected) in [
                ("advapi32.dll", "LsaNtStatusToWinError", status),
                ("ntdll.dll", "RtlNtStatusToDosError", status),
                (
                    "ntdll.dll",
                    "RtlNtStatusToDosErrorNoTeb",
                    STATUS_INVALID_HANDLE,
                ),
            ] {
                assert!(emu.maps.write_dword(slot, STATUS_INVALID_HANDLE as u32));
                assert_eq!(
                    helpers::call_winapi_export(&mut emu, dll, name, &[status]),
                    code
                );
                assert_eq!(emu.maps.read_dword(slot), Some(expected as u32), "{name}");
                assert_eq!(
                    helpers::call_winapi_export(&mut emu, "ntdll.dll", "RtlGetLastNtStatus", &[]),
                    expected
                );
                assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            }
        }
    }
}

#[test]
fn kernel_providers_preserve_restored_errors_across_obsolete_handle_and_language_queries() {
    for (wide, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, _) = helpers::prepare_winapi(wide);
        let call = helpers::call_winapi_export;
        let marker = 0xface;
        call(&mut emu, library, "RestoreLastError", &[marker]);
        assert_eq!(call(&mut emu, library, "SetHandleCount", &[7]), 7);
        let system = call(&mut emu, library, "GetSystemDefaultLangID", &[]);
        assert_eq!(call(&mut emu, library, "GetUserDefaultLangID", &[]), system);
        assert_eq!(
            call(&mut emu, library, "GetUserDefaultUILanguage", &[]),
            system
        );
        assert_eq!(call(&mut emu, library, "GetLastError", &[]), marker);
    }
}

#[test]
fn win64_process_parameter_strings_survive_loader_relocation() {
    let (mut emu, _) = helpers::prepare_winapi(true);
    emu.cfg.exe_name = "sample.exe".into();
    emu.cfg.arguments = "café 🐈".into();
    let params = peb64::init_arguments(&mut emu).unwrap();
    let length = emu.maps.read_dword(params).unwrap() as u64;
    assert_eq!(emu.maps.read_dword(params + 4), Some(length as u32));
    let descriptors = [
        RtlUserProcessParameters64::DLL_PATH_OFFSET,
        RtlUserProcessParameters64::IMAGE_PATH_NAME_OFFSET,
        RtlUserProcessParameters64::COMMAND_LINE_OFFSET,
    ];
    for offset in descriptors {
        let text = UnicodeString64::load(params + offset, &emu.maps).unwrap();
        assert!(text.buffer >= params + RtlUserProcessParameters64::size() as u64);
        assert!(text.buffer + text.maximum_length as u64 <= params + length);
        assert_eq!(
            emu.maps.read_word(text.buffer + text.length as u64),
            Some(0)
        );
    }
    let cmd = UnicodeString64::load(
        params + RtlUserProcessParameters64::COMMAND_LINE_OFFSET,
        &emu.maps,
    )
    .unwrap();
    assert!(emu.maps.read_wide_string(cmd.buffer).ends_with("café 🐈"));
}

#[test]
fn debugger_exit_policy_requires_an_attached_debug_object() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        for kill in [0, 1] {
            emu.set_last_error(ERROR_SUCCESS);
            assert_eq!(
                helpers::call_winapi_import(
                    &mut emu,
                    "kernel32.dll",
                    "DebugSetProcessKillOnExit",
                    &[kill]
                ),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        }
    }
}

#[test]
fn heap_termination_policy_is_process_wide_and_survives_snapshot() {
    let class = HEAP_ENABLE_TERMINATION_ON_CORRUPTION as u64;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        assert!(!emu.heap_terminate_on_corruption);
        for invalid in [[1, class, 0, 0], [0, class, data, 0], [0, class, 0, 1]] {
            assert_eq!(
                call(&mut emu, "kernel32.dll", "HeapSetInformation", &invalid),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
            assert!(!emu.heap_terminate_on_corruption);
        }
        for dll in ["kernelbase.dll", "kernel32.dll"] {
            assert_eq!(
                call(&mut emu, dll, "HeapSetInformation", &[0, class, 0, 0]),
                1
            );
            assert!(emu.heap_terminate_on_corruption);
        }
        assert!(roundtrip_snapshot(&emu).heap_terminate_on_corruption);
        assert!(!prepare_winapi(is64).0.heap_terminate_on_corruption);
    }
}

#[test]
fn process_version_uses_the_main_images_subsystem_version() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        if is64 {
            let mut image = PE64::parse("version.exe", helpers::LOADER64).unwrap();
            image.opt.major_subsystem_version = 6;
            image.opt.minor_subsystem_version = 3;
            emu.pe64 = Some(image);
        } else {
            let mut image = PE32::parse("version.exe", helpers::LOADER32).unwrap();
            image.opt.major_subsystem_version = 6;
            image.opt.minor_subsystem_version = 3;
            emu.pe32 = Some(image);
        }
        let pid = call(&mut emu, "kernel32.dll", "GetCurrentProcessId", &[]);
        for current in [0, pid] {
            assert_eq!(
                call(&mut emu, "kernel32.dll", "GetProcessVersion", &[current]),
                0x0006_0003
            );
        }
        assert_eq!(
            call(&mut emu, "kernel32.dll", "GetProcessVersion", &[pid + 1]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
    }
}

#[test]
fn wer_runtime_modules_are_process_local_and_match_the_registration_context() {
    for is64 in [false, true] {
        let (mut emu, path) = prepare_winapi(is64);
        let register = |emu: &mut Emu, context| {
            call(
                emu,
                "kernel32.dll",
                "WerRegisterRuntimeExceptionModule",
                &[path, context],
            )
        };
        let unregister = |emu: &mut Emu, context| {
            call(
                emu,
                "kernelbase.dll",
                "WerUnregisterRuntimeExceptionModule",
                &[path, context],
            )
        };
        emu.maps.write_wide_string(path, r"C:\runtime\report.dll");
        assert_eq!(register(&mut emu, 1), S_OK);
        let mut restored = roundtrip_snapshot(&emu);
        assert_eq!(unregister(&mut restored, 2), HRESULT_NOT_FOUND);
        assert_eq!(unregister(&mut restored, 1), S_OK);
        assert_eq!(unregister(&mut restored, 1), HRESULT_NOT_FOUND);
        assert_eq!(unregister(&mut emu, 1), S_OK);
        for i in 0..WER_MAX_REGISTERED_RUNTIME_EXCEPTION_MODULES as u64 {
            emu.maps
                .write_wide_string(path, &format!(r"C:\runtime\report{i}.dll"));
            assert_eq!(register(&mut emu, i), S_OK);
        }
        emu.maps.write_wide_string(path, r"C:\runtime\extra.dll");
        assert_eq!(register(&mut emu, 0), HRESULT_INSUFFICIENT_BUFFER);
    }
}

#[test]
fn wer_flags_distinguish_a_missing_setting_from_explicit_zero() {
    for is64 in [false, true] {
        let (mut emu, output) = prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        let args = [NT_CURRENT_PROCESS, output];
        emu.maps.write_dword(output, u32::MAX);
        assert_eq!(
            call(&mut emu, kernel, "WerGetFlags", &args),
            HRESULT_NOT_FOUND
        );
        assert_eq!(emu.maps.read_dword(output), Some(u32::MAX));
        for value in [1, 0] {
            assert_eq!(call(&mut emu, base, "WerSetFlags", &[value]), S_OK);
            assert_eq!(call(&mut emu, kernel, "WerGetFlags", &args), S_OK);
            assert_eq!(emu.maps.read_dword(output), Some(value as u32));
        }
        let (mut other, data) = prepare_winapi(is64);
        assert_eq!(
            call(&mut other, base, "WerGetFlags", &[NT_CURRENT_PROCESS, data]),
            HRESULT_NOT_FOUND
        );
    }
}

#[test]
fn process_priority_boost_checks_access_and_preserves_state() {
    let dll = "kernel32.dll";
    for is64 in [false, true] {
        let (mut emu, out) = prepare_winapi(is64);
        let current = NT_CURRENT_PROCESS;
        let pid = call(&mut emu, dll, "GetCurrentProcessId", &[]) as u32;
        let query = emu
            .handle_management
            .insert_process_handle(pid, PROCESS_QUERY_INFORMATION, 0) as u64;
        let set = emu
            .handle_management
            .insert_process_handle(pid, PROCESS_SET_INFORMATION, 0) as u64;
        let get = "GetProcessPriorityBoost";
        let change = "SetProcessPriorityBoost";
        assert_eq!(call(&mut emu, dll, get, &[query, out]), 1);
        assert_eq!(emu.maps.read_dword(out), Some(0));
        assert_eq!(call(&mut emu, dll, change, &[query, 1]), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, dll, get, &[set, out]), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, dll, change, &[set, 2]), 1);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(call(&mut emu, dll, get, &[current, out]), 1);
        assert_eq!(emu.maps.read_dword(out), Some(1));
        assert_eq!(call(&mut emu, dll, change, &[current, 0]), 1);
        assert_eq!(call(&mut emu, dll, get, &[current, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(call(&mut emu, dll, get, &[current, out]), 1);
        assert_eq!(emu.maps.read_dword(out), Some(0));
        assert_eq!(call(&mut emu, dll, change, &[0, 1]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn console_control_registrations_survive_snapshot_and_remove_one_at_a_time() {
    let dll = "kernel32.dll";
    let api = "SetConsoleCtrlHandler";
    for is64 in [false, true] {
        let (mut emu, handler) = prepare_winapi(is64);
        for address in [handler, handler + 4, handler, 0] {
            assert_eq!(call(&mut emu, dll, api, &[address, 1]), 1);
        }
        let mut emu = roundtrip_snapshot(&emu);
        for address in [handler, 0, handler, handler + 4] {
            assert_eq!(call(&mut emu, dll, api, &[address, 0]), 1);
        }
        assert_eq!(call(&mut emu, dll, api, &[handler, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
    }
}

#[test]
fn duplicate_current_thread_binds_a_real_handle_to_the_calling_thread() {
    let dll = "kernel32.dll";
    for is64 in [false, true] {
        let (mut emu, out) = prepare_winapi(is64);
        emu.threads[0].id = 17;
        emu.threads.push(ThreadContext::new(23, emu.cfg.arch));
        let current = NT_CURRENT_PROCESS;
        let copy = |emu: &mut Emu, source, inherit| {
            let args = [
                current,
                source,
                current,
                out,
                0,
                inherit,
                DUPLICATE_SAME_ACCESS as u64,
            ];
            assert_eq!(call(emu, dll, "DuplicateHandle", &args), 1);
            read_pointer(emu, out).unwrap()
        };
        let handle = copy(&mut emu, NT_CURRENT_THREAD, 1);
        assert_eq!(
            emu.handle_management.thread_handle(handle),
            Some((17, THREAD_ALL_ACCESS))
        );
        assert_eq!(
            emu.handle_management.handle_attributes(handle),
            Some(OBJ_INHERIT)
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            emu.handle_management.handle_attributes(handle),
            Some(OBJ_INHERIT)
        );
        emu.current_thread_id = 1;
        let other = copy(&mut emu, handle, 0);
        assert_ne!(other, handle);
        assert_eq!(emu.handle_management.handle_attributes(other), Some(0));
        assert_eq!(call(&mut emu, dll, "CloseHandle", &[handle]), 1);
        assert_eq!(call(&mut emu, dll, "GetThreadId", &[other]), 17);
        assert_eq!(call(&mut emu, dll, "GetThreadId", &[NT_CURRENT_THREAD]), 23);
    }
}

#[test]
fn duplicate_console_handles_keep_the_mode_but_have_independent_lifetimes() {
    for (is64, stream) in iproduct!([false, true], [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE]) {
        let (mut emu, out) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let std_handle =
            |emu: &mut Emu| helpers::call_winapi(emu, Kernel32::GetStdHandle, &[stream as u64]);
        let original = std_handle(&mut emu);
        let process = helpers::call_winapi(&mut emu, Kernel32::GetCurrentProcess, &[]);
        let args = [
            process,
            original,
            process,
            out,
            0,
            1,
            DUPLICATE_SAME_ACCESS as u64,
        ];
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::DuplicateHandle, &args),
            1
        );
        let copy = read_pointer(&emu, out).unwrap();
        assert_ne!(copy, original);
        assert_eq!(
            emu.handle_management.handle_attributes(copy),
            Some(OBJ_INHERIT)
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::SetConsoleMode, &[copy, 1]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GetConsoleMode, &[original, out]),
            1
        );
        assert_eq!(emu.maps.read_dword(out), Some(1));
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(std_handle(&mut emu), original);
        assert_eq!(
            emu.handle_management.handle_attributes(copy),
            Some(OBJ_INHERIT)
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[original]),
            1
        );
        assert_ne!(std_handle(&mut emu), copy);
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GetConsoleMode, &[copy, out]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[copy]),
            1
        );
        assert!(!emu.api_policy.stopped());
    }
}

#[test]
fn shell_execute_opens_an_exe_and_returns_a_waitable_guest_process() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("c").join("guest files");
    fs::create_dir_all(&folder).unwrap();
    for is64 in [false, true] {
        let image = if is64 {
            helpers::LOADER64
        } else {
            helpers::LOADER32
        };
        fs::write(folder.join("child.exe"), image).unwrap();
        for api in ["ShellExecuteEx", "ShellExecuteExA", "ShellExecuteExW"] {
            let (mut emu, data) = helpers::prepare_file_api(is64, dir.path());
            let (size, file, instance, process) = if is64 {
                (112u32, 24, 56, 104)
            } else {
                (60, 16, 32, 56)
            };
            let name = data + 256;
            let path = r"C:\guest files\child.exe";
            if api.ends_with('W') {
                let key = data + 512;
                let directory = data + 640;
                emu.maps.write_wide_string(key, "GuestDir");
                emu.maps.write_wide_string(directory, r"C:\guest files");
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "SetEnvironmentVariableW",
                        &[key, directory]
                    ),
                    1
                );
                emu.maps.write_wide_string(directory, "%GuestDir%");
                let width = pointer_size(&emu);
                assert!(write_pointer(&mut emu, data + file + 2 * width, directory));
                emu.maps.write_wide_string(name, r"%GuestDir%\child.exe");
            } else if api.ends_with('A') {
                let directory = data + 640;
                emu.maps.write_string(directory, r"C:\guest files");
                let width = pointer_size(&emu);
                assert!(write_pointer(&mut emu, data + file + 2 * width, directory));
                emu.maps.write_string(name, "child.exe");
            } else {
                emu.maps.write_string(name, path);
            }
            emu.maps.write_dword(data, size);
            let flags = if api.ends_with('W') {
                SEE_MASK_NOCLOSEPROCESS
                    | SEE_MASK_CONNECTNETDRV
                    | SEE_MASK_NOASYNC
                    | SEE_MASK_DOENVSUBST
                    | SEE_MASK_FLAG_NO_UI
            } else {
                SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI
            };
            emu.maps.write_dword(data + 4, flags);
            assert!(write_pointer(&mut emu, data + file, name));
            assert_eq!(call(&mut emu, "shell32.dll", api, &[data]), 1);
            let handle = read_pointer(&emu, data + process).unwrap();
            assert!(read_pointer(&emu, data + instance).unwrap() > 32);
            assert_ne!(handle, 0);
            let child = emu
                .handle_management
                .child_for_handle(handle, false)
                .unwrap();
            assert_eq!(child.image, path);
            assert_eq!(child.command_line, format!("\"{path}\""));
            let start = emu.tick;
            assert_eq!(
                call(&mut emu, "user32.dll", "WaitForInputIdle", &[handle, 2000]),
                WAIT_FAILED
            );
            assert_eq!(emu.get_last_error(), ERROR_NOT_GUI_PROCESS);
            assert_eq!(emu.tick, start);
            assert!(
                emu.handle_management
                    .child_for_handle(handle, false)
                    .unwrap()
                    .pending_image
                    .is_some()
            );
            assert_eq!(
                call(&mut emu, "kernel32.dll", "TerminateProcess", &[handle, 17]),
                1
            );
            assert_eq!(
                call(
                    &mut emu,
                    "kernel32.dll",
                    "WaitForSingleObject",
                    &[handle, 0]
                ),
                WAIT_OBJECT_0
            );
            emu.maps.write_dword(data, size - 1);
            assert_eq!(call(&mut emu, "shell32.dll", api, &[data]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        }
    }
}

#[test]
fn suspended_child_reports_job_membership_and_completion_in_order() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("c");
    fs::create_dir_all(&folder).unwrap();
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_file_api(is64, dir.path());
        fs::write(
            folder.join("child.exe"),
            if is64 {
                helpers::LOADER64
            } else {
                helpers::LOADER32
            },
        )
        .unwrap();
        emu.set_api_mode(ApiMode::Strict);
        let width = pointer_size(&emu);
        let invalid = if is64 { u64::MAX } else { u32::MAX as u64 };
        let port = helpers::call_winapi(
            &mut emu,
            Kernel32::CreateIoCompletionPort,
            &[invalid, 0, 0, 0],
        );
        let job = helpers::call_winapi(&mut emu, Kernel32::CreateJobObjectW, &[0, 0]);
        assert_ne!(job, 0);
        const KEY: u64 = 0xabcdef;
        assert!(write_pointer(&mut emu, data, KEY));
        assert!(write_pointer(&mut emu, data + width, port));
        let class = JOB_OBJECT_ASSOCIATE_COMPLETION_PORT_INFORMATION;
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::SetInformationJobObject,
                &[job, class, data, width]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
        let associate = |emu: &mut Emu| {
            assert_eq!(
                helpers::call_winapi(
                    emu,
                    Kernel32::SetInformationJobObject,
                    &[job, class, data, 2 * width]
                ),
                1
            );
        };
        // Associating an existing member must also report NEW_PROCESS.
        if !is64 {
            associate(&mut emu);
        }
        let startup = data + 0x100;
        let info = data + 0x200;
        let path = data + 0x300;
        let flags = CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP as u64;
        emu.maps.write_wide_string(path, r"C:\child.exe");
        helpers::call_winapi(&mut emu, Kernel32::GetStartupInfoW, &[startup]);
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::CreateProcessW,
                &[path, 0, 0, 0, 0, flags, 0, 0, startup, info]
            ),
            1
        );
        let process = read_pointer(&emu, info).unwrap();
        let thread = read_pointer(&emu, info + width).unwrap();
        let pid = emu.maps.read_dword(info + 2 * width).unwrap() as u64;
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::AssignProcessToJobObject,
                &[job, process]
            ),
            1
        );
        if is64 {
            associate(&mut emu);
        }
        let mut emu = roundtrip_snapshot(&emu);
        assert!(
            emu.handle_management
                .child(pid as u32)
                .unwrap()
                .ignore_ctrl_c
        );
        assert!(emu.handle_management.take_child_image(pid as u32).is_none());
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::IsProcessInJob, &[process, job, data]),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(1));
        let event = |emu: &mut Emu, code, context| {
            assert_eq!(
                helpers::call_winapi(
                    emu,
                    Kernel32::GetQueuedCompletionStatus,
                    &[port, data, data + width, data + 2 * width, 0]
                ),
                1
            );
            assert_eq!(emu.maps.read_dword(data), Some(code));
            assert_eq!(read_pointer(emu, data + width), Some(KEY));
            assert_eq!(read_pointer(emu, data + 2 * width), Some(context));
        };
        event(&mut emu, JOB_OBJECT_MSG_NEW_PROCESS, pid);
        let mut closed = roundtrip_snapshot(&emu);
        let limits = data + 0x400;
        let size = if is64 {
            JOB_OBJECT_EXTENDED_LIMIT_SIZE64
        } else {
            JOB_OBJECT_EXTENDED_LIMIT_SIZE32
        };
        closed.maps.fill_range(limits, 0, size as usize);
        closed.maps.write_dword(
            limits + JOB_OBJECT_LIMIT_FLAGS_OFFSET,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        );
        let config = [
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            limits,
            size as u64,
        ];
        assert_eq!(
            helpers::call_winapi(&mut closed, Kernel32::SetInformationJobObject, &config),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut closed, Kernel32::CloseHandle, &[job]),
            1
        );
        assert!(
            closed
                .handle_management
                .child(pid as u32)
                .unwrap()
                .exit_code
                .is_some()
        );
        event(&mut closed, JOB_OBJECT_MSG_EXIT_PROCESS, pid);
        event(&mut closed, JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO, 0);

        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::ResumeThread, &[thread]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::ResumeThread, &[thread]),
            0
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::TerminateProcess, &[process, 0]),
            1
        );
        let event_args = [CTRL_BREAK_EVENT as u64, pid];
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GenerateConsoleCtrlEvent, &event_args),
            1
        );
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::GenerateConsoleCtrlEvent,
                &[CTRL_BREAK_EVENT as u64, pid + 1]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        event(&mut emu, JOB_OBJECT_MSG_EXIT_PROCESS, pid);
        event(&mut emu, JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO, 0);
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[job]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::IsProcessInJob, &[process, job, data]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn create_process_publishes_separate_child_handles_and_tracks_termination() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("c").join("guest files");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("invalid.exe"), b"not a PE").unwrap();
    for (is64, wide, flags) in iproduct!([false, true], [false, true], [0, NORMAL_PRIORITY_CLASS]) {
        let (mut emu, base) = helpers::prepare_file_api(is64, dir.path());
        let child = if is64 {
            helpers::LOADER64
        } else {
            helpers::LOADER32
        };
        fs::write(folder.join("child.exe"), child).unwrap();
        emu.cfg.cwd_path = r"C:\guest files".into();
        emu.set_api_mode(ApiMode::Strict);
        let startup = base + 0x200;
        let output = base + 0x300;
        let status = base + 0x400;
        let width = pointer_size(&emu);
        helpers::call_winapi(&mut emu, Kernel32::GetStartupInfoW, &[startup]);
        // Ordinary STARTUPINFO is readable even when its caller left cb at zero.
        emu.maps.write_dword(startup, 0);
        let create = |emu: &mut Emu, name: &str, info: u64| {
            if wide {
                emu.maps.write_wide_string(base, name);
            } else {
                emu.maps.write_string(base, name);
            }
            let args = [0, base, 0, 0, 0, flags as u64, 0, 0, startup, info];
            call(
                emu,
                "kernelbase.dll",
                if wide {
                    "CreateProcessW"
                } else {
                    "CreateProcessA"
                },
                &args,
            )
        };
        let truncated = base + PAGE_SIZE - width;
        let api = if wide {
            Kernel32::CreateProcessW
        } else {
            Kernel32::CreateProcessA
        };
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                api,
                &[0, base, 0, 0, 0, 0, 0, 0, truncated, output]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(create(&mut emu, "missing.exe", output), 0);
        assert_eq!(emu.get_last_error(), ERROR_FILE_NOT_FOUND);
        assert_eq!(create(&mut emu, "invalid.exe", output), 0);
        assert_eq!(emu.get_last_error(), ERROR_BAD_EXE_FORMAT);
        let command = r#""C:\guest files\child.exe" "two words""#;
        assert_eq!(create(&mut emu, command, base + PAGE_SIZE - width), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(create(&mut emu, command, output), 1);
        let process = read_pointer(&emu, output).unwrap();
        let thread = read_pointer(&emu, output + width).unwrap();
        let pid = emu.maps.read_dword(output + 2 * width).unwrap() as u64;
        let tid = emu.maps.read_dword(output + 2 * width + 4).unwrap() as u64;
        assert_ne!(process, thread);
        assert_ne!(
            pid,
            helpers::call_winapi(&mut emu, Kernel32::GetCurrentProcessId, &[])
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GetProcessId, &[process]),
            pid
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GetProcessIdOfThread, &[thread]),
            pid
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::GetThreadId, &[thread]),
            tid
        );
        let mut emu = roundtrip_snapshot(&emu);
        let path = base + 0x500;
        emu.maps.write_dword(status, MAX_PATH as u32);
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::QueryFullProcessImageNameW,
                &[process, 0, path, status]
            ),
            1
        );
        assert_eq!(emu.maps.read_wide_string(path), r"C:\guest files\child.exe");
        let child = emu.handle_management.child(pid as u32).unwrap();
        assert_eq!(child.command_line, command);
        assert_eq!(child.directory, r"C:\guest files");
        // An exhausted instruction budget must not create a successful exit.
        let mut blocked = roundtrip_snapshot(&emu);
        blocked.cfg.max_instructions = Some(1);
        blocked.set_api_mode(ApiMode::Strict);
        helpers::with_winapi_args(
            &mut blocked,
            |emu| Kernel32::WaitForSingleObject.invoke(emu),
            &[process, 100],
        );
        assert!(blocked.api_stopped());
        assert_eq!(
            blocked
                .handle_management
                .child(pid as u32)
                .unwrap()
                .exit_code,
            None
        );
        assert!(blocked.instruction_count <= 1);

        let handles = base + 0x100;
        assert!(write_pointer(&mut emu, handles, process));
        assert!(write_pointer(&mut emu, handles + width, thread));
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::WaitForMultipleObjects,
                &[2, handles, 1, 0]
            ),
            WAIT_TIMEOUT
        );
        for (handle, query) in [
            (process, Kernel32::GetExitCodeProcess),
            (thread, Kernel32::GetExitCodeThread),
        ] {
            assert_eq!(helpers::call_winapi(&mut emu, query, &[handle, status]), 1);
            assert_eq!(emu.maps.read_dword(status), Some(STATUS_PENDING as u32));
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::WaitForSingleObject, &[handle, 0]),
                WAIT_TIMEOUT
            );
        }
        let times = base + 0x800;
        let query_times = |emu: &mut Emu, library: &str| {
            let outputs = [times, times + 8, times + 16, times + 24];
            let [created, exited, kernel, user] = outputs;
            let fields = [process, created, exited, kernel, user];
            assert_eq!(call(emu, library, "GetProcessTimes", &fields), 1);
            outputs.map(|ptr| emu.maps.read_qword(ptr).unwrap())
        };
        let [created, exited, kernel, user] = query_times(&mut emu, "kernelbase.dll");
        assert_ne!(created, 0);
        assert_eq!([exited, kernel, user], [0; 3]);
        emu.account_guest_instructions(100);
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::TerminateProcess, &[process, 37]),
            1
        );
        let [start, end, kernel, user] = query_times(&mut emu, "kernel32.dll");
        assert_eq!(start, created);
        assert!(end > start);
        assert_eq!([kernel, user], [0; 2]);
        emu.account_guest_instructions(200);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            query_times(&mut emu, "kernelbase.dll"),
            [start, end, kernel, user]
        );
        emu.maps.write_qword(times, u64::MAX);
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "GetProcessTimes",
                &[process, times, times + 8, times + 16, 0]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.maps.read_qword(times), Some(u64::MAX));
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                Kernel32::WaitForMultipleObjects,
                &[2, handles, 1, 0]
            ),
            WAIT_OBJECT_0
        );
        for (handle, query) in [
            (process, Kernel32::GetExitCodeProcess),
            (thread, Kernel32::GetExitCodeThread),
        ] {
            assert_eq!(helpers::call_winapi(&mut emu, query, &[handle, status]), 1);
            assert_eq!(emu.maps.read_dword(status), Some(37));
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::WaitForSingleObject, &[handle, 0]),
                WAIT_OBJECT_0
            );
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[handle]),
                1
            );
        }
        assert!(emu.handle_management.child(pid as u32).is_none());
        assert!(!emu.process_terminated);
        assert!(!emu.api_policy.stopped());
    }
}

#[test]
fn create_process_inherits_selected_handle_types_and_a_private_environment() {
    const FLAGS32: u64 = 44;
    const FLAGS64: u64 = 60;
    let dir = tempdir().unwrap();
    let folder = dir.path().join("c").join("work");
    fs::create_dir_all(&folder).unwrap();
    for (is64, extended) in iproduct!([false, true], [false, true]) {
        let (mut emu, base) = helpers::prepare_file_api(is64, dir.path());
        fs::write(
            folder.join("child.exe"),
            if is64 {
                helpers::LOADER64
            } else {
                helpers::LOADER32
            },
        )
        .unwrap();
        let startup = base + 0x100;
        let info = base + 0x200;
        let env = base + 0x300;
        let cwd = base + 0x400;
        let width = pointer_size(&emu);
        helpers::call_winapi(&mut emu, Kernel32::GetStartupInfoW, &[startup]);
        let size = emu.maps.read_dword(startup).unwrap() as u64;
        emu.maps.write_dword(
            startup + if is64 { FLAGS64 } else { FLAGS32 },
            STARTF_USESTDHANDLES,
        );
        let process = helpers::call_winapi(&mut emu, Kernel32::GetCurrentProcess, &[]);
        let mut handles = [0; 3];
        let first = startup + size - handles.len() as u64 * width;
        for (index, selector) in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .enumerate()
        {
            let stream = helpers::call_winapi(&mut emu, Kernel32::GetStdHandle, &[selector as u64]);
            let slot = first + index as u64 * width;
            let args = [
                process,
                stream,
                process,
                slot,
                0,
                1,
                DUPLICATE_SAME_ACCESS as u64,
            ];
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::DuplicateHandle, &args),
                1
            );
            handles[index] = read_pointer(&emu, slot).unwrap();
        }
        emu.maps.write_wide_string(base, r"C:\work\child.exe");
        emu.maps.write_wide_string(cwd, r"C:\work");
        emu.maps.write_wide_string(env, "MODE=guest\0");
        let list = base + 0x500;
        let size_out = base + 0x600;
        let parent_copy = [
            process,
            process,
            process,
            size_out,
            0,
            1,
            DUPLICATE_SAME_ACCESS as u64,
        ];
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::DuplicateHandle, &parent_copy),
            1
        );
        let copied = read_pointer(&emu, size_out).unwrap();
        let parent_id = emu.handle_management.process_handle_id(copied).unwrap();
        let access = emu.handle_management.process_access(copied).unwrap();
        // STARTF_USESTDHANDLES can contain a valid handle of a different type.
        if !extended {
            handles[2] = copied;
            assert!(write_pointer(&mut emu, first + 2 * width, copied));
        }
        let mut flags = CREATE_UNICODE_ENVIRONMENT;
        if extended {
            let init = "InitializeProcThreadAttributeList";
            let update = "UpdateProcThreadAttribute";
            let kernel = "kernel32.dll";
            let kb = "kernelbase.dll";
            assert_eq!(call(&mut emu, kb, init, &[0, 2, 0, size_out]), 0);
            assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(
                read_pointer(&emu, size_out),
                Some(if is64 { 72 } else { 44 })
            );
            assert_eq!(call(&mut emu, kernel, init, &[list, 2, 0, size_out]), 1);
            let mut fields = [list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, first, 1, 0, 0];
            assert_eq!(call(&mut emu, kb, update, &fields), 0);
            assert_eq!(emu.get_last_error(), ERROR_BAD_LENGTH);
            fields[4] = handles.len() as u64 * width;
            assert_eq!(call(&mut emu, kb, update, &fields), 1);
            assert_eq!(call(&mut emu, kernel, update, &fields), 0);
            assert_eq!(emu.get_last_error(), ERROR_OBJECT_NAME_EXISTS);
            // Extra inheritable handles are deliberately absent from the list.
            let extra = [
                process,
                handles[0],
                process,
                size_out,
                0,
                1,
                DUPLICATE_SAME_ACCESS as u64,
            ];
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::DuplicateHandle, &extra),
                1
            );
            assert!(write_pointer(&mut emu, startup + size, list));
            emu.maps.write_dword(startup, (size + width) as u32);
            flags |= EXTENDED_STARTUPINFO_PRESENT;
        }
        let args = [base, 0, 0, 0, 1, flags as u64, env, cwd, startup, info];
        assert_eq!(
            helpers::call_winapi(&mut emu, Kernel32::CreateProcessW, &args),
            1
        );
        if extended {
            call(
                &mut emu,
                "kernelbase.dll",
                "DeleteProcThreadAttributeList",
                &[list],
            );
        }
        let pid = emu.maps.read_dword(info + 2 * width).unwrap();
        emu.maps.write_wide_string(env, "MODE=other\0");
        for handle in handles {
            assert_eq!(
                helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[handle]),
                1
            );
        }
        let emu = roundtrip_snapshot(&emu);
        let child = emu.handle_management.child(pid).unwrap();
        assert_eq!(child.standard_handles, Some(handles));
        assert_eq!(child.inherited.len(), if extended { 3 } else { 4 });
        let mut inherited = HandleManagement::new();
        inherited.install_inherited_handles(child);
        assert_eq!(inherited.console(handles[0]).unwrap().0, STD_INPUT_HANDLE);
        if extended {
            assert!(!inherited.contains_handle(copied));
        } else {
            assert_eq!(inherited.process_handle_id(copied), Some(parent_id));
            assert_eq!(inherited.process_access(copied), Some(access));
            assert_eq!(inherited.handle_attributes(copied), Some(OBJ_INHERIT));
            assert!(inherited.console(copied).is_none());
        }
        let name: Vec<_> = "MODE".encode_utf16().collect();
        let value = child.environment.get(&name).unwrap();
        assert_eq!(String::from_utf16(value).unwrap(), "guest");
        assert_eq!(child.directory, r"C:\work");
    }
}
