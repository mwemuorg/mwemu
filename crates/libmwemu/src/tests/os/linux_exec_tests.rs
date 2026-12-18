use std::collections::BTreeMap;

use byteorder::{LE, WriteBytesExt};
use goblin::elf::dynamic::{DT_NULL, DT_REL, DT_RELENT, DT_RELSZ};
use goblin::elf::header::{EM_386, ET_DYN, ET_EXEC};
use goblin::elf::program_header::{PF_R, PF_W, PF_X, PT_DYNAMIC, PT_INTERP, PT_LOAD};
use goblin::elf::reloc::R_386_RELATIVE;

use super::linux_syscall::*;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::elf::*;
use crate::syscall::linux::constants::errors::*;
use crate::syscall::linux::constants::io::*;
use crate::syscall::linux::constants::syscalls::*;

#[test]
fn exec_without_a_guest_filesystem_validates_arguments_before_stopping() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.maps.write_string(DATA, "/bin/true");
        let unmapped = DATA - 1;
        for (op, args, expected) in [
            (Operation::Exec, [0, 0, 0, 0, 0], EFAULT),
            (Operation::ExecAt, [DATA, 0, 0, 0, 0], EFAULT),
            (Operation::ExecAt, [AT_FDCWD, IOVEC, 0, 0, 0], ENOENT),
            (Operation::Exec, [DATA, unmapped, 0, 0, 0], EFAULT),
            (Operation::ExecAt, [AT_FDCWD, DATA, 0, unmapped, 0], EFAULT),
            (
                Operation::ExecAt,
                [AT_FDCWD, DATA, 0, 0, u32::MAX as u64],
                EINVAL,
            ),
        ] {
            assert_eq!(
                invoke(&mut emu, op, args),
                expected as i64,
                "{arch:?} {op:?}"
            );
            assert!(!emu.process_terminated);
        }
        assert_eq!(
            invoke(&mut emu, Operation::ExecAt, [AT_FDCWD, DATA, 0, 0, 0]),
            0
        );
        assert!(emu.process_terminated);
    }
}

#[test]
fn i386_exec_starts_the_guest_interpreter_with_the_main_program_auxv() {
    for kind in [ET_EXEC, ET_DYN] {
        check_i386_interpreter_handoff(kind);
    }
}

