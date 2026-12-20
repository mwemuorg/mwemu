use std::collections::HashSet;

use goblin::elf::Elf;

use crate::api::abi::unix::SYSTEM_V_STACK_ALIGNMENT;
use crate::api::linux::libc;
use crate::api::unix::HOOK_STRIDE;
use crate::arch::{Arch, OperatingSystem};
use crate::syscall::linux::constants::syscalls::{NR32_GETPID, NR64_GETPID, NRA64_GETPID};
use crate::tests::loaders::{check_hello, with_hello};

const HELLO_LINUX_X86: &[u8] = include_bytes!("../../fixtures/hello_linux_x86");
const HELLO_LINUX_X64: &[u8] = include_bytes!("../../fixtures/hello_linux_x64");
const HELLO_LINUX_ARM64: &[u8] = include_bytes!("../../fixtures/hello_linux_arm64");

#[test]
fn hello_linux_x86() {
    with_hello(
        Arch::X86,
        OperatingSystem::Linux,
        "mwemu_hello_linux_x86",
        HELLO_LINUX_X86,
        check_hello,
    );
}

#[test]
fn hello_linux_x64() {
    with_hello(
        Arch::X86_64,
        OperatingSystem::Linux,
        "mwemu_hello_linux_x64",
        HELLO_LINUX_X64,
        check_hello,
    );
}

#[test]
fn hello_linux_arm64() {
    with_hello(
        Arch::Aarch64,
        OperatingSystem::Linux,
        "mwemu_hello_linux_arm64",
        HELLO_LINUX_ARM64,
        check_hello,
    );
}

#[test]
fn hello_linux_arm64_respects_step_budget() {
    // Stop before the first call into libc, even when stepping one instruction at a time.
    const LIMIT: u64 = 5;
    with_hello(
        Arch::Aarch64,
        OperatingSystem::Linux,
        "mwemu_hello_linux_arm64_budget",
        HELLO_LINUX_ARM64,
        |emu| {
            emu.cfg.max_instructions = Some(LIMIT);
            for _ in 1..LIMIT {
                assert!(emu.step());
            }
            assert!(!emu.step());
            assert_eq!(emu.instruction_count, LIMIT);
            assert!(emu.processes.exit_status.is_none());
        },
    );
}

#[test]
fn hello_linux_interrupted_main_does_not_report_exit() {
    for (arch, name, bytes) in [
        (Arch::X86, "mwemu_hello_interrupted_i386", HELLO_LINUX_X86),
        (Arch::X86_64, "mwemu_hello_interrupted_x64", HELLO_LINUX_X64),
        (
            Arch::Aarch64,
            "mwemu_hello_interrupted_arm64",
            HELLO_LINUX_ARM64,
        ),
    ] {
        with_hello(arch, OperatingSystem::Linux, name, bytes, |emu| {
            emu.hooks.on_pre_instruction(|emu, _, _, _| {
                if emu.call_depth != 0 {
                    let return_slot = match emu.cfg.arch {
                        Arch::X86 => size_of::<u32>(),
                        Arch::X86_64 => size_of::<u64>(),
                        Arch::Aarch64 => 0,
                    };
                    assert_eq!(
                        (emu.sp() + return_slot as u64) % SYSTEM_V_STACK_ALIGNMENT,
                        0
                    );
                    emu.cfg.max_instructions = Some(emu.instruction_count + 1);
                }
                true
            });
            emu.run(None).expect("stop on the budget inside main");
            assert_eq!(Some(emu.instruction_count), emu.cfg.max_instructions);
            assert!(emu.emulated_stdout.is_empty());
            assert_eq!(emu.processes.exit_status, None);
        });
    }
}

/// Redirect the fixture's PLT import to an equally long name outside the old stub exports.
fn with_atol_import(bytes: &[u8]) -> (Vec<u8>, u64) {
    let elf = Elf::parse(bytes).unwrap();
    let relocation = elf
        .pltrelocs
        .iter()
        .chain(elf.dynrels.iter())
        .chain(elf.dynrelas.iter())
        .find(|rel| {
            let symbol = elf.dynsyms.get(rel.r_sym).unwrap();
            elf.dynstrtab.get_at(symbol.st_name) == Some("puts")
        })
        .unwrap();
    let mut image = bytes.to_vec();
    let name = image
        .windows(b"puts\0".len())
        .position(|s| s == b"puts\0")
        .unwrap();
    image[name..name + b"atol".len()].copy_from_slice(b"atol");
    (image, relocation.r_offset - elf.entry)
}

