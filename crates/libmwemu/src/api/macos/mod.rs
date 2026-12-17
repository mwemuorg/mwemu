use std::collections::HashMap;

use crate::api::abi::unix::UnixApi;
use crate::api::{dispatch_api, unix};
use crate::emu::Emu;

pub(crate) mod globals;
pub mod libc_extra;
pub mod libsystem;
pub mod process;
pub mod pthread;
pub mod sync;

impl Emu {
    // Snapshots keep import bindings without retaining the original Mach-O file.
    pub(crate) fn macho_symbols(&self) -> &HashMap<u64, String> {
        self.macho64
            .as_ref()
            .map_or(&self.unix_api.restored_macho_symbols, |image| {
                &image.addr_to_symbol
            })
    }
}

/// Map holding return-address sentinels that stand in for dyld/libpthread
/// frames: returning from `main` exits, returning from a thread routine ends it.
pub const SENTINEL_MAP: &str = "mwemu_macos_sentinels";
pub const MAIN_RETURN: &str = "__mwemu_main_return";
pub const THREAD_RETURN: &str = "__mwemu_thread_return";
pub const SENTINELS: &[&str] = &[MAIN_RETURN, THREAD_RETURN];

/// Address of a sentinel, if the sentinel map has been created.
pub fn sentinel_addr(emu: &Emu, symbol: &str) -> Option<u64> {
    let base = emu.maps.get_map_by_name(SENTINEL_MAP)?.get_base();
    let idx = SENTINELS.iter().position(|s| *s == symbol)?;
    Some(base + unix::HOOK_STRIDE * idx as u64)
}

fn sentinel(symbol: &str, emu: &mut Emu) {
    match symbol {
        MAIN_RETURN => {
            if emu.cfg.arch.is_x64() {
                let call = UnixApi;
                call.enter_exit(emu, emu.regs().rax);
            }
            libsystem::gateway("_exit", emu);
        }
        THREAD_RETURN => libsystem::gateway("_pthread_exit", emu),
        _ => log::warn!("macosapi: unknown sentinel {}", symbol),
    }
}

pub(crate) fn is_system_library(name: &str) -> bool {
    name.starts_with("libSystem.")
        || name.starts_with("libsystem_")
        || name.starts_with("libutil.")
        || name.starts_with("libncurses.")
        || name.starts_with("libc.")
        || name.starts_with("libclosure")
        || name.starts_with("libdyld.")
        || name.starts_with("libcorecrypto.")
        || name.starts_with("libcompiler_rt.")
        || name.starts_with("libcache.")
        || name.starts_with("libcommon")
        || name.starts_with("libcopyfile.")
        || name.starts_with("libdispatch.")
        || name.starts_with("libkeymgr.")
        || name.starts_with("libmacho.")
        || name.starts_with("libquarantine.")
        || name.starts_with("libremovefile.")
        || name.starts_with("libunwind.")
}

pub fn gateway(addr: u64, section_name: &str, symbol: &str, emu: &mut Emu) {
    if emu.api_stopped() {
        return;
    }
    let entered = unix::enter_gateway(emu, section_name, symbol, addr);
    dispatch_api!(section_name, {
        SENTINEL_MAP => sentinel(symbol, emu),
        s if is_system_library(s) => libsystem::gateway(symbol, emu),
    },
        handled(()) => (),
        fallback => unsupported_library(emu, addr, section_name, symbol),
    );
    if entered {
        unix::end_call(emu, None);
    }
}

fn unsupported_library(emu: &mut Emu, addr: u64, section_name: &str, symbol: &str) {
    let call = UnixApi;
    log::warn!(
        "macosapi: unhandled call to {} in {} at 0x{:x}",
        symbol,
        section_name,
        addr
    );
    call.set_return(emu, 0);
}
