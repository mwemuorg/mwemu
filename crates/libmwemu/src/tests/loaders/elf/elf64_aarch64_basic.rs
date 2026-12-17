use std::env;
use std::fs;

use crate::arch::OperatingSystem;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EBADF, ECHILD};
use crate::syscall::linux::constants::io::{EFD_CLOEXEC, F_GETFD};
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::system::SIGCHLD;
use crate::syscall::linux::syscall_aarch64;
use crate::tests::helpers;
use crate::{emu, emu_aarch64};

/// Full ELF64 AArch64 binary for:
///   mov x0, #1
///   mov x1, #1
///   add x2, x0, x1
///   mov x8, #93
///   svc #0
/// Compiled with: zig cc -target aarch64-linux -static -nostdlib -Wl,--strip-all
const ELF64_AARCH64_ADD: &[u8] = include_bytes!("../../fixtures/elf64_aarch64_add.bin");

#[test]
fn elf64_aarch64_load_and_execute() {
    helpers::setup();

    let tmp = env::temp_dir().join("mwemu_test_elf64_aarch64_add.bin");
    fs::write(&tmp, ELF64_AARCH64_ADD).unwrap();

    let mut emu = emu_aarch64();
    emu.load_code(tmp.to_str().unwrap()).unwrap();

    assert!(emu.cfg.arch.is_aarch64());

    // Step through: mov x0, #1
    emu.step();
    assert_eq!(emu.regs_aarch64().x[0], 1);

    // mov x1, #1
    emu.step();
    assert_eq!(emu.regs_aarch64().x[1], 1);

    // add x2, x0, x1
    emu.step();
    assert_eq!(emu.regs_aarch64().x[2], 2);

    // mov x8, #93 (exit syscall number)
    emu.step();
    assert_eq!(emu.regs_aarch64().x[8], 93);

    // svc #0 (syscall)
    emu.step();
}

#[test]
fn aarch64_clone3_exec_and_wait_preserve_the_parent_image_and_descriptors() {
    const CODE: u64 = 0x400000;
    const DATA: u64 = 0x500000;
    const ARGS_SIZE: u64 = 64;
    const EXIT_SIGNAL: u64 = 4 * size_of::<u64>() as u64;
    const PATH: u64 = DATA + ARGS_SIZE;
    const PROGRAM: &str = "/app/child";
    const SVC: [u8; 4] = [1, 0, 0, 0xd4];

    fn syscall(emu: &mut emu::Emu, nr: u64, args: [u64; 3]) -> u64 {
        let regs = &mut emu.regs_aarch64_mut().x;
        regs[..3].copy_from_slice(&args);
        regs[8] = nr;
        syscall_aarch64::gateway(emu);
        emu.regs_aarch64().x[0]
    }

    helpers::setup();
    let mut emu = emu_aarch64();
    emu.os = OperatingSystem::Linux;
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.linux_files
        .as_mut()
        .unwrap()
        .mount_executable(PROGRAM, ELF64_AARCH64_ADD)
        .unwrap();
    emu.maps
        .create_map("parent code", CODE, 16, Permission::READ_WRITE_EXECUTE)
        .unwrap();
    emu.maps
        .create_map("parent data", DATA, 256, Permission::READ_WRITE)
        .unwrap();
    emu.set_pc(CODE);
    assert!(emu.maps.write_bytes(CODE, &SVC));
    assert!(emu.maps.write_bytes(CODE + SVC.len() as u64, &SVC));
    assert!(emu.maps.write_qword(DATA + EXIT_SIGNAL, SIGCHLD));
    assert!(emu.maps.write_bytes(PATH, PROGRAM.as_bytes()));
    let parent = emu.processes.pid;
    let fd = syscall(&mut emu, NRA64_EVENTFD2, [1, EFD_CLOEXEC as u64, 0]);
    let alias = syscall(&mut emu, NRA64_DUP, [fd, 0, 0]);
    assert!(alias > fd && alias < i32::MAX as u64);
    let regs = &mut emu.regs_aarch64_mut().x;
    regs[8] = NRA64_CLONE3;
    regs[..2].copy_from_slice(&[DATA, ARGS_SIZE]);
    assert!(emu.step());
    let child = emu.processes.pid;
    assert_ne!(child, parent);
    assert_eq!(emu.regs_aarch64().x[0], 0);
    let regs = &mut emu.regs_aarch64_mut().x;
    regs[8] = NRA64_EXECVE;
    regs[..3].copy_from_slice(&[PATH, 0, 0]);
    assert!(emu.step());
    assert!(!emu.maps.is_mapped(DATA));
    assert_eq!(
        syscall(&mut emu, NRA64_FCNTL, [fd, F_GETFD as u64, 0]),
        EBADF
    );
    assert_eq!(
        syscall(&mut emu, NRA64_FCNTL, [alias, F_GETFD as u64, 0]),
        0
    );
    for _ in 0..5 {
        assert!(emu.step());
    }
    assert_eq!(emu.processes.pid, parent);
    assert_eq!(emu.pc(), CODE + SVC.len() as u64);
    assert_eq!(emu.regs_aarch64().x[0], child);
    assert_eq!(syscall(&mut emu, NRA64_READ, [fd, DATA, 8]), 8);
    assert_eq!(emu.maps.read_qword(DATA), Some(1));
    emu.regs_aarch64_mut().x[3] = 0;
    assert_eq!(syscall(&mut emu, NRA64_WAIT4, [child, DATA, 0]), child);
    assert_eq!(emu.maps.read_dword(DATA), Some(1 << 8));
    assert_eq!(syscall(&mut emu, NRA64_WAIT4, [child, 0, 0]), ECHILD);
}
