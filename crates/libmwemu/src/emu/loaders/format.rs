//! The contract every binary format implements, and the helpers they share.

use std::path::Path;

use goblin::elf::dynamic::DF_1_PIE;
use goblin::elf::header::ET_DYN;

use crate::api::unix::HOOK_STRIDE;
use crate::emu::{Emu, PeLoadOptions};
use crate::err::MwemuError;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::windows::constants::memory::CFG_DEFAULT_BASE;

impl Emu {
    /// Each imported function gets a distinct address, intercepted before decoding.
    pub(super) fn map_unix_hooks<'a>(
        &mut self,
        map: &str,
        symbols: impl Iterator<Item = &'a str> + Clone,
    ) -> Result<impl Iterator<Item = (&'a str, u64)>, MwemuError> {
        let size = (symbols.clone().count() as u64 * HOOK_STRIDE).next_multiple_of(PAGE_SIZE);
        let base = self.maps.map_lib(map, size, Permission::READ_EXECUTE);
        self.check_guest_memory_limit()?;
        if base == 0 {
            return Err(MwemuError::new(&format!("cannot map {map}")));
        }
        Ok(symbols
            .enumerate()
            .map(move |(index, name)| (name, base + index as u64 * HOOK_STRIDE)))
    }
}

/// What a format loader is given: the bytes read from disk and the path they
/// came from.
pub(crate) struct LoadInput<'a> {
    /// Path of the file being loaded.
    pub(crate) path: &'a str,
    /// Contents of that file.
    pub(crate) bytes: &'a [u8],
    pub(crate) pe_options: PeLoadOptions,
}

/// One binary format.
///
/// `load` maps the image into the guest and leaves the CPU where the OS
/// would have started it. Everything specific to a format — the emulator
/// shape it needs, the image mapping, the entry point fix-ups — belongs to
/// the implementation, not to the dispatcher.
pub(crate) trait FormatLoader {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError>;
}

/// A static PIE relocates its image in guest startup code. A shared library
/// without an interpreter instead needs its loader to apply the relocations.
pub(super) fn self_relocating_pie(elf: &goblin::elf::Elf<'_>) -> bool {
    elf.header.e_type == ET_DYN
        && elf.entry != 0
        && elf.interpreter.is_none()
        && elf.libraries.is_empty()
        && (elf.soname.is_none()
            || elf
                .dynamic
                .as_ref()
                .is_some_and(|d| d.info.flags_1 & DF_1_PIE != 0))
}

/// Apply the `--entry-point` override: start at the address the operator
/// asked for instead of the image's own entry point.
pub(crate) fn apply_entry_point_override(emu: &mut Emu) {
    if emu.cfg.entry_point != CFG_DEFAULT_BASE {
        emu.set_pc(emu.cfg.entry_point);
    }
}

/// Enter a linked kernel object at its init function, with the kernel's halt
/// pad as the return address — what `insmod`/`kextload` would return to.
pub(crate) fn enter_kernel_init(emu: &mut Emu) {
    let retpad = emu.kernel.as_ref().map(|k| k.layout.retpad()).unwrap_or(0);
    if let Some(init) = emu.kernel.as_ref().and_then(|k| k.module.init) {
        emu.stack_push64(retpad);
        emu.set_pc(init);
    }
}

pub(super) fn set_windows_maps_folder(emu: &mut Emu, arch: &str) {
    if !emu.cfg.maps_folder.is_empty() {
        return;
    }
    for candidate in [
        format!("maps/windows/{arch}"),
        format!("../../maps/windows/{arch}"),
    ] {
        if Path::new(&candidate).exists() {
            emu.cfg.maps_folder = format!("{candidate}/");
            return;
        }
    }
}
