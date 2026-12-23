use std::{env, process::Command};

use crate::api::abi::windows::WindowsAbi::WinSyscall;
use crate::api::windows::policy::{self, ApiMode, ApiRoute};
use crate::tests::helpers::{call_winapi_import, invoke_winapi_import, setup};
use crate::winapi::catalog::Kernel32;
use crate::winapi::common::nt_api::NtApi;
use crate::windows::constants::errors::STATUS_INVALID_HANDLE;
use crate::{emu32, emu64};

const CHILD: &str = "MWEMU_MEMORY_API_LOGGING_CHILD";

fn exercise_calls() {
    setup();
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.cfg.console_enabled = false;
        emu.cfg.nocolors = true;
        emu.cfg.verbose = 1;
        if is64 {
            emu.init_stack64();
        } else {
            emu.init_stack32();
        }
        call_winapi_import(
            &mut emu,
            "kernel32.dll",
            "VirtualAllocEx",
            &[0x1234, 0, 0x2000, 0x3000, 4],
        );
        assert_eq!(emu.regs().rax, 0);
        call_winapi_import(
            &mut emu,
            "ntdll.dll",
            "ZwProtectVirtualMemory",
            &[0x1234, 0, 0, 0x20, 0x4242],
        );
        assert_eq!(emu.regs().rax, STATUS_INVALID_HANDLE);
        call_winapi_import(&mut emu, "kernelbase.dll", "SetFileApisToOEM", &[]);
        assert!(emu.oem_file_names);
        assert_eq!(
            call_winapi_import(&mut emu, "kernel32.dll", "AreFileApiIsAnsi", &[]),
            0
        );
        for name in ["GetFullPathNameA", "GetFullPathNameW"] {
            call_winapi_import(&mut emu, "kernelbase.dll", name, &[0; 4]);
        }

        // A direct call must not inherit the name of the outer guest import.
        policy::begin_call(
            &mut emu,
            "kernelbase.dll",
            "AreFileApisANSI",
            0,
            ApiRoute::Import,
        );
        Kernel32::SetFileApisToANSI.invoke(&mut emu);
        assert!(!emu.oem_file_names);
        assert_eq!(
            call_winapi_import(&mut emu, "kernelbase.dll", "AreFileApisANSI", &[]),
            1
        );

        let stack = emu.regs().rsp;
        emu.regs_mut().rax = 0xdeadbeef;
        if is64 {
            emu.regs_mut().rcx = 0;
        } else {
            emu.stack_push32(0);
        }
        invoke_winapi_import(&mut emu, "msvcrt.dll", "free");
        assert_eq!(emu.regs().rax, 0xdeadbeef);
        if !is64 {
            assert_eq!(emu.stack_pop32(false), Some(0));
        }
        assert_eq!(emu.regs().rsp, stack);
        for mode in [ApiMode::SimulateFail, ApiMode::Strict] {
            emu.set_api_mode(mode);
            if is64 {
                emu.regs_mut().rcx = 0x1122_3344_5566_7788;
            } else {
                emu.stack_push32(0x1122_3344);
                emu.stack_push32(0x5566_7788);
            }
            invoke_winapi_import(&mut emu, "advapi32.dll", "UnregisterTraceGuids");
            assert_eq!(emu.api_policy.stopped(), mode == ApiMode::Strict);
            if mode == ApiMode::Strict {
                emu.api_policy = Default::default();
                emu.set_sp(stack);
            }
        }
        emu.cfg.verbose = 0;
        call_winapi_import(&mut emu, "kernel32.dll", "VirtualFree", &[0, 0, 0x8000]);
    }
    let mut emu = emu64();
    emu.cfg.console_enabled = false;
    emu.cfg.nocolors = true;
    emu.cfg.verbose = 0;
    emu.init_stack64();
    emu.regs_mut().rax = 0x123;
    emu.regs_mut().rcx = 0x1234;
    emu.regs_mut().rdx = 0;
    emu.regs_mut().r8 = 0;
    emu.regs_mut().r9 = 0x3000;
    let stack = emu.regs().rsp;
    // Syscall stack arguments start at +0x28, unlike API arguments at +0x20.
    for (offset, value) in [(0x20, 0xbad), (0x28, 4), (0x30, 0xaabbccdd), (0x38, 0xee)] {
        assert!(emu.maps.write_qword(stack + offset, value));
    }
    assert!(NtApi::NtAllocateVirtualMemoryEx.invoke(&mut emu, WinSyscall));
    assert_eq!(emu.regs().rax, STATUS_INVALID_HANDLE);
    assert_eq!(emu.regs().rsp, stack);
}

#[test]
fn memory_api_trace_preserves_names_arguments_and_verbosity() {
    if env::var_os(CHILD).is_some() {
        exercise_calls();
        return;
    }
    // A separate process isolates the global logger from the rest of the suite.
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "tests::unit::memory_api_logging::memory_api_trace_preserves_names_arguments_and_verbosity", "--nocapture"])
        .env(CHILD, "1").env("RUST_LOG", "trace").output().unwrap();
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        logs
    );
    for expected in [
        "kernelbase!SetFileApisToOEM",
        "kernel32!AreFileApiIsAnsi",
        "kernelbase!GetFullPathNameA => ",
        "kernelbase!GetFullPathNameW => ",
        "kernel32!SetFileApisToANSI",
        "kernelbase!AreFileApisANSI",
        "kernel32!VirtualAllocEx(process=0x1234, address=0x0, size=0x2000, flags=0x3000, protection=0x4) = 0x0",
        "ntdll!ZwProtectVirtualMemory(process=0x1234, base_ptr=0x0, size_ptr=0x0, protection=0x20, old_protection=0x4242) = 0xc0000008",
        "msvcrt!free(address=0x0)",
    ] {
        assert_eq!(logs.matches(expected).count(), 2, "{logs}");
    }
    assert_eq!(
        logs.matches(
            "unsupported advapi32.dll!UnregisterTraceGuids(registration_handle=0x1122334455667788)"
        )
        .count(),
        4,
        "{logs}"
    );
    assert!(logs.contains("syscall 0x123: NtAllocateVirtualMemoryEx(process=0x1234, base_ptr=0x0, size_ptr=0x0, flags=0x3000, protection=0x4, parameters=0xaabbccdd, parameter_count=0xee) = 0xc0000008"), "{logs}");
    assert!(!logs.contains("kernel32!SetFileApisToOEM"), "{logs}");
    assert!(!logs.contains("kernelbase!kernel32!"), "{logs}");
    assert!(!logs.contains("VirtualFree("), "{logs}");
    assert!(!logs.contains("free(address=0x0) ="), "{logs}");
    assert!(!logs.contains('\u{1b}'), "{logs}");
}
