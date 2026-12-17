use crate::api::abi::unix::SYSTEM_V_STACK_ALIGNMENT;
use crate::api::macos::libsystem::HOOK_MAP;
use crate::arch::{Arch, OperatingSystem};
use crate::macosapi::{self, MAIN_RETURN};
use crate::tests::loaders::{assert_hello_exit, with_hello};
use crate::threading::process::exit_status;

/// Raw macOS x86_64 syscall hello world (no libc, no dylibs).
/// Built from `fixtures/macho64_x86_64_hello_raw.s`.
const HELLO_RAW_X64: &[u8] = include_bytes!("../../fixtures/macho64_x86_64_hello_raw.bin");

/// macOS x86_64 libc-linked hello world using `puts`.
/// Built from `fixtures/macho64_x86_64_hello.c`.
const HELLO_LIBC_X64: &[u8] = include_bytes!("../../fixtures/macho64_x86_64_hello.bin");

#[test]
fn macho64_x64_hello_raw_syscall() {
    with_hello(
        Arch::X86_64,
        OperatingSystem::MacOS,
        "mwemu_test_macho64_x64_hello_raw.bin",
        HELLO_RAW_X64,
        |emu| {
            assert_hello_exit(emu, b"Hello, World!\n", 0);
        },
    );
}

#[test]
fn macho64_x64_hello_libc_intercepts_puts() {
    with_hello(
        Arch::X86_64,
        OperatingSystem::MacOS,
        "mwemu_test_macho64_x64_hello_libc.bin",
        HELLO_LIBC_X64,
        |emu| {
            let macho = emu.macho64.as_ref().expect("loaded Mach-O image");
            let (&address, _) = macho
                .addr_to_symbol
                .iter()
                .find(|(_, name)| name.trim_start_matches('_') == "puts")
                .expect("resolved puts");
            let library = emu.maps.get_addr_name(address).expect("mapped puts");
            assert_eq!(library, HOOK_MAP);
            assert_hello_exit(emu, b"Hello, macOS x86_64!\n", 0);
        },
    );
}

#[test]
fn hello_mac_x64_main_returns_status_in_eax() {
    with_hello(
        Arch::X86_64,
        OperatingSystem::MacOS,
        "mwemu_hello_mac_x64_return",
        HELLO_LIBC_X64,
        |emu| {
            let sp = emu.sp();
            let ret = macosapi::sentinel_addr(emu, MAIN_RETURN).unwrap();
            assert_eq!(emu.maps.read_qword(sp), Some(ret));
            let caller_sp = sp + size_of::<u64>() as u64;
            assert_eq!(caller_sp % SYSTEM_V_STACK_ALIGNMENT, 0);
            let argv = emu.regs().rsi;
            let name = emu.maps.read_qword(argv).unwrap();
            assert_eq!(emu.maps.read_string(name), emu.cfg.filename);
            assert_eq!(emu.regs().rdi, 1);
            // Model RET with a value distinct from argc in RDI.
            emu.set_sp(caller_sp);
            emu.regs_mut().rax = 7;
            assert!(emu.set_rip_with_check(ret, false));
            assert_eq!(emu.sp(), caller_sp);
            assert_eq!(emu.processes.exit_status, Some(exit_status(7)));
        },
    );
}
