#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;

use goblin::elf::Elf;
use goblin::elf::header::{EI_CLASS, ELFCLASS64, EM_X86_64};

use crate::emu64;
use crate::tests::helpers;

/// Full end-to-end emulation of the host's real `/bin/ls` in `--libc` mode
/// (execute the genuine ld.so + libc, intercepting only at `syscall`).
///
/// Requires the host x86-64 ELF and its matching system libraries.
#[test]
#[ignore = "environment-dependent: emulates the host's real /bin/ls over its real glibc, so \
            success hinges on the exact glibc/coreutils build. Reliable on a tuned host (Arch), \
            but the CI runners' glibc diverges. Run on demand with --ignored."]
fn elf64lin_real_ls_full_emulation() {
    helpers::setup();

    let ls = "/bin/ls";

    let bytes = fs::read(ls).expect("read the host /bin/ls");
    let header = Elf::parse_header(&bytes).expect("parse the host ELF header");
    assert_eq!(header.e_machine, EM_X86_64);
    assert_eq!(header.e_ident[EI_CLASS], ELFCLASS64);

    let mut emu = emu64();
    emu.set_linux_host_files(true);
    emu.cfg.linux_real_libc = true;
    // Guard against a runaway loop: a clean `ls` of a small directory settles
    // well under this many emulated instructions.
    emu.max_pos = Some(20_000_000);
    emu.load_code(ls).expect("load ls");

    assert!(emu.cfg.arch.is_x64());
    assert!(emu.os.is_linux(), "expected the Linux loader path");
    assert!(emu.ld_bootstrap, "expected the host dynamic loader");

    emu.run(None).expect("run ls");

    // The process must have reached the `exit`/`exit_group` syscall (which
    // calls `emu.stop()`), not hit the instruction cap.
    assert!(
        emu.max_pos.is_none_or(|cap| emu.pos < cap),
        "ls did not terminate: hit the {:?}-instruction cap at pos {}",
        emu.max_pos,
        emu.pos
    );
    assert_eq!(
        emu.processes.exit_status,
        Some(0),
        "ls should exit successfully"
    );
}
