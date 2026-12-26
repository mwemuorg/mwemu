use std::thread;
use std::time::Duration;

use iced_x86::{Code, Encoder, Instruction, MemoryOperand, Register};
use itertools::iproduct;
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::{IMAGE_DIRECTORY_ENTRY_TLS, PE64};

use crate::arch::OperatingSystem;
use crate::arch::aarch64::context::ContextArm64;
use crate::context::context32::Context32;
use crate::context::context64::Context64;
use crate::emu::Emu;
use crate::exception::handlers;
use crate::exception::types::ExceptionType;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::serialization::Serialization;
use crate::serialization::native::NativeSnapshotV5;
use crate::tests::helpers::{self, call_winapi_export as call, prepare_winapi, roundtrip_snapshot};
use crate::threading::context::ThreadContext;
use crate::threading::scheduler::ThreadScheduler;
use crate::winapi::catalog::Kernel32;
use crate::winapi::common::memory::{read_pointer, write_pointer};
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::SYNCHRONIZE;
use crate::windows::constants::system::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INIT_ONCE_ASYNC, INIT_ONCE_CHECK_ONLY,
    INIT_ONCE_INIT_FAILED, TIMER_MODIFY_STATE, TIMER2_ATTRIBUTE_NO_WAKE,
};
use crate::windows::constants::time::FILETIME_TICKS_PER_MILLISECOND;
use crate::windows::structures::{TEB, TEB64};
use crate::{emu_aarch64, emu32, emu64};

#[test]
fn threading_disabled_by_default() {
    let emu = emu64();

    assert!(
        !emu.is_threading_enabled(),
        "Threading should be disabled by default"
    );
}

#[test]
fn enable_threading() {
    let mut emu = emu64();

    emu.enable_threading(true);

    assert!(
        emu.is_threading_enabled(),
        "Threading should be enabled after enable_threading(true)"
    );
    assert!(
        emu.cfg.enable_threading,
        "Config should reflect threading enabled"
    );
}

#[test]
fn disable_threading() {
    let mut emu = emu64();

    // First enable it
    emu.enable_threading(true);
    assert!(emu.is_threading_enabled(), "Threading should be enabled");

    // Then disable it
    emu.enable_threading(false);

    assert!(
        !emu.is_threading_enabled(),
        "Threading should be disabled after enable_threading(false)"
    );
    assert!(
        !emu.cfg.enable_threading,
        "Config should reflect threading disabled"
    );
}

#[test]
fn threading_toggle() {
    let mut emu = emu64();

    // Test multiple toggles
    emu.enable_threading(true);
    assert!(emu.is_threading_enabled());

    emu.enable_threading(false);
    assert!(!emu.is_threading_enabled());

    emu.enable_threading(true);
    assert!(emu.is_threading_enabled());

    emu.enable_threading(false);
    assert!(!emu.is_threading_enabled());
}

#[test]
fn threading_state_32bit() {
    let mut emu = emu32();

    assert!(
        !emu.is_threading_enabled(),
        "32-bit emulator should have threading disabled by default"
    );

    emu.enable_threading(true);
    assert!(
        emu.is_threading_enabled(),
        "32-bit emulator should support threading"
    );
}

#[test]
fn threading_state_64bit() {
    let mut emu = emu64();

    assert!(
        !emu.is_threading_enabled(),
        "64-bit emulator should have threading disabled by default"
    );

    emu.enable_threading(true);
    assert!(
        emu.is_threading_enabled(),
        "64-bit emulator should support threading"
    );
}

#[test]
fn threading_idempotent_enable() {
    let mut emu = emu64();

    // Enable multiple times
    emu.enable_threading(true);
    emu.enable_threading(true);
    emu.enable_threading(true);

    assert!(
        emu.is_threading_enabled(),
        "Threading should remain enabled"
    );
}

#[test]
fn threading_idempotent_disable() {
    let mut emu = emu64();

    // Disable multiple times (already disabled by default)
    emu.enable_threading(false);
    emu.enable_threading(false);
    emu.enable_threading(false);

    assert!(
        !emu.is_threading_enabled(),
        "Threading should remain disabled"
    );
}

#[test]
fn sleeping_threads_wake_in_deadline_order_on_guest_time() {
    fn replay(is64: bool, host_pause: Duration, restore: bool) -> (u64, u64, u64) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.enable_threading(true);
        let code = 0x600000;
        emu.maps
            .create_map("clock_probe", code, 0x1000, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        // Both guests use EBX/RBX for the shared byte. The worker stores 1 and reads
        // RDTSC. The parent loads that byte into ECX and reads RDTSCP.
        emu.maps.write_bytes(code, &[0xc6, 0x03, 1, 0x0f, 0x31]);
        let parent = code + 16;
        emu.maps
            .write_bytes(parent, &[0x0f, 0xb6, 0x0b, 0x0f, 0x01, 0xf9]);
        let library = "kernel32.dll";
        assert_ne!(
            call(&mut emu, library, "CreateThread", &[0, 0, code, 0, 0, 0]),
            0
        );
        emu.regs_mut().rip = parent;
        emu.regs_mut().rbx = data;
        call(&mut emu, library, "Sleep", &[20]);
        assert_eq!(emu.tick, 0, "the worker can run while its parent sleeps");
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.current_thread_id, 1);
        emu.regs_mut().rbx = data;
        call(&mut emu, library, "Sleep", &[5]);
        thread::sleep(host_pause);
        assert!(emu.step());
        assert_eq!((emu.current_thread_id, emu.tick), (1, 5));
        if restore {
            emu = roundtrip_snapshot(&emu);
        }
        assert!(emu.step());
        let worker_tsc = (emu.regs().rdx << 32) | emu.regs().rax;
        call(&mut emu, library, "Sleep", &[100]);
        assert!(emu.step());
        assert_eq!((emu.current_thread_id, emu.tick), (0, 20));
        assert_eq!(emu.regs().rcx, 1, "parent observed the worker's write");
        assert!(emu.step());
        let parent_tsc = (emu.regs().rdx << 32) | emu.regs().rax;
        assert_ne!(
            call(&mut emu, library, "QueryPerformanceCounter", &[data + 8]),
            0
        );
        let qpc = emu.maps.read_qword(data + 8).unwrap();
        assert_eq!(worker_tsc, 5_002_000);
        assert_eq!(parent_tsc, 20_002_000);
        assert_eq!(parent_tsc / 100, qpc);
        (worker_tsc, parent_tsc, qpc)
    }

    for is64 in [false, true] {
        let baseline = replay(is64, Duration::ZERO, false);
        assert_eq!(replay(is64, Duration::from_millis(25), false), baseline);
        assert_eq!(replay(is64, Duration::ZERO, true), baseline);
    }
}

#[test]
fn busy_worker_advances_time_until_its_parent_is_runnable() {
    let (mut emu, data) = helpers::prepare_winapi(true);
    let dll = "kernel32.dll";
    let event = call(&mut emu, dll, "CreateEventW", &[0, 0, 0, 0]);
    assert_ne!(event, 0);
    assert_eq!(
        call(&mut emu, dll, "WaitForSingleObject", &[event, 7]),
        WAIT_TIMEOUT
    );
    assert_eq!(emu.tick, 7);

    let code = 0x600000;
    emu.maps
        .create_map("busy_worker", code, 0x1000, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    // inc dword ptr [rcx]; jmp back to inc. CreateThread passes data in RCX.
    emu.maps.write_bytes(code, &[0xff, 0x01, 0xeb, 0xfc]);
    emu.enable_threading(true);
    assert_ne!(
        call(&mut emu, dll, "CreateThread", &[0, 0, code, data, 0, 0]),
        0
    );
    let parent = code + 16;
    emu.set_pc(parent);
    call(&mut emu, dll, "Sleep", &[2]);
    emu.max_pos = Some(3_000);
    assert_eq!(emu.run(Some(parent)).unwrap(), parent);
    assert_eq!((emu.current_thread_id, emu.tick), (0, 9));
    assert_eq!(emu.maps.read_dword(data), Some(1_000));
}

#[test]
fn windows_thread_creation_prepares_stack_and_preserves_parent() {
    for (is_64, library, size) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [0, 0x2345]
    ) {
        let mut emu = if is_64 { emu64() } else { emu32() };
        emu.cfg.console_enabled = false;
        let output = 0x500000;
        emu.maps
            .create_map("thread_output", output, 0x1000, Permission::READ_WRITE)
            .unwrap();
        emu.regs_mut().rbx = 0x1234;
        let handle = helpers::call_winapi_export(
            &mut emu,
            library,
            "CreateThread",
            &[0, size, 0x600000, 0x9876, CREATE_SUSPENDED, output],
        );
        assert_ne!(handle, 0, "{library}, x64={is_64}");
        assert_eq!(emu.current_thread_id, 0);
        assert_eq!(emu.regs().rbx, 0x1234);
        assert_eq!(emu.threads.len(), 2);
        let child = &emu.threads[1];
        let regs = child.regs_x86();
        assert!(child.suspended);
        assert_eq!(child.handle, handle);
        assert_eq!(emu.maps.read_dword(output), Some(child.id as u32));
        assert_eq!(regs.rip, 0x600000);
        assert!(emu.maps.validate_write_range(regs.rsp - 16, 16));
        if is_64 {
            assert_eq!(regs.rsp % 16, 8);
            assert_eq!(emu.maps.read_qword(regs.rsp), Some(RETURN_THREAD as u64));
            assert_eq!(regs.rcx, 0x9876);
            assert!(emu.maps.validate_write_range(regs.rsp + 8, 32));
        } else {
            assert_eq!(emu.maps.read_dword(regs.rsp), Some(RETURN_THREAD));
            assert_eq!(emu.maps.read_dword(regs.rsp + 4), Some(0x9876));
            emu.current_thread_id = 1;
            assert_eq!(emu.seh(), EXCEPTION_CHAIN_END as u64);
            emu.current_thread_id = 0;
        }
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "ResumeThread", &[handle]),
            1
        );
        assert!(!emu.threads[1].suspended);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "ResumeThread", &[handle]),
            0
        );
    }
}

#[test]
fn arm64_thread_starts_with_a_private_teb_and_returns_a_dword() {
    const RET: u32 = 0xd65f_03c0;
    const ARGUMENT: u64 = 0x1_0000_002a;
    let mut emu = emu_aarch64();
    emu.set_os(OperatingSystem::Windows);
    emu.load_code_bytes(&RET.to_le_bytes()).unwrap();
    let entry = emu.pc();
    emu.regs_aarch64_mut().x[..6].copy_from_slice(&[0, 0, entry, ARGUMENT, 0, 0]);
    helpers::invoke_winapi_export(&mut emu, "kernel32.dll", "CreateThread");
    let handle = emu.regs_aarch64().x[0];
    assert_ne!(handle, 0);
    assert_eq!(emu.current_thread_id, 0);
    let child = &emu.threads[1];
    let regs = child.regs_aarch64();
    assert_eq!(child.handle, handle);
    assert_eq!(regs.pc, entry);
    assert_eq!(regs.sp % 16, 0);
    assert!(emu.maps.validate_write_range(regs.sp - 16, 16));
    assert_eq!(regs.x[0], ARGUMENT);
    assert_ne!(child.windows.teb, 0);
    assert_eq!(regs.x[18], child.windows.teb);
    assert_ne!(regs.x[18], emu.regs_aarch64().x[18]);
    assert_eq!(regs.x[30], RETURN_THREAD as u64);
    emu.current_thread_id = 1;
    assert!(emu.step());
    assert_eq!(emu.current_thread().exit_value, Some(42));
    assert_eq!(emu.threads[0].exit_value, None);
}