fn check_i386_interpreter_handoff(kind: u16) {
    const MAIN_BASE: u32 = 0x0804_8000;
    const PIE_ALIGNMENT: u32 = 0x20000;
    const ENTRY_OFFSET: u32 = 0x100;
    const DYNAMIC_OFFSET: u32 = 0x140;
    const DYNAMIC_SIZE: u32 = 4 * 8;
    const REL_OFFSET: u32 = DYNAMIC_OFFSET + DYNAMIC_SIZE;
    const REL_SIZE: u32 = 8;
    const REL_SLOT: u32 = REL_OFFSET + REL_SIZE;
    const ADDEND: u32 = 0x78;
    const PHOFF: u32 = 52;
    const PHENT: u16 = 32;
    const INTERP: &str = "/lib/test-interpreter";
    const MAIN_PATH: &str = "/tmp/program";
    const CREATE_RDWR: u64 = 0o102;

    fn image(base: u32, kind: u16, has_interp: bool, code: &[u8]) -> Vec<u8> {
        const INTERP_OFFSET: u32 = 0xc0;
        let relocatable_main = has_interp && kind == ET_DYN;
        let size = if relocatable_main {
            REL_SLOT + 4
        } else {
            ENTRY_OFFSET + code.len() as u32
        };
        let mut bytes = vec![0x7f, b'E', b'L', b'F', 1, 1, 1];
        bytes.resize(16, 0);
        for word in [kind, EM_386] {
            bytes.write_u16::<LE>(word).unwrap();
        }
        for word in [1, base + ENTRY_OFFSET, PHOFF, 0, 0] {
            bytes.write_u32::<LE>(word).unwrap();
        }
        let count = 1 + u16::from(has_interp) + u16::from(relocatable_main);
        for word in [PHOFF as u16, PHENT, count, 0, 0, 0] {
            bytes.write_u16::<LE>(word).unwrap();
        }
        let align = if relocatable_main {
            PIE_ALIGNMENT
        } else {
            4096
        };
        let flags = PF_R | PF_X | if relocatable_main { PF_W } else { 0 };
        for word in [PT_LOAD, 0, base, base, size, size, flags, align] {
            bytes.write_u32::<LE>(word).unwrap();
        }
        if has_interp {
            let padded_path = [INTERP.as_bytes(), &[0, 0xff, 0]].concat();
            let len = padded_path.len() as u32;
            for word in [
                PT_INTERP,
                INTERP_OFFSET,
                base + INTERP_OFFSET,
                base + INTERP_OFFSET,
                len,
                len,
                PF_R,
                1,
            ] {
                bytes.write_u32::<LE>(word).unwrap();
            }
            if relocatable_main {
                for word in [
                    PT_DYNAMIC,
                    DYNAMIC_OFFSET,
                    DYNAMIC_OFFSET,
                    DYNAMIC_OFFSET,
                    DYNAMIC_SIZE,
                    DYNAMIC_SIZE,
                    PF_R,
                    4,
                ] {
                    bytes.write_u32::<LE>(word).unwrap();
                }
            }
            bytes.resize(INTERP_OFFSET as usize, 0);
            bytes.extend_from_slice(&padded_path);
        }
        bytes.resize(ENTRY_OFFSET as usize, 0);
        bytes.extend_from_slice(code);
        if relocatable_main {
            bytes.resize(DYNAMIC_OFFSET as usize, 0);
            for (tag, value) in [
                (DT_REL, REL_OFFSET),
                (DT_RELSZ, REL_SIZE),
                (DT_RELENT, REL_SIZE),
                (DT_NULL, 0),
            ] {
                bytes.write_u32::<LE>(tag as u32).unwrap();
                bytes.write_u32::<LE>(value).unwrap();
            }
            for word in [REL_SLOT, R_386_RELATIVE, ADDEND] {
                bytes.write_u32::<LE>(word).unwrap();
            }
        }
        bytes
    }

    let mut emu = environment(Arch::X86);
    emu.set_linux_files(b"parent".to_vec(), Vec::new());
    let link_base = if kind == ET_EXEC { MAIN_BASE } else { 0 };
    let main = image(link_base, kind, true, &[0x90]); // nop
    emu.maps.write_string(DATA, MAIN_PATH);
    let writer = invoke(
        &mut emu,
        Operation::OpenAt,
        [AT_FDCWD, DATA, CREATE_RDWR, 0o700],
    );
    assert!(writer >= 3);
    emu.maps.write_bytes(IOVEC, &main);
    assert_eq!(
        invoke(
            &mut emu,
            Operation::Write,
            [writer as u64, IOVEC, main.len() as u64]
        ),
        main.len() as i64
    );
    assert_eq!(invoke(&mut emu, Operation::Close, [writer as u64, 0, 0]), 0);
    let image_fd = invoke(
        &mut emu,
        Operation::OpenAt,
        [AT_FDCWD, DATA, O_CLOEXEC as u64, 0],
    );
    assert!(image_fd >= 3);
    assert_eq!(
        invoke(&mut emu, Operation::UnlinkAt, [AT_FDCWD, DATA, 0]),
        0
    );
    let filename = format!("/proc/{}/fd/{image_fd}", emu.processes.pid);
    emu.maps.write_string(DATA, &filename);
    emu.maps.write_bytes(IOVEC, &[0; 16]);
    emu.maps.write_string(DATA + 64, "alternate-argv-zero");
    emu.maps.write_string(DATA + 128, "LANG=C");
    emu.maps.write_dword(IOVEC, (DATA + 64) as u32);
    emu.maps.write_dword(IOVEC + 8, (DATA + 128) as u32);
    let exec = |emu: &mut Emu| {
        syscall(emu, NR32_EXECVE, [DATA, IOVEC, IOVEC + 8]);
    };
    let before = emu.pc();
    exec(&mut emu);
    assert_eq!(emu.regs().get_eax() as u32, ENOENT as u32);
    assert_eq!(emu.pc(), before);
    assert_eq!(emu.maps.read_string(DATA), filename);
    let files = emu.linux_files.as_ref().unwrap();
    assert!(files.attempted_exec().is_none());
    assert_eq!(
        files.read_at(image_fd as u32, 0, main.len()),
        Ok(main.as_slice())
    );

    // The guest interpreter walks auxv after argc, argv and envp, then jumps to AT_ENTRY.
    let mut handoff = vec![
        0x8d,
        0x7c,
        0x24,
        0x14, // lea edi, [esp+20]
        0x83,
        0x3f,
        AT_ENTRY as u8, // cmp dword [edi], AT_ENTRY
        0x74,
        5, // je found
        0x83,
        0xc7,
        8, // add edi, 8
        0xeb,
        0xf6, // jmp compare
        0x8b,
        0x47,
        4, // found: mov eax, [edi+4]
    ];
    if kind == ET_DYN {
        // Apply R_386_RELATIVE to the linked slot before entering the PIE.
        handoff.extend([0x8d, 0x90]); // lea edx, [eax-ENTRY_OFFSET]
        handoff.extend(ENTRY_OFFSET.wrapping_neg().to_le_bytes());
        handoff.extend([0x01, 0x92]); // add dword [edx+REL_SLOT], edx
        handoff.extend(REL_SLOT.to_le_bytes());
    }
    handoff.extend([0xff, 0xe0]); // jmp eax
    emu.linux_files
        .as_mut()
        .unwrap()
        .mount_executable(INTERP, &image(0, ET_DYN, false, &handoff))
        .unwrap();

    // A refused exec leaves the caller's address space available for retry.
    let used = emu.maps.backing_bytes_used();
    emu.maps.set_guest_memory_limit(Some(used)).unwrap();
    exec(&mut emu);
    assert_eq!(emu.maps.guest_memory_limit_exceeded().unwrap().used, used);
    assert_eq!(emu.maps.backing_bytes_used(), used);
    assert_eq!(emu.pc(), before);
    assert_eq!(emu.maps.read_string(DATA), filename);
    emu.maps.set_guest_memory_limit(None).unwrap();

    exec(&mut emu);
    let sp = emu.sp();
    let stack = |index| emu.maps.read_dword(sp + index * 4u64).unwrap() as u64;
    assert_eq!(stack(0), 1);
    assert_eq!(emu.maps.read_string(stack(1)), "alternate-argv-zero");
    assert_eq!(stack(2), 0);
    assert_eq!(emu.maps.read_string(stack(3)), "LANG=C");
    assert_eq!(stack(4), 0);
    let auxv: BTreeMap<_, _> = (5..)
        .step_by(2)
        .map(|i| (stack(i), stack(i + 1)))
        .take_while(|&(tag, _)| tag != 0)
        .collect();
    let main_base = auxv[&AT_PHDR] - PHOFF as u64;
    if kind == ET_EXEC {
        assert_eq!(main_base, MAIN_BASE as u64);
    } else {
        assert_ne!(main_base, 0);
        assert!(main_base.is_multiple_of(PIE_ALIGNMENT as u64));
    }
    assert_ne!(main_base, auxv[&AT_BASE]);
    assert_eq!(emu.maps.read_bytes(main_base, 4).as_ref(), b"\x7fELF");
    let main_entry = main_base + ENTRY_OFFSET as u64;
    assert_eq!(auxv[&AT_PHENT], PHENT as u64);
    assert_eq!(auxv[&AT_PHNUM], if kind == ET_DYN { 3 } else { 2 });
    assert_eq!(auxv[&AT_ENTRY], main_entry);
    assert_eq!(emu.pc(), auxv[&AT_BASE] + ENTRY_OFFSET as u64);
    assert_eq!(emu.maps.read_string(auxv[&AT_EXECFN]), filename);
    assert_eq!(emu.maps.read_buffer(emu.pc(), handoff.len()), handoff);
    if kind == ET_DYN {
        assert_eq!(
            emu.maps.read_dword(main_base + REL_SLOT as u64),
            Some(ADDEND)
        );
    }
    assert_eq!(emu.run(Some(main_entry)).unwrap(), main_entry);
    if kind == ET_DYN {
        assert_eq!(
            emu.maps.read_dword(main_base + REL_SLOT as u64),
            Some(main_base as u32 + ADDEND)
        );
    }
    let files = emu.linux_files.as_ref().unwrap();
    assert_eq!(files.read_at(image_fd as u32, 0, main.len()), Err(EBADF));
    assert_eq!(
        files.executable_bytes("/proc/self/exe"),
        Ok(main.as_slice())
    );
    assert_eq!(files.executable_bytes(MAIN_PATH), Err(ENOENT));
    assert_eq!(files.attempted_exec(), Some((MAIN_PATH, main.as_slice())));
    assert!(!files.exec_handoff());
}

