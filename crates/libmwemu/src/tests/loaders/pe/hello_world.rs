use std::cell::RefCell;
use std::rc::Rc;

use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::tests::helpers;
use crate::tests::loaders::{
    HELLO_INSTRUCTION_LIMIT, check_hello, with_hello, write_hello_fixture,
};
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