#[test]
fn windows_thread_creation_failure_does_not_publish_a_thread() {
    for is_64 in [false, true] {
        let mut emu = if is_64 { emu64() } else { emu32() };
        emu.cfg.console_enabled = false;
        for (size, flags, output, error) in [
            (0, CREATE_SUSPENDED, 1, ERROR_NOACCESS),
            (0, 2, 0, ERROR_INVALID_PARAMETER),
            (u32::MAX as u64, 0, 0, ERROR_NOT_ENOUGH_MEMORY),
        ] {
            let result = helpers::call_winapi_export(
                &mut emu,
                "kernel32.dll",
                "CreateThread",
                &[0, size, 0x600000, 0, flags, output],
            );
            assert_eq!(result, 0);
            assert_eq!(emu.get_last_error(), error);
            assert_eq!(emu.threads.len(), 1);
        }
    }
}

#[test]
fn secondary_threads_start_with_the_image_tls_template() {
    const INITIAL: u32 = 123;
    const PARENT: u32 = 456;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let source = data + 256;
        let parent_data = data + 512;
        let parent_vector = data + 768;
        let parent_teb = data + PAGE_SIZE;
        emu.maps
            .create_map(
                "parent_teb",
                parent_teb,
                4 * PAGE_SIZE,
                Permission::READ_WRITE,
            )
            .unwrap();
        emu.base = data;
        let (pointer_offset, width, offset, preferred) = if is64 {
            let mut image = PE64::parse("test", helpers::LOADER64).unwrap();
            let section = &image.sect_hdr[0];
            image.opt.data_directory[IMAGE_DIRECTORY_ENTRY_TLS].virtual_address =
                section.virtual_address;
            let file = section.pointer_to_raw_data as usize;
            let base = image.opt.image_base;
            emu.pe64 = Some(image);
            (TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET, 8, file, base)
        } else {
            let mut image = PE32::parse("test", helpers::LOADER32).unwrap();
            let section = &image.sect_hdr[0];
            image.opt.data_directory[IMAGE_DIRECTORY_ENTRY_TLS].virtual_address =
                section.virtual_address;
            let file = section.pointer_to_raw_data as usize;
            let base = image.opt.image_base as u64;
            emu.pe32 = Some(image);
            (TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET, 4, file, base)
        };
        let mut raw = if is64 {
            helpers::LOADER64
        } else {
            helpers::LOADER32
        }
        .to_vec();
        let start = preferred + source - data;
        let directory = &mut raw[offset..offset + 4 * width + 8];
        directory.fill(0);
        directory[..width].copy_from_slice(&start.to_le_bytes()[..width]);
        directory[width..2 * width].copy_from_slice(&(start + 4).to_le_bytes()[..width]);
        directory[4 * width..4 * width + 4].copy_from_slice(&4u32.to_le_bytes());
        if is64 {
            emu.pe64_raw = Some(raw);
        } else {
            emu.pe32_raw = Some(raw);
        }
        assert!(emu.maps.write_dword(source, INITIAL));
        assert!(emu.maps.write_dword(parent_data, PARENT));
        assert!(write_pointer(&mut emu, parent_vector, parent_data));
        assert!(write_pointer(
            &mut emu,
            parent_teb + pointer_offset,
            parent_vector
        ));
        emu.current_thread_mut().windows.teb = parent_teb;
        for index in 1..=2 {
            let handle = call(
                &mut emu,
                "kernel32.dll",
                "CreateThread",
                &[0, 0, 0x600000, 0, CREATE_SUSPENDED, 0],
            );
            assert_ne!(handle, 0);
            let vector =
                read_pointer(&emu, emu.threads[index].windows.teb + pointer_offset).unwrap();
            assert_ne!(vector, parent_vector);
            let child = emu.threads[index].windows.teb;
            let (stack, slot) = if emu.cfg.arch.is_64bits() {
                (
                    child + 0x290,
                    child + TEB64::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,
                )
            } else {
                (
                    child + 0x184,
                    child + TEB::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,
                )
            };
            assert_eq!(read_pointer(&emu, slot), Some(stack));
            assert_eq!(read_pointer(&emu, stack), Some(0));
            let tls = read_pointer(&emu, vector).unwrap();
            assert_eq!(emu.maps.read_qword(tls), Some(INITIAL as u64));
            assert!(emu.maps.write_qword(tls, u64::MAX));
            assert_eq!(emu.maps.read_dword(parent_data), Some(PARENT));
        }
    }
}

#[test]
fn windows_thread_creation_rejects_an_incomplete_parent_teb() {
    for is_64 in [false, true] {
        let (mut emu, output) = prepare_winapi(is_64);
        let invalid =
            emu.maps.get_mem_by_addr(output).unwrap().get_bottom() - size_of::<u32>() as u64;
        emu.current_thread_mut().windows.teb = invalid;
        assert!(emu.maps.write_dword(output, u32::MAX));
        let handle = call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, 0x600000, 0, 0, output],
        );
        assert_eq!(handle, 0, "is_64={is_64}");
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.threads.len(), 1);
        assert_eq!(emu.maps.read_dword(output), Some(u32::MAX));
    }
}

#[test]
fn windows_thread_context_targets_the_handle_and_selected_registers() {
    for (is_64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let mut emu = if is_64 { emu64() } else { emu32() };
        emu.cfg.console_enabled = false;
        let address = 0x500000;
        emu.maps
            .create_map("context", address, 0x1000, Permission::READ_WRITE)
            .unwrap();
        let handle = helpers::call_winapi_export(
            &mut emu,
            library,
            "CreateThread",
            &[0, 0, 0x600000, 0, CREATE_SUSPENDED, 0],
        );
        let mut regs = *emu.threads[1].regs_x86();
        let original_sp = regs.rsp;
        regs.rbx = 0x123456;
        regs.rsp = 0;
        regs.rip = 0;
        let (flags_offset, integer, control) = if is_64 {
            Context64::new(&regs).save(address, &mut emu.maps);
            (Context64::FLAGS_OFFSET, CONTEXT_INTEGER, CONTEXT_CONTROL)
        } else {
            Context32::new(&regs).save(address as u32, &mut emu.maps);
            (
                Context32::FLAGS_OFFSET,
                WOW64_CONTEXT_INTEGER,
                WOW64_CONTEXT_CONTROL,
            )
        };
        emu.maps.write_dword(address + flags_offset, integer);
        emu.regs_mut().rbx = 0x777;
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SetThreadContext", &[handle, address]),
            1
        );
        assert_eq!(emu.regs().rbx, 0x777);
        assert_eq!(emu.threads[1].regs_x86().rbx, 0x123456);
        assert_eq!(emu.threads[1].regs_x86().rsp, original_sp);
        assert_eq!(emu.threads[1].regs_x86().rip, 0x600000);
        emu.maps
            .write_dword(address + flags_offset, integer | control);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadContext", &[handle, address]),
            1
        );
        if is_64 {
            let mut saved = Context64::new(&regs);
            saved.load(address, &mut emu.maps);
            saved.sync(&mut regs);
        } else {
            let mut saved = Context32::new(&regs);
            saved.load(address as u32, &mut emu.maps);
            saved.sync(&mut regs);
        }
        assert_eq!(regs.rsp, original_sp);
        assert_eq!(regs.rbx, 0x123456);
        if !is_64 {
            const DR0_OFFSET: u64 = 4;
            const DR7_OFFSET: u64 = 24;
            emu.maps
                .write_dword(address + flags_offset, WOW64_CONTEXT_DEBUG_REGISTERS);
            emu.maps.write_dword(address + DR0_OFFSET, 0x600100);
            emu.maps.write_dword(address + DR7_OFFSET, 1);
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    library,
                    "SetThreadContext",
                    &[handle, address]
                ),
                1
            );
            assert_eq!(emu.threads[1].regs_x86().dr0, 0x600100);
            assert_eq!(emu.threads[1].regs_x86().dr7, 1);
            assert_eq!(emu.regs().dr7, 0);
            emu.maps.write_dword(address + DR0_OFFSET, 0);
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    library,
                    "GetThreadContext",
                    &[handle, address]
                ),
                1
            );
            assert_eq!(emu.maps.read_dword(address + DR0_OFFSET), Some(0x600100));
        }
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SetThreadContext", &[0, address]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn free_library_and_exit_thread_keeps_the_process_image_loaded() {
    for is64 in [false, true] {
        let (mut emu, image) = prepare_winapi(is64);
        emu.base = image;
        emu.enable_threading(true);
        assert_ne!(
            call(
                &mut emu,
                "kernel32.dll",
                "CreateThread",
                &[0, 0, image, 0, 0, 0]
            ),
            0
        );
        assert!(ThreadScheduler::switch_to_thread(&mut emu, 1));
        call(
            &mut emu,
            "kernel32.dll",
            "FreeLibraryAndExitThread",
            &[image, 123],
        );
        assert_eq!(emu.threads[1].exit_value, Some(123));
        assert_eq!(emu.threads[0].exit_value, None);
        assert!(!emu.process_terminated);
        assert!(emu.maps.is_mapped(image));
    }
}

#[test]
fn windows_thread_return_finishes_only_the_child() {
    for is_64 in [false, true] {
        let mut emu = if is_64 { emu64() } else { emu32() };
        emu.enable_threading(true);
        emu.cfg.console_enabled = false;
        let code = 0x600000;
        emu.maps
            .create_map("thread_code", code, 0x1000, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        // mov eax, 42; ret (the x86 callback also removes its argument).
        let bytes: &[u8] = if is_64 {
            &[0xb8, 42, 0, 0, 0, 0xc3]
        } else {
            &[0xb8, 42, 0, 0, 0, 0xc2, 4, 0]
        };
        emu.maps.write_bytes(code, bytes);
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, code, 0, 0, 0],
        );
        assert!(ThreadScheduler::execute_thread_instruction(&mut emu, 1));
        assert!(ThreadScheduler::execute_thread_instruction(&mut emu, 1));
        assert_eq!(emu.threads[1].exit_value, Some(42));
        assert_eq!(emu.threads[0].exit_value, None);
    }
}

#[test]
fn native_tls_reports_status_and_shares_slots_with_win32() {
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        let value = if is64 { 0x1_1234_5678 } else { 0x1234_5678 };
        let first = call(&mut emu, "kernel32.dll", "TlsAlloc", &[]);
        assert_ne!(first, 0);
        emu.set_last_error(ERROR_ACCESS_DENIED);
        assert!(emu.maps.write_qword(output, u64::MAX));
        assert_eq!(
            call(&mut emu, "ntdll.dll", "RtlTlsAlloc", &[output]),
            STATUS_SUCCESS
        );
        let index = emu.maps.read_dword(output).unwrap() as u64;
        assert_ne!(index, first);
        assert_eq!(emu.maps.read_dword(output + 4), Some(u32::MAX));
        assert_eq!(
            call(&mut emu, "ntdll.dll", "RtlTlsSetValue", &[index, value]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "TlsGetValue", &[index]),
            value
        );
        assert_eq!(call(&mut emu, "kernel32.dll", "TlsGetValue", &[first]), 0);

        emu.set_last_error(ERROR_ACCESS_DENIED);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "RtlTlsFree", &[index]),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut emu, "ntdll.dll", "RtlTlsFree", &[index]),
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlTlsSetValue",
                &[u32::MAX as u64, value]
            ),
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(call(&mut emu, "kernel32.dll", "TlsAlloc", &[]), index);
        assert_eq!(call(&mut emu, "kernel32.dll", "TlsGetValue", &[index]), 0);
        assert!(emu.api_policy.last_outcome.is_none());
    }
}