#[test]
fn failed_guest_exec_preserves_the_caller_and_rejects_invalid_images() {
    const IMAGE: &[u8] = include_bytes!("../fixtures/elf64_x86_64_linux_hello.bin");
    const BYTES: u64 = 0x200000;
    for (arch, image, expected) in [
        (Arch::X86_64, IMAGE, ENOENT),
        (Arch::X86, IMAGE, ENOENT),
        (Arch::Aarch64, IMAGE, ENOEXEC),
        (Arch::X86_64, &IMAGE[..16], ENOEXEC),
    ] {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.maps.write_string(DATA, "exec");
        let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]);
        assert!(fd >= 3);
        emu.maps
            .create_map(
                "guest image",
                BYTES,
                image.len() as u64,
                Permission::READ_WRITE,
            )
            .unwrap();
        assert!(emu.maps.write_bytes(BYTES, image));
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Write,
                [fd as u64, BYTES, image.len() as u64]
            ),
            image.len() as i64
        );
        emu.maps
            .write_string(DATA, &format!("/proc/{}/fd/{fd}", emu.processes.pid));
        assert_eq!(
            invoke(&mut emu, Operation::Exec, [DATA, 0, 0]),
            expected as i64
        );
        let files = emu.linux_files.as_ref().unwrap();
        assert_eq!(emu.cfg.arch, arch);
        assert!(!files.exec_handoff());
        assert!(files.attempted_exec().is_none());
        assert!(files.produced_files().any(|(_, bytes)| bytes == image));
    }
}
