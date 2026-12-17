//! Writable libSystem objects shared by the x86-64 and arm64 Darwin ABIs.

use crate::api::unix;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::mem64::{Mem64, Permission};
use crate::maps::virtual_memory::PAGE_SIZE;

// Darwin __sFILE and its embedded __sbuf.
pub(super) const FILE_CURRENT: u64 = 0;
pub(super) const FILE_WRITE_SPACE: u64 = 12;
const FILE_FLAGS: u64 = 16;
const FILE_DESCRIPTOR: u64 = 18;
pub(super) const FILE_BUFFER: u64 = 24;
pub(super) const FILE_CAPACITY: u64 = 32;
const FILE_SIZE: u64 = 152;
const WRITE_MODE: u16 = 0x0008;
const BUFFER_SIZE: u32 = 8192;
const STDOUT: u16 = 1;
const STDERR: u16 = 2;

const POINTER_SIZE: u64 = size_of::<u64>() as u64;
const STACK_GUARD: u64 = 0xDEAD_BEEF_CAFE_BABE;
const GLOBALS_SIZE: u64 = PAGE_SIZE + 2 * BUFFER_SIZE as u64;

fn init_stream(mem: &mut Mem64, slot: u64, file: u64, buffer: u64, fd: u16) {
    mem.write_qword(slot, file);
    mem.write_qword(file + FILE_CURRENT, buffer);
    mem.write_dword(file + FILE_WRITE_SPACE, BUFFER_SIZE);
    mem.write_word(file + FILE_FLAGS, WRITE_MODE);
    mem.write_word(file + FILE_DESCRIPTOR, fd);
    mem.write_qword(file + FILE_BUFFER, buffer);
    mem.write_dword(file + FILE_CAPACITY, BUFFER_SIZE);
}

pub(crate) fn map(emu: &mut Emu) -> Result<[(&'static str, u64); 7], MwemuError> {
    let errno = unix::errno_address(emu).map_err(|_| MwemuError::new("cannot map macOS errno"))?;
    let base = emu
        .maps
        .alloc(GLOBALS_SIZE)
        .ok_or_else(|| MwemuError::new("cannot allocate macOS globals"))?;
    let mem = emu
        .maps
        .create_map("macos_globals", base, GLOBALS_SIZE, Permission::READ_WRITE)
        .map_err(|e| MwemuError::new(&e))?;

    // Pointer slots and objects share the first zero-filled page. Buffers follow it.
    let guard = base;
    let stdout = guard + POINTER_SIZE;
    let stderr = stdout + POINTER_SIZE;
    let optarg = stderr + POINTER_SIZE;
    let optind = optarg + POINTER_SIZE;
    let out = optind + POINTER_SIZE;
    let err = out + FILE_SIZE;
    let locale = err + FILE_SIZE;
    let buffer = base + PAGE_SIZE;
    mem.write_qword(guard, STACK_GUARD);
    mem.write_dword(optind, 1);
    init_stream(mem, stdout, out, buffer, STDOUT);
    init_stream(mem, stderr, err, buffer + BUFFER_SIZE as u64, STDERR);
    emu.check_guest_memory_limit()?;

    Ok([
        ("___stack_chk_guard", guard),
        ("___stdoutp", stdout),
        ("___stderrp", stderr),
        ("_optarg", optarg),
        ("_optind", optind),
        ("_errno", errno),
        ("__DefaultRuneLocale", locale),
    ])
}