#[test]
fn ntdll_slist_gateway_clears_only_the_guest_header() {
    const HEADER32_SIZE: u64 = 8;
    const HEADER64_SIZE: u64 = 16;
    const CANARY: u8 = 0xa5;
    for (is64, header_size) in [(false, HEADER32_SIZE), (true, HEADER64_SIZE)] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let header = data + HEADER64_SIZE;
        assert!(
            emu.maps
                .fill_range(header - 1, CANARY, (header_size + 2) as usize)
        );
        helpers::call_winapi_export(&mut emu, "ntdll.dll", "RtlInitializeSListHead", &[header]);
        assert_eq!(emu.maps.read_byte(header - 1), Some(CANARY));
        assert_eq!(emu.maps.read_byte(header + header_size), Some(CANARY));
        for offset in 0..header_size {
            assert_eq!(emu.maps.read_byte(header + offset), Some(0));
        }
        assert!(emu.api_policy.last_outcome.is_none());
    }
}

#[test]
fn windows_thread_identity_and_suspend_counts_share_handles_and_survive_snapshots() {
    for (is64, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let parent = emu.current_thread().id;
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetCurrentThreadId", &[]),
            parent
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadId", &[NT_CURRENT_THREAD]),
            parent
        );
        let thread = helpers::call_winapi_export(
            &mut emu,
            library,
            "CreateThread",
            &[0, 0, 0x600000, 0, CREATE_SUSPENDED, 0],
        );
        let child = emu.threads[1].id;
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadId", &[thread]),
            child
        );
        let opened = helpers::call_winapi_export(&mut emu, library, "OpenThread", &[0, 0, child]);
        assert_ne!(opened, 0);
        assert_ne!(opened, thread);
        emu.set_last_error(ERROR_ACCESS_DENIED);
        for (api, expected, suspended) in [
            ("SuspendThread", 1, true),
            ("SuspendThread", 2, true),
            ("ResumeThread", 3, true),
            ("ResumeThread", 2, true),
        ] {
            assert_eq!(
                helpers::call_winapi_export(&mut emu, library, api, &[opened]),
                expected
            );
            assert_eq!(emu.threads[1].suspended, suspended);
            assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        }
        emu = roundtrip_snapshot(&emu);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadId", &[opened]),
            child
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "ResumeThread", &[thread]),
            1
        );
        assert!(!emu.threads[1].suspended);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "ResumeThread", &[opened]),
            0
        );
        emu.threads[1].windows.suspend_count = MAXIMUM_SUSPEND_COUNT;
        emu.threads[1].suspended = true;
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "SuspendThread", &[thread]),
            u32::MAX as u64
        );
        assert_eq!(emu.get_last_error(), ERROR_SIGNAL_REFUSED);
        assert_eq!(emu.threads[1].windows.suspend_count, MAXIMUM_SUSPEND_COUNT);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "CloseHandle", &[opened]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadId", &[opened]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "GetThreadId", &[thread]),
            child
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "OpenThread", &[0, 0, 0]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
    }
}

#[test]
fn rtl_get_current_peb_reads_the_active_teb_at_guest_pointer_width() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let offset = if is64 {
            TEB64::PROCESS_ENVIRONMENT_BLOCK_OFFSET
        } else {
            TEB::PROCESS_ENVIRONMENT_BLOCK_OFFSET
        };
        let teb = 0x700000;
        emu.maps
            .create_map("teb", teb, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        let other = teb + PAGE_SIZE;
        emu.maps
            .create_map("other_teb", other, PAGE_SIZE, Permission::READ_WRITE)
            .unwrap();
        for (address, value) in [
            (teb, 0x400000),
            (other, if is64 { 0x1_4000_0000 } else { 0x500000 }),
        ] {
            emu.current_thread_mut().windows.teb = address;
            assert!(write_pointer(&mut emu, address + offset, value));
            assert_eq!(call(&mut emu, "ntdll.dll", "RtlGetCurrentPeb", &[]), value);
        }
    }
}

#[test]
fn windows_thread_error_state_follows_teb_memory_and_survives_snapshots() {
    const CODE_BASE: u64 = 0x600000;
    const PRIMARY_TEB: u64 = 0x700000;
    const GUEST_ERROR: u32 = 0x1234;
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        emu.maps
            .create_map("teb", PRIMARY_TEB, 0x2000, Permission::READ_WRITE)
            .unwrap();
        emu.maps
            .create_map(
                "teb_access_code",
                CODE_BASE,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        let (last_error, tid, segment) = if is64 {
            (
                TEB64::LAST_ERROR_VALUE_OFFSET,
                TEB64::CLIENT_ID_THREAD_ID_OFFSET,
                Register::GS,
            )
        } else {
            (
                TEB::LAST_ERROR_VALUE_OFFSET,
                TEB::CLIENT_ID_THREAD_ID_OFFSET,
                Register::FS,
            )
        };
        let memory = |offset| {
            MemoryOperand::new(
                Register::None,
                Register::None,
                1,
                offset as i64,
                4,
                false,
                segment,
            )
        };
        let instructions = [
            Instruction::with2(Code::Mov_rm32_r32, memory(last_error), Register::EAX).unwrap(),
            Instruction::with2(Code::Mov_r32_rm32, Register::EAX, memory(last_error)).unwrap(),
            Instruction::with2(Code::Mov_r32_rm32, Register::ECX, memory(tid)).unwrap(),
        ];
        let mut encoder = Encoder::new(if is64 { 64 } else { 32 });
        let mut pc = CODE_BASE;
        for instruction in instructions {
            pc += encoder.encode(&instruction, pc).unwrap() as u64;
        }
        assert!(emu.maps.write_bytes(CODE_BASE, &encoder.take_buffer()));
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "SetLastError",
            &[ERROR_ACCESS_DENIED],
        );
        assert_eq!(
            emu.maps.read_dword(PRIMARY_TEB + last_error),
            Some(ERROR_ACCESS_DENIED as u32)
        );
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, CODE_BASE, 0, 0, 0],
        );
        let child_teb = emu.threads[1].windows.teb;
        assert_ne!(child_teb, PRIMARY_TEB);
        assert_ne!(child_teb, 0);
        assert_eq!(emu.maps.read_dword(child_teb + last_error), Some(0));
        assert!(ThreadScheduler::switch_to_thread(&mut emu, 1));
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernelbase.dll", "GetLastError", &[]),
            0
        );
        emu.regs_mut().rip = CODE_BASE;
        emu.regs_mut().rax = GUEST_ERROR as u64;
        let previous_seh = emu.seh();
        assert!(emu.step());
        assert_eq!(emu.get_last_error(), GUEST_ERROR as u64);
        assert_eq!(
            emu.seh(),
            previous_seh,
            "a TEB field store must not replace the SEH head"
        );
        emu.regs_mut().rax = 0;
        assert!(emu.step());
        assert_eq!(emu.regs().rax, GUEST_ERROR as u64);
        assert!(emu.step());
        assert_eq!(emu.regs().get_ecx(), emu.current_thread().id);
        assert!(
            emu.maps
                .write_dword(child_teb + last_error, ERROR_INVALID_HANDLE as u32)
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetLastError", &[]),
            ERROR_INVALID_HANDLE
        );
        assert!(ThreadScheduler::switch_to_thread(&mut emu, 0));
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        let mut restored = roundtrip_snapshot(&emu);
        assert_eq!(restored.get_last_error(), ERROR_ACCESS_DENIED);
        assert!(ThreadScheduler::switch_to_thread(&mut restored, 1));
        assert_eq!(restored.get_last_error(), ERROR_INVALID_HANDLE);
        restored.clear_last_error();
        assert_eq!(restored.maps.read_dword(child_teb + last_error), Some(0));
        // Legacy snapshots have only the active thread's error and a boolean suspension state.
        let mut legacy = b"MWEMU\0\x05\0".to_vec();
        legacy.extend(bitcode::serialize(&NativeSnapshotV5::from(&emu)).unwrap());
        let restored = Serialization::deserialize(&legacy).expect("restore test snapshot");
        assert_eq!(restored.get_last_error(), ERROR_ACCESS_DENIED);
    }
}

#[test]
fn windows_waits_resume_on_signal_thread_exit_and_timeout() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let nt = "ntdll.dll";
        let worker = 0x600000;
        emu.maps
            .create_map("busy", worker, 0x1000, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        emu.maps.write_bytes(worker, &[0xeb, 0xfe]); // jmp $
        emu.enable_threading(true);
        let thread = call(&mut emu, kernel, "CreateThread", &[0, 0, worker, 0, 0, 0]);
        let event = call(&mut emu, kernel, "CreateEventW", &[0, 0, 0, 0]);
        assert!(write_pointer(&mut emu, data, thread));
        assert!(write_pointer(
            &mut emu,
            data + if is64 { 8 } else { 4 },
            event
        ));

        call(
            &mut emu,
            kernel,
            "WaitForMultipleObjects",
            &[2, data, 0, 50],
        );
        assert!(!emu.threads[0].is_runnable(emu.tick));
        emu = roundtrip_snapshot(&emu);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(
            call(&mut emu, nt, "NtSetEvent", &[event, 0]),
            STATUS_SUCCESS
        );
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.regs().rax, WAIT_OBJECT_0 + 1);
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[event, 0]),
            WAIT_TIMEOUT
        );

        let deadline = data + 32;
        call(&mut emu, kernel, "GetSystemTimeAsFileTime", &[deadline]);
        let now = emu.maps.read_qword(deadline).unwrap();
        emu.maps
            .write_qword(deadline, now + 3 * FILETIME_TICKS_PER_MILLISECOND);
        call(&mut emu, nt, "NtWaitForSingleObject", &[event, 1, deadline]);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        call(&mut emu, kernel, "Sleep", &[20]);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!((emu.regs().rax, emu.tick), (STATUS_TIMEOUT, 3));

        call(
            &mut emu,
            kernel,
            "WaitForSingleObject",
            &[thread, INFINITE as u64],
        );
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.tick, 20);
        let mutex = call(&mut emu, kernel, "CreateMutexW", &[0, 1, 0]);
        call(&mut emu, kernel, "ExitThread", &[7]);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.regs().rax, WAIT_OBJECT_0);
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[mutex, 0]),
            WAIT_ABANDONED_0
        );
        assert_eq!(call(&mut emu, kernel, "ReleaseMutex", &[mutex]), 1);
    }
}

