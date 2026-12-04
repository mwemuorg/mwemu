//! The `PeLoader` trait: the only coupling between this crate and whatever
//! environment a PE is loaded into (an emulator, a sandbox, a real process
//! image builder, …).
//!
//! `mwemu-pe` knows *what* to patch (the IAT, base relocations) and *which*
//! imports to resolve; the consumer provides *how* to touch guest memory and
//! *how* to resolve an export. All loader entry points are generic over
//! `L: PeLoader`, so calls are monomorphized and inlined — no dynamic dispatch,
//! no runtime cost versus hand-written code.

use std::collections::{HashMap, hash_map::Entry};
use std::fmt::LowerHex;
use std::hash::Hash;

/// Environment a PE is mapped and bound into. Implement this for your memory /
/// API-resolution backend and pass `&mut self` to the loader entry points.
pub trait PeLoader {
    // --- guest memory the loader patches ---

    /// Is `addr` backed by mapped guest memory?
    fn is_mapped(&self, addr: u64) -> bool;

    /// Write a section's bytes into guest memory at `addr` (the mapping step).
    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> bool;

    /// Patch a 32-bit slot (IAT entry / 32-bit relocation).
    fn write_dword(&mut self, addr: u64, val: u32) -> bool;

    /// Patch a 64-bit slot (IAT entry / ADDR64 relocation).
    fn write_qword(&mut self, addr: u64, val: u64) -> bool;

    // --- import resolution ---

    /// Load a dependency by name, returning its image base (0 if it could not
    /// be loaded). The implementor owns DLL discovery/mapping.
    fn load_library(&mut self, libname: &str) -> u64;

    /// Resolve an exported function by name across loaded modules.
    fn resolve_api_name(&mut self, name: &str) -> u64;

    /// Resolve an exported function by name within a specific module.
    fn resolve_api_name_in_module(&mut self, module: &str, name: &str) -> u64;

    /// Resolve an exported function by ordinal within a specific module.
    /// PE import-by-ordinal encodes the ordinal in the low 16 bits of the
    /// IMAGE_THUNK_DATA slot, so this is the only ordinal type the loader
    /// ever asks about. Returns the final absolute address, or 0 when the
    /// module/ordinal cannot be resolved.
    fn resolve_api_ordinal_in_module(&mut self, module: &str, ordinal: u16) -> u64;

    /// Best-effort search for a function by name; returns `(addr, dll, name)`.
    fn search_api_name(&mut self, name: &str) -> (u64, String, String);
}

pub(crate) fn is_api_set_contract(module: &str) -> bool {
    let name = module.trim().to_ascii_lowercase();
    name.starts_with("api-ms-win-") || name.starts_with("ext-ms-")
}

/// A raw thunk identifies an import only while all its users agree on the export.
pub(crate) fn record_unresolved_import<A: Eq + Hash + LowerHex + Copy>(
    names: &mut HashMap<A, String>,
    thunk: A,
    module: &str,
    name: &str,
) {
    match names.entry(thunk) {
        Entry::Vacant(slot) => {
            slot.insert(format!("{module}!{name}"));
        }
        Entry::Occupied(mut slot) => {
            let previous = slot.get();
            let Some((old_module, old_name)) = previous.split_once('!') else {
                return;
            };
            if !old_module.eq_ignore_ascii_case(module) || old_name != name {
                log::warn!("ambiguous import thunk {thunk:#x}: {previous} and {module}!{name}");
                // Keep the entry empty so a third import cannot claim the thunk again.
                slot.get_mut().clear();
            }
        }
    }
}
