use std::env;
use std::fs;
use std::path::PathBuf;

use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::tests::helpers;
use crate::threading::process::exit_status;
use crate::{ApiMode, emu_aarch64, emu32, emu64};

mod elf;
mod macho;
mod pe;

const HELLO_INSTRUCTION_LIMIT: u64 = 4_096;
const HELLO_OUTPUT: &[u8] = b"Hello, world!\n";

fn with_hello(
    arch: Arch,
    os: OperatingSystem,
    name: &str,
    bytes: &[u8],
    check: impl FnOnce(&mut Emu) + Send + 'static,
) {
    helpers::setup();
    let path = write_hello_fixture(name, bytes);
    helpers::run_with_timeout(helpers::TEST_BUDGET, move || {
        let mut emu = match arch {
            Arch::X86 => emu32(),
            Arch::X86_64 => emu64(),
            Arch::Aarch64 => emu_aarch64(),
        };
        emu.set_api_mode(ApiMode::Strict);
        emu.cfg.max_instructions = Some(HELLO_INSTRUCTION_LIMIT);
        emu.load_code(path.to_str().unwrap())
            .expect("load hello-world fixture");
        assert_eq!(emu.cfg.arch, arch);
        assert_eq!(emu.os, os);
        let entry = emu.pc();
        assert_ne!(entry, 0);
        let code = emu.maps.get_mem_by_addr(entry).expect("mapped entry point");
        assert!(code.can_read());
        if os.is_macos() {
            assert_eq!(emu.maps.get_addr_name(entry), Some("__TEXT"));
        }
        check(&mut emu);
    })
    .expect("hello-world fixture exceeded wall-clock budget");
}

fn assert_hello_exit(emu: &mut Emu, stdout: &[u8], code: u64) {
    let result = emu.run(None);
    assert!(
        !emu.api_stopped(),
        "API stop at {:#x}: {:?}, {:?}",
        emu.pc(),
        emu.api_policy.last_outcome,
        emu.unix_api
    );
    result.expect("run hello-world fixture");
    assert_eq!(
        emu.emulated_stdout,
        stdout,
        "guest stdout at {:#x} after {} instructions: {:?}",
        emu.pc(),
        emu.pos,
        String::from_utf8_lossy(&emu.emulated_stdout)
    );
    if emu.os.is_windows() {
        assert_eq!(emu.current_thread().exit_value, Some(code));
    } else {
        assert_eq!(emu.processes.exit_status, Some(exit_status(code)));
    }
}

fn check_hello(emu: &mut Emu) {
    assert_hello_exit(emu, HELLO_OUTPUT, 0);
}

// The three formats share the C source in examples/hello-world/.
fn write_hello_fixture(name: &str, bytes: &[u8]) -> PathBuf {
    let path = env::temp_dir().join(name);
    fs::write(&path, bytes).expect("write hello-world fixture");
    path
}