#[test]
fn locate_xstate_checks_the_guest_context_and_the_enabled_feature_mask() {
    const X87: u64 = 0;
    const SSE: u64 = 1;
    const AVX: u64 = 2;
    const CET_USER: u64 = 11;
    const CHUNK_OFFSET: u64 = 16;
    const HEADER_SIZE: u64 = 64;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let (flags, mask, size, fx) = if is64 {
            (
                Context64::FLAGS_OFFSET,
                CONTEXT_XSTATE,
                Context64::GUEST_SIZE,
                Context64::FXSAVE_OFFSET,
            )
        } else {
            (
                Context32::FLAGS_OFFSET,
                WOW64_CONTEXT_XSTATE,
                Context32::GUEST_SIZE,
                Context32::INTEGER_CONTROL_SIZE,
            )
        };
        let length = data + 0x900;
        let locate = |emu: &mut Emu, id, output| {
            call(
                emu,
                "kernel32.dll",
                "LocateXStateFeature",
                &[data, id, output],
            )
        };
        assert_eq!(locate(&mut emu, SSE, length), 0);
        emu.maps.write_dword(data + flags, mask);
        assert_eq!(locate(&mut emu, CET_USER, 0), 0);
        assert_eq!(locate(&mut emu, u64::MAX, 0), 0);
        assert_eq!(locate(&mut emu, X87, length), data + fx);
        assert_eq!(emu.maps.read_dword(length), Some(160));
        assert_eq!(locate(&mut emu, SSE, 0), data + fx + 160);
        assert_eq!(locate(&mut emu, AVX, length), 0);
        let chunk = data + size + CHUNK_OFFSET;
        let extended = data + 0x600;
        emu.maps.write_dword(chunk, (extended - data - size) as u32);
        emu.maps.write_dword(chunk + 4, HEADER_SIZE as u32 + 256);
        assert_eq!(locate(&mut emu, AVX, length), extended + HEADER_SIZE);
        assert_eq!(emu.maps.read_dword(length), Some(256));
    }
}

#[test]
fn arm64_tls_is_private_to_the_thread_and_cleared_on_reuse() {
    const VALUE: u64 = 0x1_0000_0042;
    let mut emu = emu_aarch64();
    let kernel = "kernel32.dll";
    let slot = call(&mut emu, kernel, "TlsAlloc", &[]);
    assert_eq!(call(&mut emu, kernel, "TlsSetValue", &[slot, VALUE]), 1);
    let mut emu = roundtrip_snapshot(&emu);
    assert_eq!(call(&mut emu, kernel, "TlsGetValue", &[slot]), VALUE);
    let mut other = emu.current_thread().clone();
    other.windows = Default::default();
    other.id += 1;
    emu.threads.push(other);
    emu.current_thread_id = 1;
    assert_eq!(call(&mut emu, kernel, "TlsGetValue", &[slot]), 0);
    assert_eq!(call(&mut emu, kernel, "TlsSetValue", &[slot, 3]), 1);
    emu.current_thread_id = 0;
    assert_eq!(call(&mut emu, kernel, "TlsGetValue", &[slot]), VALUE);
    assert_eq!(call(&mut emu, kernel, "TlsFree", &[slot]), 1);
    assert_eq!(call(&mut emu, kernel, "TlsAlloc", &[]), slot);
    emu.current_thread_id = 1;
    assert_eq!(call(&mut emu, kernel, "TlsGetValue", &[slot]), 0);
}

#[test]
fn special_apcs_receive_the_return_context_and_resume_with_guest_edits() {
    const CALLBACK: u64 = 0x1_0000_0000;
    const CALLER: u64 = CALLBACK + 0x100;
    const OUTPUT: u64 = CALLBACK + 0x200;
    const FLAGS: u32 = QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC | QUEUE_USER_APC_CALLBACK_DATA_CONTEXT;
    for arm in [false, true] {
        let mut emu = if arm { emu_aarch64() } else { emu64() };
        emu.cfg.max_instructions = Some(64);
        emu.maps
            .create_map(
                "callback",
                CALLBACK,
                PAGE_SIZE,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        emu.set_pc(CALLER);
        // Save the callback data address and change one saved nonvolatile register.
        if arm {
            for (i, op) in [
                0xf940_0001, // ldr x1, [x0]
                0xf900_0020, // str x0, [x1]
                0xf940_0402, // ldr x2, [x0, #8]
                0xf900_5041, // str x1, [x2, #0xa0] (saved x19)
                0xd65f_03c0, // ret
            ]
            .into_iter()
            .enumerate()
            {
                emu.maps.write_dword(CALLBACK + i as u64 * 4, op);
            }
            emu.regs_aarch64_mut().x[30] = CALLER;
            emu.regs_aarch64_mut().v[0] = u128::MAX;
        } else {
            emu.maps.write_bytes(
                CALLBACK,
                &[
                    0x48, 0x8b, 0x01, // mov rax, [rcx]
                    0x48, 0x89, 0x08, // mov [rax], rcx
                    0x48, 0x8b, 0x51, 8, // mov rdx, [rcx + 8]
                    0x48, 0x89, 0x82, 0x90, 0, 0, 0, // mov [rdx + 90h], rax (saved rbx)
                    0xc3,
                ],
            );
        }
        let args = [CALLBACK, NT_CURRENT_THREAD, OUTPUT, FLAGS as u64];
        assert_eq!(call(&mut emu, "kernelbase.dll", "QueueUserAPC2", &args), 1);
        assert_eq!(emu.pc(), CALLER);
        let data = emu.maps.read_qword(OUTPUT).unwrap();
        assert_ne!(data, 0);
        assert_eq!(emu.maps.read_qword(data), Some(OUTPUT));
        let context = emu.maps.read_qword(data + 8).unwrap();
        assert_eq!(context % 16, 0);
        assert_eq!(emu.maps.read_128bits_le(data + 16), Some(0));
        if arm {
            assert_eq!(emu.maps.read_dword(context), Some(CONTEXT_ARM64_FULL));
            assert_eq!(
                emu.maps.read_qword(context + ContextArm64::SP),
                Some(emu.sp())
            );
            assert_eq!(
                emu.maps.read_qword(context + ContextArm64::PC),
                Some(CALLER)
            );
            assert_eq!(
                emu.maps.read_128bits_le(context + ContextArm64::V),
                Some(u128::MAX)
            );
            assert_eq!(emu.regs_aarch64().x[19], OUTPUT);
            assert_eq!(emu.regs_aarch64().x[30], CALLER);
        } else {
            assert_eq!(
                emu.maps.read_dword(context + Context64::FLAGS_OFFSET),
                Some(CONTEXT_FULL)
            );
            assert_eq!(
                emu.maps.read_qword(context + Context64::RSP_OFFSET),
                Some(emu.sp())
            );
            assert_eq!(
                emu.maps.read_qword(context + Context64::RIP_OFFSET),
                Some(CALLER)
            );
            assert_eq!(emu.regs().rbx, OUTPUT);
        }
    }
}

#[test]
fn special_apc_resumes_only_the_register_groups_selected_by_the_callback() {
    const CALLBACK: u64 = 0x2800_0000;
    const FLAGS: u32 = QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC | QUEUE_USER_APC_CALLBACK_DATA_CONTEXT;
    let (mut emu, _) = prepare_winapi(true);
    emu.maps
        .create_map(
            "context_groups",
            CALLBACK,
            PAGE_SIZE,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    // Select only the control group and overwrite the saved integer result.
    let mut code = vec![
        0x48,
        0x8b,
        0x51,
        8,
        0xc7,
        0x42,
        Context64::FLAGS_OFFSET as u8,
    ];
    code.extend_from_slice(&CONTEXT_CONTROL.to_le_bytes());
    code.extend_from_slice(&[
        0x48,
        0xc7,
        0x42,
        Context64::RAX_OFFSET as u8,
        0x2a,
        0,
        0,
        0,
        0xc3,
    ]);
    emu.maps.write_bytes(CALLBACK, &code);
    assert_eq!(
        call(
            &mut emu,
            "kernel32.dll",
            "QueueUserAPC2",
            &[CALLBACK, NT_CURRENT_THREAD, 0, FLAGS as u64]
        ),
        1
    );
}

#[test]
fn special_apcs_leave_ordinary_apcs_queued_until_an_alertable_wait() {
    let (mut emu, data) = prepare_winapi(true);
    let callback = counter_callback(&mut emu, true);
    let kernel = "kernel32.dll";
    let queue = |emu: &mut Emu, flags: u32| {
        call(
            emu,
            kernel,
            "QueueUserAPC2",
            &[callback, NT_CURRENT_THREAD, data, flags as u64],
        )
    };
    assert_eq!(queue(&mut emu, u32::MAX), 0);
    assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
    assert_eq!(queue(&mut emu, QUEUE_USER_APC_FLAGS_NONE), 1);
    assert_eq!(emu.maps.read_dword(data), Some(0));
    assert_eq!(queue(&mut emu, QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC), 1);
    assert_eq!(emu.maps.read_dword(data), Some(1));
    assert_eq!(
        call(&mut emu, kernel, "SleepEx", &[0, 1]),
        WAIT_IO_COMPLETION
    );
    assert_eq!(emu.maps.read_dword(data), Some(2));
}

#[test]
fn special_apcs_wait_for_a_blocked_owner_to_resume_even_across_a_snapshot() {
    let (mut emu, data) = prepare_winapi(true);
    let callback = counter_callback(&mut emu, true);
    let kernel = "kernel32.dll";
    let event = call(&mut emu, kernel, "CreateEventW", &[0, 0, 0, 0]);
    let owner = emu.current_thread().id;
    let handle = call(
        &mut emu,
        kernel,
        "OpenThread",
        &[THREAD_SET_CONTEXT as u64, 0, owner],
    );
    let denied = call(
        &mut emu,
        kernel,
        "OpenThread",
        &[SYNCHRONIZE as u64, 0, owner],
    );
    emu.enable_threading(true);
    assert_ne!(
        call(&mut emu, kernel, "CreateThread", &[0, 0, callback, 0, 0, 0]),
        0
    );
    call(
        &mut emu,
        kernel,
        "WaitForSingleObject",
        &[event, INFINITE as u64],
    );
    assert!(ThreadScheduler::schedule_next_thread(&mut emu));
    let queue = |emu: &mut Emu, target| {
        call(
            emu,
            kernel,
            "QueueUserAPC2",
            &[
                callback,
                target,
                data,
                QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC as u64,
            ],
        )
    };
    assert_eq!(queue(&mut emu, denied), 0);
    assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
    assert_eq!(queue(&mut emu, handle), 1);
    emu = roundtrip_snapshot(&emu);
    assert!(!ThreadScheduler::schedule_next_thread(&mut emu));
    assert_ne!(emu.current_thread().id, owner);
    assert_eq!(emu.maps.read_dword(data), Some(0));
    assert_eq!(call(&mut emu, kernel, "SetEvent", &[event]), 1);
    assert!(ThreadScheduler::schedule_next_thread(&mut emu));
    assert_eq!(emu.current_thread().id, owner);
    assert_eq!(emu.regs().rax, WAIT_OBJECT_0);
    assert_eq!(emu.maps.read_dword(data), Some(1));
}

#[test]
fn alertable_waits_run_queued_apcs_and_timer_callbacks_on_the_owner() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let callback = counter_callback(&mut emu, is64);
        let event = call(&mut emu, kernel, "CreateEventW", &[0, 0, 0, 0]);
        assert_eq!(
            call(
                &mut emu,
                kernel,
                "QueueUserAPC",
                &[callback, NT_CURRENT_THREAD, data]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "ZwQueueApcThread",
                &[NT_CURRENT_THREAD, callback, data, 0, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[event, 0]),
            WAIT_TIMEOUT
        );
        assert_eq!(emu.maps.read_dword(data), Some(0));
        emu = roundtrip_snapshot(&emu);
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObjectEx", &[event, 10, 1]),
            WAIT_IO_COMPLETION
        );
        assert_eq!(emu.maps.read_dword(data), Some(2));

        let timer = call(&mut emu, kernel, "CreateWaitableTimerW", &[0, 0, 0]);
        let deadline = data + 16;
        call(&mut emu, kernel, "GetSystemTimeAsFileTime", &[deadline]);
        let now = emu.maps.read_qword(deadline).unwrap();
        emu.maps
            .write_qword(deadline, now + 5 * FILETIME_TICKS_PER_MILLISECOND);
        assert_eq!(
            call(
                &mut emu,
                kernel,
                "SetWaitableTimer",
                &[timer, deadline, 3, callback, data, 0]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, kernel, "SleepEx", &[10, 1]),
            WAIT_IO_COMPLETION
        );
        assert_eq!((emu.maps.read_dword(data), emu.tick), (Some(3), 5));
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[timer, 0]),
            WAIT_OBJECT_0
        );
        assert_eq!(call(&mut emu, kernel, "CancelWaitableTimer", &[timer]), 1);
        assert_eq!(call(&mut emu, kernel, "SleepEx", &[10, 1]), STATUS_SUCCESS);
        assert_eq!(emu.maps.read_dword(data), Some(3));

        let nt = "ntdll.dll";
        let previous = data + 32;
        emu.maps.write_dword(previous, u32::MAX);
        emu.maps.write_qword(deadline, 0);
        assert_eq!(
            call(
                &mut emu,
                nt,
                "NtSetTimer",
                &[timer, deadline, callback, data, 0, 0, previous]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(previous), Some(0xffff_ff00));
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[event, 0]),
            WAIT_TIMEOUT
        );
        assert_eq!(
            call(&mut emu, nt, "NtCancelTimer", &[timer, previous]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(previous), Some(0xffff_ff01));
        // Cancelling removes a pending APC but preserves the timer signal.
        assert_eq!(
            call(&mut emu, nt, "NtDelayExecution", &[1, deadline]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(data), Some(3));
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[timer, 0]),
            WAIT_OBJECT_0
        );

        // A peer queues a callback while this thread is already waiting.
        let owner = emu.current_thread().id;
        let handle = call(
            &mut emu,
            kernel,
            "OpenThread",
            &[THREAD_SET_CONTEXT as u64, 0, owner],
        );
        assert_ne!(handle, 0);
        emu.enable_threading(true);
        assert_ne!(
            call(&mut emu, kernel, "CreateThread", &[0, 0, callback, 0, 0, 0]),
            0
        );
        call(&mut emu, kernel, "SleepEx", &[INFINITE as u64, 1]);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(
            call(&mut emu, kernel, "QueueUserAPC", &[callback, handle, data]),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(3));
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.regs().rax, WAIT_IO_COMPLETION);
        assert_eq!(emu.maps.read_dword(data), Some(4));
    }
}

