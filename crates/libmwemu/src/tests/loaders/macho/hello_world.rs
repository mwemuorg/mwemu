use std::collections::HashSet;
use std::fs;

use goblin::mach::constants::cputype::{CPU_TYPE_ARM64, CPU_TYPE_X86_64};
use goblin::mach::constants::{VM_PROT_EXECUTE, VM_PROT_READ};
use goblin::mach::fat::{FAT_MAGIC, SIZEOF_FAT_ARCH, SIZEOF_FAT_HEADER};
use goblin::mach::header::{MH_DYLIB, MH_MAGIC_64, SIZEOF_HEADER_64};
use goblin::mach::load_command::{
    LC_SEGMENT_64, LC_SYMTAB, SIZEOF_SEGMENT_COMMAND_64, SIZEOF_SYMTAB_COMMAND,
};
use goblin::mach::symbols::{N_EXT, N_SECT, SIZEOF_NLIST_64};
use tempfile::tempdir;

use crate::api::macos::libsystem;
use crate::api::unix;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::loaders::macho::macho64::Macho64;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::serialization::Serialization;
use crate::tests::loaders::{HELLO_INSTRUCTION_LIMIT, check_hello, with_hello};
use crate::{emu_aarch64, emu64};

const HELLO_MAC_ARM64: &[u8] = include_bytes!("../../fixtures/hello_mac_arm64");
const HELLO_MAC_X64: &[u8] = include_bytes!("../../fixtures/hello_mac_x64");

fn check_libsystem(emu: &mut Emu) {
    let image = emu.macho64.as_ref().unwrap();
    let hooks = emu.maps.get_map_by_name(libsystem::HOOK_MAP).unwrap();
    let mut names = HashSet::new();
    for (index, name) in libsystem::exports().enumerate() {
        assert!(names.insert(name), "duplicate libSystem handler {name}");
        let address = hooks.get_base() + index as u64 * unix::HOOK_STRIDE;
        assert_eq!(image.addr_to_symbol[&address], format!("_{name}"));
    }
    let global = |name| {
        *image
            .addr_to_symbol
            .iter()
            .find(|(_, value)| *value == name)
            .unwrap()
            .0
    };
    assert_ne!(
        emu.maps.read_qword(global("___stack_chk_guard")).unwrap(),
        0
    );
    assert_eq!(emu.maps.read_dword(global("_optind")), Some(1));
    assert_eq!(emu.maps.read_qword(global("_optarg")), Some(0));
    let stdout = emu.maps.read_qword(global("___stdoutp")).unwrap();
    let stderr = emu.maps.read_qword(global("___stderrp")).unwrap();
    assert_ne!(stdout, stderr);
    for stream in [stdout, stderr] {
        let buffer = emu.maps.read_qword(stream).unwrap();
        assert_eq!(emu.maps.read_byte(buffer), Some(0));
    }
    let errno = global("_errno");
    assert_eq!(unix::errno_address(emu).unwrap(), errno);
    check_hello_after_restore(emu);
    check_hello(emu);
}

fn check_hello_after_restore(emu: &Emu) {
    let bytes = Serialization::serialize(emu).unwrap();
    let mut restored = Serialization::deserialize(&bytes).unwrap();
    check_hello(&mut restored);
}

#[test]
fn hello_mac_x64() {
    with_hello(
        Arch::X86_64,
        OperatingSystem::MacOS,
        "mwemu_hello_mac_x64",
        HELLO_MAC_X64,
        check_libsystem,
    );
}

#[test]
fn hello_mac_arm64() {
    with_hello(
        Arch::Aarch64,
        OperatingSystem::MacOS,
        "mwemu_hello_mac_arm64",
        HELLO_MAC_ARM64,
        check_libsystem,
    );
}

// A file-backed export in the second segment, separated from the header by a gap.
const CODE_OFFSET: u64 = 8 * PAGE_SIZE;

