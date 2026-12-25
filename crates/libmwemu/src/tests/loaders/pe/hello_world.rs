use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use tempfile::tempdir;

use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::tests::helpers;
use crate::tests::loaders::{
    HELLO_INSTRUCTION_LIMIT, HELLO_OUTPUT, check_hello, with_hello, write_hello_fixture,
};
use crate::winapi::catalog::Kernel32;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::windows::constants::process::{INFINITE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use crate::windows::structures::{Structure, TEB64};
use crate::{ApiMode, emu64};

const HELLO_WIN_X86: &[u8] = include_bytes!("../../fixtures/hello_win_x86.exe");
const HELLO_WIN_X64: &[u8] = include_bytes!("../../fixtures/hello_win_x64.exe");
const HELLO_WIN_ARM64: &[u8] = include_bytes!("../../fixtures/hello_win_arm64.exe");

fn check_arm64_teb(emu: &Emu) {
    let teb = emu.windows_teb().expect("the initial thread has a TEB");
    assert_eq!(emu.regs_aarch64().x[18], teb);
    let tib = TEB64::load(teb, &emu.maps).unwrap().nt_tib;
    assert_eq!(tib.self_pointer, teb);
    assert_eq!(tib.stack_base, emu.sp());
    assert_eq!(tib.stack_limit, emu.maps.get_mem("stack").get_base());
    assert!(tib.stack_limit < tib.stack_base);
}

fn run_hello(arch: Arch, name: &str, bytes: &[u8]) {
    with_hello(arch, OperatingSystem::Windows, name, bytes, move |emu| {
        assert!(emu.maps.get_map_by_name("ucrtbase.pe").is_some());
        if arch == Arch::Aarch64 {
            check_arm64_teb(emu);
        }
        check_hello(emu);
    });
}

#[test]
fn hello_win_x86() {
    helpers::fixture_maps32();
    run_hello(Arch::X86, "mwemu_hello_win_x86.exe", HELLO_WIN_X86);
}

#[test]
fn hello_win_x64() {
    helpers::fixture_maps64();
    run_hello(Arch::X86_64, "mwemu_hello_win_x64.exe", HELLO_WIN_X64);
}

#[test]
fn hello_win_arm64() {
    helpers::fixture_maps_arm64();
    run_hello(Arch::Aarch64, "mwemu_hello_win_arm64.exe", HELLO_WIN_ARM64);
}

#[test]
fn hello_win_x64_runs_tls_callbacks() {
    helpers::setup();
    helpers::fixture_maps64();
    let path = write_hello_fixture("mwemu_hello_win_x64_tls.exe", HELLO_WIN_X64);

    helpers::run_with_timeout(helpers::TEST_BUDGET, move || {
        let mut emu = emu64();
        emu.set_api_mode(ApiMode::Strict);
        emu.cfg.max_instructions = Some(HELLO_INSTRUCTION_LIMIT);
        let visited = Rc::new(RefCell::new(Vec::new()));
        let callbacks = Rc::clone(&visited);
        emu.hooks.on_pre_instruction(move |emu, pc, _, _| {
            if emu.tls_callbacks.contains(&pc) {
                callbacks.borrow_mut().push(pc);
            }
            true
        });

        emu.load_code(path.to_str().unwrap())
            .expect("run x64 TLS callbacks");
        assert_eq!(emu.tls_callbacks.len(), 2);
        assert_eq!(*visited.borrow(), emu.tls_callbacks);
        let image = emu.pe64.as_ref().expect("loaded x64 image");
        assert_eq!(emu.pc(), emu.base + image.opt.address_of_entry_point as u64);
    })
    .expect("hello_win_x64_runs_tls_callbacks exceeded wall-clock budget");
}

#[test]
fn wait_or_parent_exit_runs_the_created_image_once_across_windows_abis() {
    helpers::setup();
    helpers::fixture_maps32();
    helpers::fixture_maps64();
    helpers::fixture_maps_arm64();
    helpers::run_with_timeout(helpers::TEST_BUDGET, || {
        for (parent64, image, detached) in [
            (false, HELLO_WIN_X64, false),
            (true, HELLO_WIN_X86, false),
            (true, HELLO_WIN_ARM64, false),
            (false, HELLO_WIN_X64, true),
            (true, HELLO_WIN_X86, true),
        ] {
            let root = tempdir().unwrap();
            let path = root.path().join("c").join("hello.exe");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, image).unwrap();
            let (mut emu, name) = helpers::prepare_file_api(parent64, root.path());
            emu.set_api_mode(ApiMode::Strict);
            emu.cfg.maps_folder = if parent64 {
                helpers::win64_maps_folder()
            } else {
                helpers::win32_maps_folder()
            };
            emu.cfg.max_instructions = Some(HELLO_INSTRUCTION_LIMIT);
            let startup = name + 0x100;
            let info = name + 0x200;
            let status = name + 0x300;
            emu.maps.write_wide_string(name, r"C:\hello.exe");
            helpers::call_winapi(&mut emu, Kernel32::GetStartupInfoW, &[startup]);
            assert_eq!(
                helpers::call_winapi(
                    &mut emu,
                    Kernel32::CreateProcessW,
                    &[name, 0, 0, 0, 0, 0, 0, 0, startup, info]
                ),
                1
            );
            let process = read_pointer(&emu, info).unwrap();
            let thread = read_pointer(&emu, info + pointer_size(&emu)).unwrap();
            fs::write(&path, b"replaced after CreateProcess").unwrap();
            if detached {
                for handle in [thread, process] {
                    assert_eq!(
                        helpers::call_winapi(&mut emu, Kernel32::CloseHandle, &[handle]),
                        1
                    );
                }
                assert!(emu.emulated_stdout.is_empty());
                helpers::with_winapi_args(
                    &mut emu,
                    |emu| helpers::invoke_winapi_export(emu, "kernel32.dll", "ExitProcess"),
                    &[7],
                );
                assert_eq!(emu.current_thread().exit_value, Some(7));
                assert_eq!(emu.emulated_stdout, HELLO_OUTPUT);
                assert!(emu.handle_management.detached_children().is_empty());
                continue;
            }
            let wait = |emu: &mut Emu, handle, timeout| {
                helpers::call_winapi(emu, Kernel32::WaitForSingleObject, &[handle, timeout])
            };
            let parent_memory = emu.maps.backing_bytes_used();
            let parent_clock = emu.guest_elapsed();
            assert_eq!(wait(&mut emu, process, 0), WAIT_TIMEOUT);
            assert!(emu.emulated_stdout.is_empty());
            assert_eq!(wait(&mut emu, thread, INFINITE as u64), WAIT_OBJECT_0);
            let instructions = emu.instruction_count;
            assert!(instructions > 0 && instructions < HELLO_INSTRUCTION_LIMIT);
            assert_eq!(wait(&mut emu, process, INFINITE as u64), WAIT_OBJECT_0);
            assert_eq!(emu.instruction_count, instructions);
            assert_eq!(emu.emulated_stdout, HELLO_OUTPUT);
            assert_eq!(emu.maps.backing_bytes_used(), parent_memory);
            assert!(emu.guest_elapsed() > parent_clock);
            assert!(emu.guest_file_metadata(r"C:\hello.exe").is_ok());
            assert!(!emu.process_terminated);
            for (handle, query) in [
                (process, Kernel32::GetExitCodeProcess),
                (thread, Kernel32::GetExitCodeThread),
            ] {
                emu.maps.write_dword(status, u32::MAX);
                assert_eq!(helpers::call_winapi(&mut emu, query, &[handle, status]), 1);
                assert_eq!(emu.maps.read_dword(status), Some(0));
            }
        }
    })
    .unwrap();
}