#[test]
fn waits_observe_event_reset_mode_and_consume_semaphore_counts() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let width = if is64 { 8 } else { 4 };
        emu.maps.write_wide_string(data, "LocalEvent");
        let event = call(&mut emu, "kernelbase.dll", "CreateEventW", &[0, 0, 0, data]);
        let other = call(
            &mut emu,
            "kernel32.dll",
            "OpenEventW",
            &[0x0010_0002, 0, data],
        );
        assert_ne!(event, 0);
        assert_ne!(other, 0);
        assert_ne!(event, other);
        emu = roundtrip_snapshot(&emu);
        let semaphore = call(&mut emu, "kernel32.dll", "CreateSemaphoreA", &[0, 1, 2, 0]);
        assert!(write_pointer(&mut emu, data, semaphore));
        assert!(write_pointer(&mut emu, data + width, event));
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "WaitForMultipleObjects",
                &[2, data, 1, 0]
            ),
            WAIT_TIMEOUT
        );
        assert_eq!(
            call(&mut emu, "ntdll.dll", "ZwSetEvent", &[other, data + 64]),
            0
        );
        assert_eq!(emu.maps.read_dword(data + 64), Some(0));
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "WaitForMultipleObjects",
                &[2, data, 1, 0]
            ),
            WAIT_OBJECT_0
        );
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "WaitForMultipleObjects",
                &[2, data, 0, 0]
            ),
            WAIT_TIMEOUT
        );
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "ReleaseSemaphore",
                &[semaphore, 2, data + 64]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(data + 64), Some(0));
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "ReleaseSemaphore",
                &[semaphore, 1, data + 64]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_TOO_MANY_POSTS);
        assert_eq!(call(&mut emu, "ntdll.dll", "NtClose", &[other]), 0);
        assert_eq!(
            call(&mut emu, "kernel32.dll", "WaitForSingleObject", &[other, 0]),
            WAIT_FAILED
        );
        assert_eq!(call(&mut emu, "kernel32.dll", "SetEvent", &[event]), 1);
        emu.maps.write_qword(data + 128, 0);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtWaitForSingleObject",
                &[event, 0, data + 128]
            ),
            WAIT_OBJECT_0
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtWaitForSingleObject",
                &[event, 0, data + 128]
            ),
            WAIT_TIMEOUT
        );
    }
}

#[test]
fn high_resolution_timer_still_obeys_reset_mode() {
    for (is64, manual) in iproduct!([false, true], [false, true]) {
        let (mut emu, due) = prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION as u64 | u64::from(manual);
        let access = (SYNCHRONIZE | TIMER_MODIFY_STATE) as u64;
        let timer = call(
            &mut emu,
            kernel,
            "CreateWaitableTimerExW",
            &[0, 0, flags, access],
        );
        assert_ne!(timer, 0);
        emu.maps.write_qword(due, (-10_000i64) as u64);
        assert_eq!(
            call(
                &mut emu,
                kernel,
                "SetWaitableTimer",
                &[timer, due, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, kernel, "WaitForSingleObject", &[timer, 50]),
            WAIT_OBJECT_0
        );
        let again = call(&mut emu, kernel, "WaitForSingleObject", &[timer, 0]);
        assert_eq!(again, if manual { WAIT_OBJECT_0 } else { WAIT_TIMEOUT });
    }
}

#[test]
fn mutex_recursion_and_relative_timer_waits_use_guest_state() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let mutex = call(&mut emu, "kernel32.dll", "CreateMutexW", &[0, 1, 0]);
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "WaitForSingleObject",
                &[mutex, 0]
            ),
            WAIT_OBJECT_0
        );
        for _ in 0..2 {
            assert_eq!(call(&mut emu, "kernel32.dll", "ReleaseMutex", &[mutex]), 1);
        }
        assert_eq!(call(&mut emu, "kernel32.dll", "ReleaseMutex", &[mutex]), 0);
        let timer = call(&mut emu, "kernel32.dll", "CreateWaitableTimerW", &[0, 0, 0]);
        emu.maps.write_qword(data, (-50_000i64) as u64);
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "SetWaitableTimer",
                &[timer, data, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, "kernel32.dll", "WaitForSingleObject", &[timer, 0]),
            WAIT_TIMEOUT
        );
        assert_eq!(
            call(&mut emu, "kernel32.dll", "WaitForSingleObject", &[timer, 5]),
            WAIT_OBJECT_0
        );
        assert_eq!(
            call(&mut emu, "kernel32.dll", "WaitForSingleObject", &[timer, 0]),
            WAIT_TIMEOUT
        );
    }
}

#[test]
fn zero_tls_cell_clears_dynamic_slots_across_live_threads() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let main_teb = data + 0x10000;
        let (inline, expansion, static_vector, width) = if is64 {
            (
                TEB64::TLS_SLOTS_OFFSET,
                TEB64::TLS_EXPANSION_SLOTS_OFFSET,
                TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
                8,
            )
        } else {
            (
                TEB::TLS_SLOTS_OFFSET,
                TEB::TLS_EXPANSION_SLOTS_OFFSET,
                TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
                4,
            )
        };
        emu.maps
            .create_map(
                "teb",
                main_teb,
                TEB64::map_size() as u64,
                Permission::READ_WRITE,
            )
            .unwrap();
        write_pointer(&mut emu, main_teb + inline + width, 0x2222);
        write_pointer(&mut emu, main_teb + expansion, data + 512);
        let child = call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, data, 0, CREATE_SUSPENDED, 0],
        );
        assert_ne!(child, 0);
        let child_teb = emu.threads[1].windows.teb;
        assert_eq!(read_pointer(&emu, child_teb + inline + width), Some(0));
        assert_eq!(read_pointer(&emu, child_teb + expansion), Some(0));
        let main_id = emu.current_thread().id;
        let pseudo = if is64 {
            NT_CURRENT_THREAD
        } else {
            NT_CURRENT_THREAD as u32 as u64
        };
        let denied = call(&mut emu, "kernel32.dll", "OpenThread", &[0, 0, main_id]);
        let own = call(
            &mut emu,
            "kernel32.dll",
            "OpenThread",
            &[THREAD_SET_INFORMATION as u64, 0, main_id],
        );
        let set = |emu: &mut Emu, handle, p, size| {
            call(
                emu,
                "ntdll.dll",
                "NtSetInformationThread",
                &[handle, THREAD_ZERO_TLS_CELL as u64, p, size],
            )
        };
        let slots = [1, TLS_MINIMUM_AVAILABLE + 1];
        emu.windows_tls_slots.resize(slots[1] + 1, true);
        for (thread, teb) in [main_teb, child_teb].into_iter().enumerate() {
            let table = data + 512 + thread as u64 * 128;
            write_pointer(&mut emu, teb + expansion, table);
            write_pointer(&mut emu, teb + static_vector, table + 64);
            write_pointer(&mut emu, table + 64 + width, 0x3333);
            for address in [teb + inline, table] {
                write_pointer(&mut emu, address, 0x1111);
                write_pointer(&mut emu, address + width, 0x2222);
            }
            emu.current_thread_id = thread;
            for slot in slots {
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "TlsSetValue",
                        &[slot as u64, 0x2222]
                    ),
                    1
                );
            }
        }
        emu.current_thread_id = 0;
        emu.maps.write_dword(data, slots[0] as u32);
        for (handle, p, len, expected) in [
            (pseudo, data, 3, STATUS_INFO_LENGTH_MISMATCH),
            (pseudo, data, 8, STATUS_INFO_LENGTH_MISMATCH),
            (pseudo, 0, 4, STATUS_ACCESS_VIOLATION),
            (pseudo, data + 1, 4, STATUS_DATATYPE_MISALIGNMENT),
            (0, data, 4, STATUS_INVALID_HANDLE),
            (denied, data, 4, STATUS_ACCESS_DENIED),
            (child, data, 4, STATUS_INVALID_PARAMETER),
            (
                if is64 {
                    NT_CURRENT_PROCESS
                } else {
                    NT_CURRENT_PROCESS as u32 as u64
                },
                data,
                4,
                STATUS_OBJECT_TYPE_MISMATCH,
            ),
        ] {
            assert_eq!(set(&mut emu, handle, p, len), expected);
        }
        emu.maps.write_dword(data, u32::MAX);
        assert_eq!(set(&mut emu, pseudo, data, 4), STATUS_SUCCESS);
        assert_eq!(read_pointer(&emu, main_teb + inline + width), Some(0x2222));
        for (slot, handle) in [(slots[0], pseudo), (slots[1], own)] {
            emu.maps.write_dword(data, slot as u32);
            assert_eq!(set(&mut emu, handle, data, 4), STATUS_SUCCESS);
        }
        for (thread, teb) in [main_teb, child_teb].into_iter().enumerate() {
            emu.current_thread_id = thread;
            let table = read_pointer(&emu, teb + expansion).unwrap();
            assert_eq!(read_pointer(&emu, teb + static_vector), Some(table + 64));
            assert_eq!(read_pointer(&emu, table + 64 + width), Some(0x3333));
            for address in [teb + inline, table] {
                assert_eq!(read_pointer(&emu, address + width), Some(0));
                assert_eq!(read_pointer(&emu, address), Some(0x1111));
            }
            for slot in slots {
                assert_eq!(
                    call(&mut emu, "kernel32.dll", "TlsGetValue", &[slot as u64]),
                    0
                );
                assert!(emu.windows_tls_slots[slot]);
            }
        }
    }
}

