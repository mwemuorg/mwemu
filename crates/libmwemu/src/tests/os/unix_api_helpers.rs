//! Helpers for calling Linux and macOS API handlers after the gateway consumes the return address.

use std::collections::HashSet;

use crate::api::unix::{HOOK_STRIDE, UnixExport};
use crate::api::{linux::libc, macos::libsystem};
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::tests::helpers;
use crate::{emu_aarch64, emu32, emu64};

/// Map a zeroed RW scratch region of `size` bytes and return its base.
pub fn scratch(emu: &mut Emu, name: &str, size: u64) -> u64 {
    let base = emu.maps.alloc(size).expect("cannot reserve scratch");
    emu.maps
        .create_map(name, base, size, Permission::READ_WRITE)
        .expect("cannot create scratch map");
    base
}

/// AArch64 emulator with a mapped stack (sp in the middle) and data area.
pub fn aarch64_env() -> (Emu, u64) {
    helpers::setup();
    let mut emu = emu_aarch64();
    let stack = scratch(&mut emu, "api_stack", 0x10000);
    emu.regs_aarch64_mut().sp = stack + 0x8000;
    let data = scratch(&mut emu, "api_data", 0x10000);
    (emu, data)
}

pub const LINUX_ARCHES: [Arch; 3] = [Arch::X86, Arch::X86_64, Arch::Aarch64];

pub fn linux_env(arch: Arch) -> (Emu, u64) {
    unix_env(arch, OperatingSystem::Linux)
}

pub fn unix_env(arch: Arch, os: OperatingSystem) -> (Emu, u64) {
    helpers::setup();
    let mut emu = match arch {
        Arch::X86 => emu32(),
        Arch::X86_64 => emu64(),
        Arch::Aarch64 => emu_aarch64(),
    };
    emu.os = os;
    let stack = scratch(&mut emu, "api_stack", 0x1000);
    emu.set_sp(stack);
    let data = scratch(&mut emu, "api_data", 0x1000);
    (emu, data)
}

/// Write a NUL-terminated string and return its address.
pub fn put_str(emu: &mut Emu, addr: u64, s: &str) -> u64 {
    emu.maps.write_bytes(addr, s.as_bytes());
    emu.maps.write_byte(addr + s.len() as u64, 0);
    addr
}

/// Place native words where a function hook sees them after consuming its return address.
pub fn set_args(emu: &mut Emu, args: &[u64]) {
    let count = match emu.cfg.arch {
        Arch::X86 => 0,
        Arch::X86_64 => {
            let regs = emu.regs_mut();
            let registers = [
                &mut regs.rdi,
                &mut regs.rsi,
                &mut regs.rdx,
                &mut regs.rcx,
                &mut regs.r8,
                &mut regs.r9,
            ];
            let count = args.len().min(registers.len());
            for (reg, value) in registers.into_iter().zip(args) {
                *reg = *value;
            }
            count
        }
        Arch::Aarch64 => {
            let count = args.len().min(8);
            emu.regs_aarch64_mut().x[..count].copy_from_slice(&args[..count]);
            count
        }
    };
    let mut address = emu.sp();
    for &value in &args[count..] {
        if emu.cfg.arch == Arch::X86 {
            assert!(emu.maps.write_dword(address, value as u32));
            address += size_of::<u32>() as u64;
        } else {
            assert!(emu.maps.write_qword(address, value));
            address += size_of::<u64>() as u64;
        }
    }
}

pub fn ret(emu: &Emu) -> u64 {
    match emu.cfg.arch {
        Arch::X86 => emu.regs().get_eax(),
        Arch::X86_64 => emu.regs().rax,
        Arch::Aarch64 => emu.regs_aarch64().x[0],
    }
}

pub fn stdout_text(emu: &Emu) -> String {
    String::from_utf8_lossy(&emu.emulated_stdout).into_owned()
}

#[test]
fn unix_hook_slots_identify_unique_exports_and_reject_interior_addresses() {
    fn check(exports: impl Iterator<Item = &'static str>, at: fn(u64) -> Option<UnixExport>) {
        let mut names = HashSet::new();
        for (i, name) in exports.enumerate() {
            assert!(names.insert(name), "duplicate Unix export {name}");
            let offset = i as u64 * HOOK_STRIDE;
            assert_eq!(at(offset).unwrap().name, name);
            assert!(at(offset + 1).is_none());
        }
        assert!(!names.is_empty());
        assert!(at(names.len() as u64 * HOOK_STRIDE).is_none());
    }

    check(libc::exports(), libc::export_at);
    check(libsystem::exports(), libsystem::export_at);
}
