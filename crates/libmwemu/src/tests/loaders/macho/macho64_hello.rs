use crate::api::macos::libsystem::HOOK_MAP;
use crate::arch::{Arch, OperatingSystem};
use crate::tests::loaders::{assert_hello_exit, with_hello};

/// Raw syscall hello world (no libc, no dylibs):
///   mov x0, #1; adrp x1, msg@PAGE; add x1, x1, msg@PAGEOFF; mov x2, #14;
///   mov x16, #4; svc #0x80; mov x0, #0; mov x16, #1; svc #0x80
/// Compiled with: cc -arch arm64 -nostdlib -static -e _start -o test hello_raw.s
const HELLO_RAW: &[u8] = include_bytes!("../../fixtures/macho64_aarch64_hello_raw.bin");

/// Standard hello world using printf and libSystem.B.dylib:
///   int main() { printf("Hello, World!\n"); return 0; }
/// Compiled with: cc -arch arm64 -o test hello.c
const HELLO_LIBC: &[u8] = include_bytes!("../../fixtures/macho64_aarch64_hello.bin");

#[test]
fn macho64_hello_raw_syscall() {
    with_hello(
        Arch::Aarch64,
        OperatingSystem::MacOS,
        "mwemu_test_macho64_hello_raw.bin",
        HELLO_RAW,
        |emu| {
            assert_hello_exit(emu, b"Hello, World!\n", 0);
        },
    );
}

#[test]
fn macho64_hello_libc_intercepts_printf() {
    with_hello(
        Arch::Aarch64,
        OperatingSystem::MacOS,
        "mwemu_test_macho64_hello_libc.bin",
        HELLO_LIBC,
        |emu| {
            let macho = emu.macho64.as_ref().expect("loaded Mach-O image");
            let (&address, _) = macho
                .addr_to_symbol
                .iter()
                .find(|(_, name)| name.trim_start_matches('_') == "printf")
                .expect("resolved printf");
            let library = emu.maps.get_addr_name(address).expect("mapped printf");
            assert_eq!(library, HOOK_MAP);
            assert_hello_exit(emu, b"Hello, World!\n", 0);
        },
    );
}
