use std::collections::BTreeMap;
use std::fs;

use goblin::elf::Elf;
use goblin::elf::header::{ET_DYN, ET_EXEC};
use goblin::elf::program_header::{PT_INTERP, PT_LOAD, PT_NULL};
use tempfile::NamedTempFile;

use crate::api::linux::libc::HOOK_MAP;
use crate::emu64;
use crate::syscall::linux::constants::elf::{AT_BASE, AT_ENTRY, AT_NULL, AT_PHDR};
use crate::syscall::linux::constants::errors::ENOEXEC;
use crate::tests::helpers;
use crate::tests::loaders::{HELLO_INSTRUCTION_LIMIT, assert_hello_exit};

/// Dynamic Linux x86_64 hello world using `puts`, built from
/// `fixtures/elf64_x86_64_linux_hello.c`.
const ELF64_LINUX_X64_HELLO: &[u8] = include_bytes!("../../fixtures/elf64_x86_64_linux_hello.bin");

#[test]
fn elf64lin_dynamic_hello_puts_bridge() {
    helpers::setup();

    let tmp = NamedTempFile::new().unwrap();
    fs::write(tmp.path(), ELF64_LINUX_X64_HELLO).unwrap();

    let mut emu = emu64();
    emu.cfg.linux_real_libc = false;
    emu.load_code(tmp.path().to_str().unwrap()).unwrap();
    assert!(!emu.ld_bootstrap);

    assert!(emu.cfg.arch.is_x64());
    assert!(emu.os.is_linux(), "expected Linux loader path");
    assert!(emu.elf64.is_some(), "ELF metadata should be loaded");

    let elf = emu.elf64.as_ref().unwrap();
    assert!(
        elf.needed_libs.iter().any(|lib| lib == "libc.so.6"),
        "expected libc.so.6 in DT_NEEDED, got {:?}",
        elf.needed_libs
    );

    for name in ["__libc_start_main", "puts"] {
        let address = elf.sym_to_addr[name];
        assert_eq!(emu.maps.get_addr_name(address), Some(HOOK_MAP), "{name}");
    }

    emu.cfg.max_instructions = Some(HELLO_INSTRUCTION_LIMIT);
    assert_hello_exit(&mut emu, b"Hello, Linux x86_64!\n", 7);
}

#[test]
fn host_interpreter_requires_explicit_file_access() {
    helpers::setup();
    // A short relative name fits in the existing PT_INTERP slot on every host.
    let interpreter = NamedTempFile::new_in(".").unwrap();
    fs::write(interpreter.path(), interpreter_image()).unwrap();
    let name = interpreter
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .as_bytes();
    let mut image = ELF64_LINUX_X64_HELLO.to_vec();
    let program = Elf::parse(&image).unwrap();
    let header = program
        .program_headers
        .iter()
        .find(|h| h.p_type == PT_INTERP)
        .unwrap();
    let start = header.p_offset as usize;
    let end = start + header.p_filesz as usize;
    let slot = &mut image[start..end];
    assert!(name.len() < slot.len());
    slot.fill(0);
    slot[..name.len()].copy_from_slice(name);
    let executable = NamedTempFile::new().unwrap();
    fs::write(executable.path(), image).unwrap();

    for (allow_host, guest_fs, expected) in [
        (false, false, false),
        (true, false, true),
        (true, true, false),
    ] {
        let mut emu = emu64();
        emu.cfg.linux_real_libc = true;
        if allow_host {
            emu.set_linux_host_files(true);
        }
        if guest_fs {
            emu.set_linux_files(Vec::new(), Vec::new());
        }
        emu.load_code(executable.path().to_str().unwrap()).unwrap();
        assert_eq!(
            emu.ld_bootstrap, expected,
            "host={allow_host} guest_fs={guest_fs}"
        );
    }
}

fn interpreter_image() -> Vec<u8> {
    const PIE: &[u8] = include_bytes!("../../fixtures/hello_linux_x64");
    let program = Elf::parse(PIE).unwrap();
    assert_eq!(program.header.e_type, ET_DYN);
    let mut linker_bytes = PIE.to_vec();
    // A standalone interpreter has no PT_INTERP of its own.
    let interp_index = program
        .program_headers
        .iter()
        .position(|p| p.p_type == PT_INTERP)
        .unwrap();
    let offset =
        program.header.e_phoff as usize + interp_index * program.header.e_phentsize as usize;
    linker_bytes[offset..offset + 4].copy_from_slice(&PT_NULL.to_le_bytes());
    linker_bytes
}

#[test]
fn guest_exec_starts_amd64_interpreter_with_main_entry_and_headers() {
    let linker_bytes = interpreter_image();
    let linker = Elf::parse(&linker_bytes).unwrap();

    for kind in [ET_EXEC, ET_DYN] {
        let mut main_bytes = ELF64_LINUX_X64_HELLO.to_vec();
        main_bytes[16..18].copy_from_slice(&kind.to_le_bytes());
        let main = Elf::parse(&main_bytes).unwrap();
        let mut emu = emu64();
        emu.cfg.exe_name = "/app".to_owned();
        emu.cfg.linux_real_libc = false;
        emu.set_linux_files(Vec::new(), Vec::new());
        assert_eq!(
            emu.load_guest_elf64("/app", &main_bytes, &main, None),
            Err(ENOEXEC)
        );
        emu.load_guest_elf64("/app", &main_bytes, &main, Some(&linker_bytes))
            .unwrap();

        let words = |slot: u64| emu.maps.read_qword(emu.sp() + slot * 8).unwrap();
        assert_eq!(words(0), 1);
        let auxv: BTreeMap<_, _> = (4..)
            .step_by(2)
            .map(|i| (words(i), words(i + 1)))
            .take_while(|(tag, _)| *tag != AT_NULL)
            .collect();
        let main_bias = emu.elf_image_base().unwrap();
        assert_eq!(main_bias != 0, kind == ET_DYN);
        assert_eq!(auxv[&AT_ENTRY], main_bias + main.entry);
        let first = main
            .program_headers
            .iter()
            .find(|p| p.p_type == PT_LOAD && p.p_offset == 0)
            .unwrap();
        assert_eq!(
            auxv[&AT_PHDR],
            main_bias + first.p_vaddr + main.header.e_phoff
        );
        let ld_entry = auxv[&AT_BASE] + linker.entry;
        assert_eq!(emu.pc(), ld_entry);
        emu.set_pc(auxv[&AT_ENTRY]);
        assert!(emu.set_rip_with_check(ld_entry, true));
        assert_eq!(emu.pc(), ld_entry);
        assert!(!emu.force_break);
        assert_ne!(auxv[&AT_ENTRY], emu.pc());
        assert!(
            emu.maps
                .get_mem_by_addr(emu.pc())
                .unwrap()
                .permission_at(emu.pc())
                .can_execute()
        );
    }
    let mut emu = emu64();
    emu.load_guest_elf64("/loader", &linker_bytes, &linker, None)
        .unwrap();
    assert_eq!(emu.pc(), emu.elf_image_base().unwrap() + linker.entry);
}