#[test]
fn vectored_continue_handlers_run_after_acceptance_and_keep_separate_handles() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let code = 0x0050_0000;
        emu.maps
            .create_map("callbacks", code, PAGE_SIZE, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        let (veh, first, last) = (code + 16, code + 32, code + 48);
        let exception = call(
            &mut emu,
            "kernel32.dll",
            "AddVectoredExceptionHandler",
            &[0, veh],
        );
        let tail = call(
            &mut emu,
            "ntdll.dll",
            "RtlAddVectoredContinueHandler",
            &[0, last],
        );
        let head = call(
            &mut emu,
            "kernelbase.dll",
            "AddVectoredContinueHandler",
            &[1, first],
        );
        assert!(![0, exception].contains(&tail));
        assert!(![0, exception, tail].contains(&head));
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "RemoveVectoredExceptionHandler",
                &[head]
            ),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlRemoveVectoredContinueHandler",
                &[exception]
            ),
            0
        );
        assert_eq!(emu.veh_list(), &[veh]);
        emu = roundtrip_snapshot(&emu);

        emu.set_pc(code);
        let sp = emu.sp();
        emu.exception(ExceptionType::Int3);
        assert_eq!(emu.pc(), veh);
        let context = emu.eh_ctx();
        emu.regs_mut().rax = EXCEPTION_CONTINUE_EXECUTION64;
        handlers::exit(&mut emu);
        for address in [first, last] {
            assert_eq!(emu.pc(), address);
            let pointers = if is64 {
                emu.regs().rcx
            } else {
                read_pointer(&emu, emu.sp() + 4).unwrap()
            };
            let width = if is64 { 8 } else { 4 };
            assert_eq!(read_pointer(&emu, pointers + width), Some(context));
            emu.regs_mut().rax = EXCEPTION_CONTINUE_SEARCH as u64;
            handlers::exit(&mut emu);
        }
        assert_eq!((emu.pc(), emu.sp(), emu.eh_ctx()), (code, sp, 0));

        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "RemoveVectoredContinueHandler",
                &[head]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "RemoveVectoredContinueHandler",
                &[head]
            ),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlRemoveVectoredContinueHandler",
                &[tail]
            ),
            1
        );
        assert_eq!(emu.veh_list(), &[veh]);
    }
}

#[test]
fn process_tls_and_vectored_handles_survive_thread_switch_and_snapshot() {
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        let mut next = emu.current_thread().clone();
        next.id += 1;
        emu.threads.push(next);
        let slot = call(&mut emu, "kernel32.dll", "TlsAlloc", &[]);
        let callback = 0x1234;
        let first = call(
            &mut emu,
            "ntdll.dll",
            "RtlAddVectoredExceptionHandler",
            &[0, callback],
        );
        let second = call(
            &mut emu,
            "kernel32.dll",
            "AddVectoredExceptionHandler",
            &[1, callback],
        );
        assert_ne!(first, 0);
        assert_ne!(first, second);
        let alias = call(
            &mut emu,
            "ntdll.dll",
            "RtlVectoredExceptionHandler",
            &[0, callback],
        );
        assert!(![0, first, second].contains(&alias));
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlRemoveVectoredExceptionHandler",
                &[alias]
            ),
            1
        );
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "TlsSetValue", &[slot, 0x5678]),
            1
        );
        emu.current_thread_id = 1;
        assert_eq!(call(&mut emu, "ntdll.dll", "RtlTlsGetValue", &[slot]), 0);
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "TlsSetValue",
                &[u32::MAX as u64, 1]
            ),
            0
        );
        emu = roundtrip_snapshot(&emu);
        assert_eq!(emu.veh_list(), &[callback, callback]);
        assert_eq!(
            call(
                &mut emu,
                "kernelbase.dll",
                "RemoveVectoredExceptionHandler",
                &[first]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "RtlRemoveVectoredExceptionHandler",
                &[first]
            ),
            0
        );
        assert_eq!(emu.veh_list(), &[callback]);
        emu.current_thread_id = 0;
        assert_eq!(
            call(&mut emu, "kernelbase.dll", "TlsGetValue", &[slot]),
            0x5678
        );
        assert_eq!(call(&mut emu, "kernel32.dll", "TlsFree", &[slot]), 1);
        assert_eq!(
            call(&mut emu, "ntdll.dll", "RtlTlsAlloc", &[output]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_dword(output), Some(slot as u32));
        assert_eq!(call(&mut emu, "kernel32.dll", "TlsGetValue", &[slot]), 0);
        assert_eq!(
            call(
                &mut emu,
                "kernel32.dll",
                "RemoveVectoredExceptionHandler",
                &[second]
            ),
            1
        );
    }
}

#[test]
fn kernel_context_capture_saves_integer_registers_through_each_dll() {
    for is64 in [false, true] {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        for dll in ["kernel32.dll", "ntdll.dll"] {
            emu.regs_mut().rbx = 0x4567;
            helpers::call_winapi_export(&mut emu, dll, "RtlCaptureContext", &[out]);
            let mut regs = *emu.regs();
            regs.rbx = 0;
            if is64 {
                let mut saved = Context64::new(&regs);
                saved.load(out, &mut emu.maps);
                saved.sync(&mut regs);
            } else {
                let mut saved = Context32::new(&regs);
                saved.load(out as u32, &mut emu.maps);
                saved.sync(&mut regs);
            }
            assert_eq!(regs.rbx, 0x4567);
        }
    }
}

#[test]
fn kernel_address_wait_compares_guest_bytes_and_uses_timeout_as_a_value() {
    for is64 in [false, true] {
        let (mut emu, ptr) = helpers::prepare_winapi(is64);
        let compare = ptr + 8;
        emu.cfg.short_circuit_sleep = false;
        emu.maps.write_qword(ptr, 0x800);
        emu.maps.write_qword(compare, 0);
        for dll in ["kernel32.dll", "kernelbase.dll"] {
            assert_eq!(
                call(&mut emu, dll, "WaitOnAddress", &[ptr, compare, 2, 0]),
                1
            );
            let tick = emu.tick;
            assert_eq!(
                call(&mut emu, dll, "WaitOnAddress", &[ptr, compare, 1, 3]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_TIMEOUT);
            assert_eq!(emu.tick, tick + 3);
            assert_eq!(
                call(&mut emu, dll, "WaitOnAddress", &[ptr, compare, 3, 0]),
                0
            );
            assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
            call(&mut emu, dll, "WakeByAddressSingle", &[ptr]);
            assert_eq!(emu.maps.read_qword(ptr), Some(0x800));
        }

        let kernel = "kernel32.dll";
        let worker = counter_callback(&mut emu, is64);
        emu.enable_threading(true);
        for _ in 0..2 {
            assert_ne!(
                call(&mut emu, kernel, "CreateThread", &[0, 0, worker, 0, 0, 0]),
                0
            );
        }
        // Thread 1 waits before thread 0, so a single wake must not use index order.
        for index in [1, 0] {
            ThreadScheduler::switch_to_thread(&mut emu, index);
            call(
                &mut emu,
                kernel,
                "WaitOnAddress",
                &[ptr, compare, 1, INFINITE as u64],
            );
            assert!(!emu.threads[index].is_runnable(emu.tick));
        }
        ThreadScheduler::switch_to_thread(&mut emu, 2);
        call(&mut emu, "ntdll.dll", "RtlWakeAddressSingle", &[ptr]);
        assert!(!emu.threads[0].is_runnable(emu.tick));
        assert!(emu.threads[1].is_runnable(emu.tick));
        assert_eq!(emu.threads[1].regs_x86().rax, 1);
        call(&mut emu, "ntdll.dll", "RtlWakeAddressAll", &[ptr]);
        assert!(emu.threads[0].is_runnable(emu.tick));
        assert_eq!(emu.threads[0].regs_x86().rax, 1);
    }
}

// Increment the DWORD addressed by the first callback argument.
fn counter_callback(emu: &mut Emu, is64: bool) -> u64 {
    const CODE: u64 = 0x2800_0000;
    emu.maps
        .create_map(
            "counter_callback",
            CODE,
            4096,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    let body: &[u8] = if is64 {
        &[0xff, 0x01, 0xc3] // inc dword ptr [rcx]; ret
    } else {
        &[0x8b, 0x44, 0x24, 4, 0xff, 0x00, 0xc2, 4, 0] // mov eax,[esp+4]; inc dword ptr [eax]; ret 4
    };
    emu.maps.write_bytes(CODE, body);
    emu.regs_mut().rip = CODE + 64;
    CODE
}

#[test]
fn fls_free_calls_on_the_freeing_thread_and_drains_values_set_by_callbacks() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let code = counter_callback(&mut emu, is64);
        let child = data + 4;
        let replacement = data + 8;
        emu.cfg.enable_threading = true;
        emu.maps.write_bytes(code + 64, &[0xeb, 0xfe]); // main thread waits here
        emu.maps.write_byte(code + 96, 0x90); // the runnable child executes a NOP
        call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, code + 96, 0, 0, 0],
        );
        assert_eq!(emu.threads.len(), 2);
        let slot = call(&mut emu, "kernel32.dll", "FlsAlloc", &[code]);
        call(&mut emu, "kernelbase.dll", "FlsSetValue", &[slot, data]);
        emu.current_thread_id = 1;
        call(&mut emu, "kernel32.dll", "FlsSetValue", &[slot, child]);
        emu.current_thread_id = 0;
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == code {
                assert_eq!(emu.current_thread_id, 0);
                let saved = *emu.regs();
                let argument = if is64 {
                    saved.rcx
                } else {
                    u64::from(emu.maps.read_dword(saved.rsp + 4).unwrap())
                };
                if argument == data {
                    assert_eq!(call(emu, "kernel32.dll", "FlsGetValue", &[slot]), 0);
                    assert_ne!(call(emu, "kernel32.dll", "FlsAlloc", &[0]), slot);
                    assert_eq!(
                        call(emu, "kernel32.dll", "FlsSetValue", &[slot, replacement]),
                        1
                    );
                }
                *emu.regs_mut() = saved;
            }
            true
        });
        assert_eq!(call(&mut emu, "kernelbase.dll", "FlsFree", &[slot]), 1);
        for address in [data, child, replacement] {
            assert_eq!(emu.maps.read_dword(address), Some(1));
        }
        assert_eq!(emu.current_thread_id, 0);
        assert!(emu.cfg.enable_threading);
        assert_eq!(call(&mut emu, "kernel32.dll", "FlsAlloc", &[0]), slot);
        emu.cfg.max_instructions = Some(emu.instruction_count + 256);
        assert_eq!(emu.run(Some(code + 97)).unwrap(), code + 97);
    }
}

