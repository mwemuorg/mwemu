#![forbid(unsafe_code)]
#![allow(non_snake_case)]
#![allow(dead_code)]
#![allow(unused_variables)]
#![allow(unused_must_use)]
#![allow(clippy::assertions_on_constants)]
// NOTE: `neg_cmp_op_on_partial_ord` is kept deliberately — in the float
// compare handlers (cmpss/cmpsd/cmpps/cmppd/avx) `!(a < b)` is NOT the same
// as `a >= b` for NaN operands, which is the intended x86 semantics.
#![allow(clippy::neg_cmp_op_on_partial_ord)]
// The `construct_uint!` macro from `uint` generates code with manual div_ceil;
// we cannot fix it inside the macro expansion.
#![allow(clippy::manual_div_ceil)]

#[macro_use]
pub mod utils;

// Internal modules — not part of the public API.
pub(crate) mod api;
pub(crate) mod engine;
pub(crate) mod exception;
pub(crate) mod loaders;
pub(crate) mod syscall;
pub(crate) mod threading;
pub(crate) mod windows;

// Semi-public modules — exposed for advanced use (snapshot, debugger).
pub mod arch;
pub mod debug;
pub mod kernel;

// Core public modules
pub mod emu;
pub mod maps;
pub mod serialization;

// Standalone public modules
pub mod config;
pub mod err;
pub mod hooks;
pub mod sandbox;

// Backwards-compatible re-exports (arch)
pub use arch::aarch64::regs as regs_aarch64;
pub use arch::x86::context;
pub use arch::x86::eflags;
pub use arch::x86::flags;
pub use arch::x86::fpu;
pub use arch::x86::regs as regs64;

// Internal re-exports used by crate modules (api/syscall).
pub(crate) use api::linux as linuxapi;
pub(crate) use api::macos as macosapi;
pub(crate) use api::windows as winapi;
pub(crate) use syscall::windows::ntapi;

// Re-exports for external crates
pub use api::windows::policy::{
    ApiCall, ApiDisposition, ApiMode, ApiOutcome, ApiPolicy, ApiRoute, ApiStopReason,
};
pub use debug::console;
pub use debug::gdb;
pub use debug::script;
pub use emu::emu_context;
pub use utils::color_enabled;
pub use utils::disable_color;

#[cfg(test)]
mod tests;
use arch::Arch;
use emu::Emu;

/// Create an x86-64 emulator with Ctrl-C handling disabled.
pub fn emu64() -> Emu {
    let mut emu = Emu::new(Arch::X86_64);
    emu.disable_ctrlc();
    emu
}

/// Create an x86 (32-bit) emulator with Ctrl-C handling disabled.
pub fn emu32() -> Emu {
    let mut emu = Emu::new(Arch::X86);
    emu.disable_ctrlc();
    emu
}

/// Create an AArch64 emulator with Ctrl-C handling disabled.
pub fn emu_aarch64() -> Emu {
    let mut emu = Emu::new(Arch::Aarch64);
    emu.disable_ctrlc();
    emu
}