fn test_dylib(cpu: u32) -> Vec<u8> {
    const BASE: u64 = 0x1_8000_0000;
    const CODE: u64 = BASE + CODE_OFFSET;
    const SYMBOL: &[u8] = b"\0_puts\0";
    const COMMANDS: usize = 2 * SIZEOF_SEGMENT_COMMAND_64 + SIZEOF_SYMTAB_COMMAND;
    const SYMTAB: usize = SIZEOF_HEADER_64 + COMMANDS;
    const STRINGS: usize = SYMTAB + SIZEOF_NLIST_64;
    const FILE_SIZE: usize = STRINGS + SYMBOL.len();

    let mut image = Vec::new();
    let words = |values: &[u32]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    image.extend(words(&[
        MH_MAGIC_64,
        cpu,
        0,
        MH_DYLIB,
        3,
        COMMANDS as u32,
        0,
        0,
    ]));
    for (name, address, size) in [("__TEXT", BASE, FILE_SIZE), ("__CODE", CODE, 0)] {
        image.extend(words(&[LC_SEGMENT_64, SIZEOF_SEGMENT_COMMAND_64 as u32]));
        let mut segment = [0; 16];
        segment[..name.len()].copy_from_slice(name.as_bytes());
        image.extend(segment);
        for value in [address, PAGE_SIZE, 0, size as u64] {
            image.extend(value.to_le_bytes());
        }
        let rx = VM_PROT_READ | VM_PROT_EXECUTE;
        image.extend(words(&[rx, rx, 0, 0]));
    }
    image.extend(words(&[
        LC_SYMTAB,
        SIZEOF_SYMTAB_COMMAND as u32,
        SYMTAB as u32,
        1,
        STRINGS as u32,
        SYMBOL.len() as u32,
    ]));
    image.extend(1u32.to_le_bytes());
    image.extend([N_SECT | N_EXT, 1, 0, 0]);
    image.extend(CODE.to_le_bytes());
    image.extend(SYMBOL);
    assert_eq!(image.len(), FILE_SIZE);
    image
}

#[test]
fn explicit_dylib_supplies_puts_and_virtual_hooks_fill_missing_exports() {
    for (cpu, bytes) in [
        (CPU_TYPE_X86_64, HELLO_MAC_X64),
        (CPU_TYPE_ARM64, HELLO_MAC_ARM64),
    ] {
        let temp = tempdir().unwrap();
        let path = temp.path().join("hello");
        fs::write(&path, bytes).unwrap();
        fs::write(temp.path().join("libSystem.B.dylib"), test_dylib(cpu)).unwrap();
        let mut emu = if cpu == CPU_TYPE_X86_64 {
            emu64()
        } else {
            emu_aarch64()
        };
        emu.cfg.set_maps_folder(temp.path().to_str().unwrap());
        emu.cfg.max_instructions = Some(HELLO_INSTRUCTION_LIMIT);
        emu.load_code(path.to_str().unwrap()).unwrap();
        let image = emu.macho64.as_ref().unwrap();
        let library = |symbol| {
            let addr = *image
                .addr_to_symbol
                .iter()
                .find(|(_, name)| *name == symbol)
                .unwrap()
                .0;
            emu.maps.get_addr_name(addr).unwrap()
        };
        assert_eq!(library("_puts"), "libSystem.B.__CODE");
        assert_eq!(library("_strlen"), libsystem::HOOK_MAP);
        let (_, binds, _) = image.parse_chained_fixups();
        let dest = emu.maps.read_qword(binds[0].got_vmaddr).unwrap();
        assert_eq!(emu.maps.get_addr_name(dest), Some("libSystem.B.__CODE"));
        check_hello_after_restore(&emu);
        check_hello(&mut emu);
    }
}

#[test]
fn universal_dylib_uses_the_guest_slice_for_both_segments_and_symbols() {
    const CPUS: [u32; 2] = [CPU_TYPE_ARM64, CPU_TYPE_X86_64];
    let mut image = Vec::new();
    image.extend(FAT_MAGIC.to_be_bytes());
    image.extend((CPUS.len() as u32).to_be_bytes());
    let mut offset = SIZEOF_FAT_HEADER + CPUS.len() * SIZEOF_FAT_ARCH;
    let slices = CPUS.map(test_dylib);
    for (cpu, slice) in CPUS.into_iter().zip(&slices) {
        for word in [cpu, 0, offset as u32, slice.len() as u32, 0] {
            image.extend(word.to_be_bytes());
        }
        offset += slice.len();
    }
    for slice in &slices {
        image.extend(slice);
    }
    let dir = tempdir().unwrap();
    let path = dir.path().join("universal.dylib");
    let path = path.to_str().unwrap();
    fs::write(path, image).unwrap();
    for (arch, slice) in [Arch::Aarch64, Arch::X86_64].into_iter().zip(slices) {
        let dylib = Macho64::parse_dylib(path, arch).unwrap();
        assert_eq!(dylib.segments[0].data, slice);
        assert_eq!(dylib.get_exports(), [("_puts".to_owned(), CODE_OFFSET)]);
    }
    fs::write(path, test_dylib(CPU_TYPE_ARM64)).unwrap();
    assert!(Macho64::parse_dylib(path, Arch::X86_64).is_err());
}