#[test]
fn arm64_fls_free_passes_the_value_and_restores_the_link_register() {
    const CALLBACK: u64 = 0x1_0000_0000;
    const CALLER: u64 = CALLBACK + 0x100;
    const VALUE: u64 = CALLBACK + 0x200;
    const LINK_REGISTER: usize = 30;

    let mut emu = emu_aarch64();
    emu.cfg.max_instructions = Some(32);
    emu.maps
        .create_map("callback", CALLBACK, 0x1000, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    // str x0, [x0] followed by ret
    emu.maps.write_dword(CALLBACK, 0xf900_0000);
    emu.maps.write_dword(CALLBACK + 4, 0xd65f_03c0);
    emu.set_pc(CALLER);
    emu.regs_aarch64_mut().x[LINK_REGISTER] = CALLER + 4;
    emu.regs_aarch64_mut().x[0] = CALLBACK;
    helpers::invoke_winapi_export(&mut emu, "kernel32.dll", "FlsAlloc");
    let index = emu.regs_aarch64().x[0];
    assert_ne!(index, FLS_OUT_OF_INDEXES as u64);
    emu.regs_aarch64_mut().x[1] = VALUE;
    helpers::invoke_winapi_export(&mut emu, "kernel32.dll", "FlsSetValue");
    assert_eq!(emu.regs_aarch64().x[0], 1);

    emu.regs_aarch64_mut().x[0] = index;
    helpers::invoke_winapi_export(&mut emu, "kernel32.dll", "FlsFree");
    assert!(!emu.api_stopped());
    assert_eq!(emu.maps.read_qword(VALUE), Some(VALUE));
    assert_eq!(emu.regs_aarch64().x[LINK_REGISTER], CALLER + 4);
    assert_eq!(emu.regs_aarch64().x[0], 1);
}

#[test]
fn fls_callback_failure_preserves_the_guest_fault_and_never_returns_success() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let missing = counter_callback(&mut emu, is64) + 0x2000;
        let slot = helpers::call_winapi_export(&mut emu, "kernel32.dll", "FlsAlloc", &[missing]);
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "FlsSetValue", &[slot, data]);
        let free = |emu: &mut Emu| helpers::invoke_winapi_export(emu, "kernel32.dll", "FlsFree");
        helpers::with_winapi_args(&mut emu, free, &[slot]);
        assert_eq!(emu.pc(), missing);
        assert!(emu.fault_count > 0);
        assert!(emu.process_terminated);
        assert_eq!(emu.current_thread().exit_value, None);
        assert_eq!(emu.windows_fls_slots[slot as usize], Some(missing));
    }
}

#[test]
fn fls_exit_callbacks_follow_thread_and_process_termination_contracts() {
    for (is64, api) in iproduct!(
        [false, true],
        [
            "ExitThread",
            "ExitProcess",
            "NtTerminateThread",
            "TerminateProcess"
        ]
    ) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let code = counter_callback(&mut emu, is64);
        let slot = call(&mut emu, "kernel32.dll", "FlsAlloc", &[code]);
        call(&mut emu, "kernel32.dll", "FlsSetValue", &[slot, data]);
        emu.cfg.enable_threading = true;
        let child_handle = call(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, code + 64, 0, 0, 0],
        );
        emu.current_thread_id = 1;
        call(&mut emu, "kernel32.dll", "FlsSetValue", &[slot, data + 4]);
        emu.current_thread_id = 0;
        let graceful = matches!(api, "ExitThread" | "ExitProcess");
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if graceful && pc == code {
                let saved = *emu.regs();
                assert_eq!(call(emu, "kernel32.dll", "FlsGetValue", &[slot]), data);
                *emu.regs_mut() = saved;
            }
            true
        });
        match api {
            "NtTerminateThread" => {
                call(&mut emu, "ntdll.dll", api, &[child_handle, 23]);
            }
            "TerminateProcess" => {
                call(&mut emu, "kernel32.dll", api, &[NT_CURRENT_PROCESS, 23]);
            }
            _ => {
                call(&mut emu, "kernel32.dll", api, &[23]);
            }
        }
        assert_eq!(
            emu.maps.read_dword(data),
            Some(u32::from(graceful)),
            "{api}"
        );
        assert_eq!(emu.maps.read_dword(data + 4), Some(0), "{api}");
        if api == "NtTerminateThread" {
            assert_eq!(emu.threads[1].exit_value, Some(23));
            assert_eq!(emu.threads[0].exit_value, None);
            // Forced termination retains that fiber's value for a later process-wide FlsFree.
            assert_eq!(call(&mut emu, "kernel32.dll", "FlsFree", &[slot]), 1);
            assert_eq!(emu.maps.read_dword(data), Some(1));
            assert_eq!(emu.maps.read_dword(data + 4), Some(1));
            continue;
        }
        assert_eq!(emu.threads[0].exit_value, Some(23), "{api}");
        assert_eq!(
            emu.threads[1].exit_value.is_some(),
            api.ends_with("Process"),
            "{api}"
        );
    }
}

#[test]
fn init_once_publishes_context_only_on_completion_and_can_retry_failure() {
    for is64 in [false, true] {
        let (mut emu, once) = prepare_winapi(is64);
        let pending = once + 8;
        let out = once + 16;
        let value = once + 32;
        let begin = |emu: &mut Emu, flags: u32| {
            call(
                emu,
                "kernelbase.dll",
                "InitOnceBeginInitialize",
                &[once, flags as u64, pending, out],
            )
        };
        let complete = |emu: &mut Emu, flags: u32, context| {
            call(
                emu,
                "kernel32.dll",
                "InitOnceComplete",
                &[once, flags as u64, context],
            )
        };
        assert!(write_pointer(&mut emu, once, 0));
        assert!(write_pointer(&mut emu, out, 1));
        assert_eq!(begin(&mut emu, INIT_ONCE_CHECK_ONLY), 0);
        assert_eq!(emu.get_last_error(), ERROR_GEN_FAILURE);
        assert_eq!(begin(&mut emu, 0), 1);
        assert_eq!(emu.maps.read_dword(pending), Some(1));
        assert_eq!(read_pointer(&emu, out), Some(1));
        assert_eq!(complete(&mut emu, INIT_ONCE_INIT_FAILED, 0), 1);
        assert_eq!(begin(&mut emu, INIT_ONCE_ASYNC), 1);
        assert_eq!(begin(&mut emu, INIT_ONCE_ASYNC), 1);
        assert_eq!(complete(&mut emu, INIT_ONCE_ASYNC, value | 1), 0);
        assert_eq!(complete(&mut emu, INIT_ONCE_ASYNC, value), 1);
        assert_eq!(complete(&mut emu, INIT_ONCE_ASYNC, 0), 0);
        assert_eq!(begin(&mut emu, INIT_ONCE_CHECK_ONLY), 1);
        assert_eq!(emu.maps.read_dword(pending), Some(0));
        assert_eq!(read_pointer(&emu, out), Some(value));
    }
}

#[test]
fn thread_description_owns_the_name_and_returns_a_local_copy() {
    for is64 in [false, true] {
        let (mut emu, output) = prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        let name = output + 32;
        let description = "worker №2";
        emu.maps.write_wide_string(name, description);
        emu.set_last_error(73);
        assert_eq!(
            call(
                &mut emu,
                base,
                "SetThreadDescription",
                &[NT_CURRENT_THREAD, name]
            ),
            FACILITY_NT_BIT
        );
        assert_eq!(emu.get_last_error(), 73);
        emu.maps.write_word(name, 0);
        assert_eq!(
            call(
                &mut emu,
                kernel,
                "GetThreadDescription",
                &[NT_CURRENT_THREAD, output]
            ),
            FACILITY_NT_BIT
        );
        let copy = read_pointer(&emu, output).unwrap();
        assert_eq!(emu.maps.read_wide_string(copy), description);
        assert_eq!(call(&mut emu, kernel, "LocalFree", &[copy]), 0);
        assert_eq!(
            call(&mut emu, base, "SetThreadDescription", &[0, name]),
            FACILITY_NT_BIT | STATUS_INVALID_HANDLE
        );
        assert_eq!(
            call(
                &mut emu,
                base,
                "GetThreadDescription",
                &[NT_CURRENT_THREAD, 0]
            ),
            FACILITY_NT_BIT | STATUS_ACCESS_VIOLATION
        );
    }
}

#[test]
fn stack_guarantee_reports_previous_size_and_only_grows_by_pages() {
    for is64 in [false, true] {
        let (mut emu, output) = prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        let page = PAGE_SIZE as u32;
        let minimum = if is64 { 2 * page } else { page };
        let name = "SetThreadStackGuarantee";
        emu.set_last_error(73);
        for (dll, request, previous) in [
            (base, 0, 0),
            (kernel, 1, 0),
            (base, 2 * page + 1, minimum),
            (kernel, 1, 3 * page),
            (kernel, 0, 3 * page),
        ] {
            assert!(emu.maps.write_dword(output, request));
            assert_eq!(call(&mut emu, dll, name, &[output]), 1);
            assert_eq!(emu.maps.read_dword(output), Some(previous));
            assert_eq!(emu.get_last_error(), 73);
        }
        assert!(emu.maps.write_dword(output, u32::MAX));
        assert_eq!(call(&mut emu, kernel, name, &[output]), 0);
        assert_eq!(emu.maps.read_dword(output), Some(3 * page));
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(call(&mut emu, kernel, name, &[0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
    }
}

#[test]
fn fiber_slots_reuse_indices_and_value2_preserves_last_error() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let kernel = "kernel32.dll";
        let base = "kernelbase.dll";
        let slot = call(&mut emu, kernel, "FlsAlloc", &[0]);
        assert!(slot > 0 && slot < 4080);
        assert_eq!(call(&mut emu, base, "FlsSetValue", &[slot, 123]), 1);
        emu.set_last_error(73);
        for (provider, getter) in [
            (kernel, "FlsGetValue2"),
            (base, "FlsGetValue2"),
            ("ntdll.dll", "RtlFlsGetValue2"),
        ] {
            assert_eq!(call(&mut emu, provider, getter, &[slot]), 123);
            assert_eq!(emu.get_last_error(), 73);
            assert_eq!(call(&mut emu, provider, getter, &[slot + 1]), 0);
            assert_eq!(emu.get_last_error(), 73);
        }
        assert_eq!(call(&mut emu, base, "FlsFree", &[slot]), 1);
        assert_eq!(call(&mut emu, kernel, "FlsAlloc", &[0]), slot);
        assert_eq!(call(&mut emu, base, "FlsGetValue", &[slot]), 0);
        let tls = call(&mut emu, kernel, "TlsAlloc", &[]);
        assert_eq!(call(&mut emu, base, "TlsSetValue", &[tls, 456]), 1);
        emu.set_last_error(73);
        assert_eq!(call(&mut emu, kernel, "TlsGetValue2", &[tls]), 456);
        assert_eq!(emu.get_last_error(), 73);
    }
}

#[test]
fn srw_locks_track_shared_owners_and_exclude_writers() {
    for (wide, library) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll", "ntdll.dll"]
    ) {
        let (mut emu, lock) = helpers::prepare_winapi(wide);
        let mut invoke = |name: &str| {
            if library == "ntdll.dll" {
                helpers::call_winapi_export(&mut emu, library, &format!("Rtl{name}"), &[lock])
            } else {
                helpers::call_winapi_export(&mut emu, library, name, &[lock])
            }
        };
        invoke("InitializeSRWLock");
        assert_eq!(invoke("TryAcquireSRWLockShared"), 1);
        assert_eq!(invoke("TryAcquireSRWLockShared"), 1);
        assert_eq!(invoke("TryAcquireSRWLockExclusive"), 0);
        invoke("ReleaseSRWLockShared");
        assert_eq!(invoke("TryAcquireSRWLockExclusive"), 0);
        invoke("ReleaseSRWLockShared");
        assert_eq!(invoke("TryAcquireSRWLockExclusive"), 1);
        assert_eq!(invoke("TryAcquireSRWLockShared"), 0);
        invoke("ReleaseSRWLockExclusive");
        invoke("AcquireSRWLockShared");
        invoke("ReleaseSRWLockShared");
        invoke("AcquireSRWLockExclusive");
        invoke("ReleaseSRWLockExclusive");
        assert_eq!(emu.maps.read_qword(lock), Some(0));
        if library == "ntdll.dll" {
            helpers::call_winapi_export(&mut emu, library, "RtlAcquireSRWLockExclusive", &[lock]);
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    "kernel32.dll",
                    "TryAcquireSRWLockShared",
                    &[lock]
                ),
                0
            );
            helpers::call_winapi_export(
                &mut emu,
                "kernelbase.dll",
                "ReleaseSRWLockExclusive",
                &[lock],
            );
            assert_eq!(emu.maps.read_qword(lock), Some(0));
        }
    }
}