#[test]
fn dynamic_elfs_share_the_libc_registry_and_return_to_the_guest() {
    let names = libc::exports().collect::<Vec<_>>();
    assert_eq!(names.iter().collect::<HashSet<_>>().len(), names.len());
    for (index, &name) in names.iter().enumerate() {
        let offset = index as u64 * HOOK_STRIDE;
        assert_eq!(
            libc::export_at(offset).map(|export| export.name),
            Some(name)
        );
        assert_eq!(libc::export_at(offset + 1).map(|export| export.name), None);
    }
    assert_eq!(
        libc::export_at(names.len() as u64 * HOOK_STRIDE).map(|export| export.name),
        None
    );

    for (arch, label, bytes) in [
        (Arch::X86, "libc_i386", HELLO_LINUX_X86),
        (Arch::X86_64, "libc_amd64", HELLO_LINUX_X64),
        (Arch::Aarch64, "libc_arm64", HELLO_LINUX_ARM64),
    ] {
        let (image, slot_from_entry) = with_atol_import(bytes);
        with_hello(arch, OperatingSystem::Linux, label, &image, move |emu| {
            let map = emu.maps.get_map_by_name(libc::HOOK_MAP).unwrap();
            let base = map.get_base();
            let entry = emu.pc();
            let stack = emu.sp();
            let slot = entry + slot_from_entry;
            let target = if arch == Arch::X86 {
                emu.maps.read_dword(slot).map(u64::from)
            } else {
                emu.maps.read_qword(slot)
            }
            .expect("read GOT entry");
            assert_eq!(
                libc::export_at(target - base).map(|export| export.name),
                Some("atol")
            );
            let text = stack - 256;
            assert!(emu.maps.write_bytes(text, b"197bytes\0"));
            // Exercise a shared string operation and a libc-to-kernel call through
            // the architecture's normal branch path, including the return slot.
            for (name, arg, expected) in [
                ("atol", text, 197),
                ("strlen", text, 8),
                (
                    "syscall",
                    match arch {
                        Arch::X86 => NR32_GETPID,
                        Arch::X86_64 => NR64_GETPID,
                        Arch::Aarch64 => NRA64_GETPID,
                    },
                    emu.processes.pid,
                ),
            ] {
                let index = libc::exports().position(|symbol| symbol == name).unwrap();
                let address = base + index as u64 * HOOK_STRIDE;
                if let Some(elf) = &emu.elf64 {
                    assert_eq!(elf.sym_to_addr.get(name), Some(&address));
                    assert_eq!(elf.addr_to_symbol[&address], name);
                }
                let result = match arch {
                    Arch::X86 => {
                        emu.set_sp(stack - 64);
                        assert!(emu.stack_push32(arg as u32));
                        assert!(emu.stack_push32(entry as u32));
                        assert!(emu.set_eip(address, false));
                        assert_eq!(emu.sp(), stack - 64 - size_of::<u32>() as u64);
                        emu.regs().get_eax()
                    }
                    Arch::X86_64 => {
                        emu.regs_mut().rdi = arg;
                        assert!(emu.stack_push64(entry));
                        assert!(emu.set_rip_with_check(address, false));
                        assert_eq!(emu.sp(), stack);
                        emu.regs().rax
                    }
                    Arch::Aarch64 => {
                        emu.regs_aarch64_mut().x[0] = arg;
                        emu.regs_aarch64_mut().x[30] = entry;
                        assert!(emu.set_pc_aarch64(address));
                        assert_eq!(emu.sp(), stack);
                        emu.regs_aarch64().x[0]
                    }
                };
                assert_eq!(result, expected, "{arch:?} {name}");
                assert_eq!(emu.pc(), entry);
                assert!(!emu.api_stopped());
            }
        });
    }
}