#[test]
fn interlocked_exchange_and_add_return_the_previous_long() {
    for (wide, library) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, address) = helpers::prepare_winapi(wide);
        emu.maps.write_qword(address, u64::MAX);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "InterlockedExchangeAdd", &[address, 2]),
            u32::MAX as u64
        );
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "InterlockedCompareExchange",
                &[address, 8, 0]
            ),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                library,
                "InterlockedCompareExchange",
                &[address, 8, 1]
            ),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, library, "InterlockedExchange", &[address, 6]),
            8
        );
        assert_eq!(emu.maps.read_qword(address), Some(0xffff_ffff_0000_0006));
    }
}

#[test]
fn timer2_arms_only_a_modifiable_extended_timer_and_obeys_its_deadline() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let due = data + 16;
        let parameters = data + 32;
        emu.maps.write_qword(due, (-50_000i64) as u64);
        emu.maps.write_qword(parameters + 8, 750_000_000);
        let legacy = call(&mut emu, "kernel32.dll", "CreateWaitableTimerW", &[0, 0, 0]);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtSetTimer2",
                &[legacy, due, 0, parameters]
            ),
            STATUS_OBJECT_TYPE_MISMATCH
        );
        for (access, expected) in [
            (SYNCHRONIZE, STATUS_ACCESS_DENIED),
            (SYNCHRONIZE | TIMER_MODIFY_STATE, STATUS_SUCCESS),
        ] {
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "NtCreateTimer2",
                    &[data, 0, 0, TIMER2_ATTRIBUTE_NO_WAKE as u64, access as u64]
                ),
                STATUS_SUCCESS
            );
            let handle = read_pointer(&emu, data).unwrap();
            assert_eq!(
                call(
                    &mut emu,
                    "ntdll.dll",
                    "ZwSetTimer2",
                    &[handle, due, 0, parameters]
                ),
                expected
            );
            if expected == STATUS_ACCESS_DENIED {
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "SetWaitableTimer",
                        &[handle, due, 0, 0, 0, 0]
                    ),
                    0
                );
                assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            }
            if expected == STATUS_SUCCESS {
                emu.maps.write_dword(parameters, 1);
                assert_eq!(
                    call(
                        &mut emu,
                        "ntdll.dll",
                        "NtSetTimer2",
                        &[handle, due, 0, parameters]
                    ),
                    STATUS_INVALID_PARAMETER_3
                );
                assert_eq!(
                    call(&mut emu, "ntdll.dll", "NtSetTimer2", &[handle, due, 0, 1]),
                    STATUS_ACCESS_VIOLATION
                );
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "WaitForSingleObject",
                        &[handle, 4]
                    ),
                    WAIT_TIMEOUT
                );
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "WaitForSingleObject",
                        &[handle, 1]
                    ),
                    WAIT_OBJECT_0
                );
                assert_eq!(
                    call(
                        &mut emu,
                        "kernel32.dll",
                        "WaitForSingleObject",
                        &[handle, 0]
                    ),
                    WAIT_TIMEOUT
                );
            }
            assert_eq!(
                call(&mut emu, "ntdll.dll", "NtClose", &[handle]),
                STATUS_SUCCESS
            );
        }
    }
}

#[test]
fn condition_variables_share_pointer_sized_state_across_nt_and_win32() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let width = if is64 {
            size_of::<u64>()
        } else {
            size_of::<u32>()
        };
        for (dll, init, wake) in [
            (
                "ntdll.dll",
                "RtlInitializeConditionVariable",
                "RtlWakeConditionVariable",
            ),
            (
                "kernel32.dll",
                "InitializeConditionVariable",
                "WakeAllConditionVariable",
            ),
        ] {
            emu.maps.write_bytes(data, &[0xff; 16]);
            call(&mut emu, dll, init, &[data]);
            assert_eq!(read_pointer(&emu, data), Some(0));
            assert_eq!(emu.maps.read_byte(data + width as u64), Some(0xff));
            call(&mut emu, dll, wake, &[data]);
            call(
                &mut emu,
                "ntdll.dll",
                "RtlWakeAllConditionVariable",
                &[data],
            );
            assert_eq!(read_pointer(&emu, data), Some(0));
        }
    }
}

#[test]
fn slist_exports_share_guest_links_depth_and_sequence() {
    const NTDLL: &str = "ntdll.dll";
    for (is64, dll) in iproduct!([false, true], ["kernel32.dll", "kernelbase.dll"]) {
        let (mut emu, head) = prepare_winapi(is64);
        let first = head + 64;
        let second = first + 32;
        let pop = |emu: &mut Emu| call(emu, NTDLL, "RtlInterlockedPopEntrySList", &[head]);
        call(&mut emu, NTDLL, "RtlInitializeSListHead", &[head]);
        assert_eq!(pop(&mut emu), 0);
        assert_eq!(
            call(&mut emu, dll, "InterlockedPushEntrySList", &[head, first]),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                NTDLL,
                "RtlInterlockedPushEntrySList",
                &[head, second]
            ),
            first
        );
        assert_eq!(read_pointer(&emu, second), Some(first));
        assert_eq!(call(&mut emu, dll, "QueryDepthSList", &[head]), 2);
        let counter = if is64 { head } else { head + 4 };
        let sequence = emu.maps.read_dword(counter).unwrap() >> 16;
        assert_ne!(sequence, 0);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(pop(&mut emu), second);
        assert_eq!(emu.maps.read_word(counter), Some(1));
        assert_eq!(emu.maps.read_dword(counter).unwrap() >> 16, sequence);
        assert_eq!(call(&mut emu, NTDLL, "RtlFirstEntrySList", &[head]), first);
        assert_eq!(
            call(&mut emu, dll, "InterlockedPopEntrySList", &[head]),
            first
        );
        assert_eq!(pop(&mut emu), 0);
        assert_eq!(call(&mut emu, NTDLL, "RtlQueryDepthSList", &[head]), 0);
        assert_eq!(
            call(
                &mut emu,
                NTDLL,
                "RtlInterlockedPushEntrySList",
                &[head, first]
            ),
            0
        );
        assert_eq!(call(&mut emu, dll, "InterlockedFlushSList", &[head]), first);
        assert_eq!(pop(&mut emu), 0);
    }
}

#[test]
fn switch_to_thread_yields_only_to_a_runnable_peer_after_api_return() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let switch = |emu: &mut Emu| call(emu, "kernel32.dll", "SwitchToThread", &[]);
        emu.cfg.enable_threading = true;
        assert_eq!(switch(&mut emu), 0);
        let mut peer = emu.current_thread().clone();
        peer.id += 1;
        peer.suspended = true;
        emu.threads.push(peer);
        assert_eq!(switch(&mut emu), 0);
        emu.threads[1].suspended = false;
        emu.cfg.enable_threading = false;
        assert_eq!(switch(&mut emu), 0);
        emu.cfg.enable_threading = true;
        let tick = emu.tick;
        assert_eq!(switch(&mut emu), 1);
        assert_eq!(emu.current_thread_id, 0);
        assert_eq!(emu.tick, tick);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(emu.current_thread_id, 1);
    }
}

#[test]
fn condition_wait_releases_the_srw_lock_and_reacquires_it_before_returning() {
    const KERNEL: &str = "kernel32.dll";
    for (is64, shared) in iproduct!([false, true], [false, true]) {
        let (mut emu, cv) = prepare_winapi(is64);
        let lock = cv + 16;
        let (acquire, mode) = if shared {
            (
                "AcquireSRWLockShared",
                CONDITION_VARIABLE_LOCKMODE_SHARED as u64,
            )
        } else {
            ("AcquireSRWLockExclusive", 0)
        };
        let sleep = |emu: &mut Emu, timeout| {
            call(
                emu,
                "kernelbase.dll",
                "SleepConditionVariableSRW",
                &[cv, lock, timeout, mode],
            )
        };
        call(&mut emu, KERNEL, acquire, &[lock]);
        let held = read_pointer(&emu, lock);
        assert_eq!(sleep(&mut emu, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_TIMEOUT);
        assert_eq!(read_pointer(&emu, lock), held);

        let worker = counter_callback(&mut emu, is64);
        emu.enable_threading(true);
        assert_ne!(
            call(&mut emu, KERNEL, "CreateThread", &[0, 0, worker, 0, 0, 0]),
            0
        );
        sleep(&mut emu, INFINITE as u64);
        assert_eq!(read_pointer(&emu, lock), Some(0));
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        call(&mut emu, KERNEL, "AcquireSRWLockExclusive", &[lock]);
        call(&mut emu, "ntdll.dll", "RtlWakeConditionVariable", &[cv]);
        assert!(!ThreadScheduler::schedule_next_thread(&mut emu));
        call(&mut emu, KERNEL, "ReleaseSRWLockExclusive", &[lock]);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(read_pointer(&emu, lock), held);
        assert_eq!(emu.regs().rax, 1);
        sleep(&mut emu, 5);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        emu.advance_to_guest_tick(emu.tick + 5);
        assert!(ThreadScheduler::schedule_next_thread(&mut emu));
        assert_eq!(read_pointer(&emu, lock), held);
        assert_eq!(emu.regs().rax, 0);
        assert_eq!(emu.get_last_error(), ERROR_TIMEOUT);
    }
}

#[test]
fn execution_state_persists_only_for_continuous_requests_on_the_calling_thread() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let set = |emu: &mut Emu, flags: u32| {
            helpers::call_winapi(emu, Kernel32::SetThreadExecutionState, &[flags as u64]) as u32
        };
        let keep_display = ES_CONTINUOUS | ES_DISPLAY_REQUIRED;
        assert_eq!(set(&mut emu, keep_display), ES_CONTINUOUS);
        assert_eq!(set(&mut emu, ES_SYSTEM_REQUIRED), keep_display);
        assert_eq!(set(&mut emu, ES_USER_PRESENT | ES_CONTINUOUS), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        let mut emu = roundtrip_snapshot(&emu);
        emu.threads.push(ThreadContext::new(17, emu.cfg.arch));
        emu.current_thread_id = 1;
        assert_eq!(set(&mut emu, ES_SYSTEM_REQUIRED), ES_CONTINUOUS);
        emu.current_thread_id = 0;
        assert_eq!(set(&mut emu, ES_CONTINUOUS), keep_display);
        assert_eq!(set(&mut emu, ES_SYSTEM_REQUIRED), ES_CONTINUOUS);
    }
}
