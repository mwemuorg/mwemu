use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use super::format::{FormatLoader, LoadInput, apply_entry_point_override, enter_kernel_init};
use crate::api::macos::{globals, libsystem};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::loaders::macho::macho64::{ChainedImport, Macho64, prot_to_permission};
use crate::macosapi;

fn system_dependency(path: &str) -> bool {
    macosapi::is_system_library(path.rsplit('/').next().unwrap_or(path))
}

fn imports_system_symbol(libs: &[String], import: &ChainedImport) -> bool {
    // Positive ordinals select a dependency. Negative ordinals allow a flat lookup.
    match import.lib_ordinal {
        ..0 => true,
        0 => false,
        ordinal => libs
            .get(ordinal as usize - 1)
            .is_some_and(|lib| system_dependency(lib)),
    }
}

type DylibImage = (u64, Vec<(String, u64)>);

impl Emu {
    /// Load a 64-bit Mach-O binary.
    pub fn load_macho64(&mut self, filename: &str) -> Result<(), MwemuError> {
        let mut macho = Macho64::parse(filename)?;
        macho.load(&mut self.maps);
        self.check_guest_memory_limit()?;
        if self.cfg.arch.is_aarch64() {
            self.init_macos_aarch64();
        } else if self.cfg.arch.is_x64() {
            self.init_macos64();
        } else {
            return Err(MwemuError::new("unsupported Mach-O architecture"));
        }
        self.set_pc(macho.entry);

        self.check_guest_memory_limit()?;
        if !macho.old_style_entry {
            self.write_macos_stack_layout()?;
        }

        self.bind_macos_imports(&mut macho)?;
        // LC_MAIN is a function call from dyld. LC_UNIXTHREAD is a raw entry point.
        if !macho.old_style_entry {
            self.map_macos_sentinels(&mut macho.addr_to_symbol)?;
            let main_return = macosapi::sentinel_addr(self, macosapi::MAIN_RETURN)
                .ok_or_else(|| MwemuError::new("missing dyld return address"))?;
            if self.cfg.arch.is_aarch64() {
                self.regs_aarch64_mut().x[30] = main_return;
            } else if !self.stack_push64(main_return) {
                return Err(MwemuError::new("cannot push dyld return address"));
            }
        }

        self.check_guest_memory_limit()?;
        self.macho64 = Some(macho);
        Ok(())
    }

    fn bind_macos_imports(&mut self, macho: &mut Macho64) -> Result<(), MwemuError> {
        let libs = macho.get_libs();
        let (imports, binds, rebases) = macho.parse_chained_fixups();
        let mut exports = self.load_macos_dylibs(&libs, &mut macho.addr_to_symbol)?;
        let mut system = HashMap::new();
        if libs.iter().any(|lib| system_dependency(lib)) {
            // Prefix-based models only need addresses for symbols imported by this image.
            let guarded = imports
                .iter()
                .filter(|imp| imports_system_symbol(&libs, imp))
                .filter_map(|imp| imp.name.strip_prefix('_'))
                .filter(|name| libsystem::is_guarded(name));
            let mut names: Vec<&str> = libsystem::exports().collect();
            names.extend(guarded);
            for (name, addr) in self.map_unix_hooks(libsystem::HOOK_MAP, names.iter().copied())? {
                let symbol = format!("_{name}");
                if !exports.contains_key(&symbol) && !system.contains_key(&symbol) {
                    macho.addr_to_symbol.insert(addr, symbol.clone());
                    system.insert(symbol, addr);
                }
            }
            // The intercepted stdio and getopt handlers must see the guest's writable objects.
            for (name, addr) in globals::map(self)? {
                if let Some(old) = exports.remove(name) {
                    macho.addr_to_symbol.remove(&old);
                }
                system.insert(name.to_owned(), addr);
                macho.addr_to_symbol.insert(addr, name.to_owned());
            }
        }

        log::trace!(
            "macho64: chained fixups: {} imports, {} binds, {} rebases",
            imports.len(),
            binds.len(),
            rebases.len()
        );
        for bind in &binds {
            let imp = imports
                .get(bind.import_ordinal as usize)
                .ok_or_else(|| MwemuError::new("invalid Mach-O import ordinal"))?;
            let resolved = if imports_system_symbol(&libs, imp) {
                exports.get(&imp.name).or_else(|| system.get(&imp.name))
            } else {
                exports.get(&imp.name)
            };
            if let Some(&addr) = resolved {
                if !self.maps.write_qword(bind.got_vmaddr, addr) {
                    return Err(MwemuError::new(&format!(
                        "cannot bind Mach-O import {}",
                        imp.name
                    )));
                }
            } else {
                log::warn!(
                    "macho64: unresolved import {} at {:#x}",
                    imp.name,
                    bind.got_vmaddr
                );
            }
        }
        let preferred_base = macho.preferred_base()?;
        for rebase in &rebases {
            let target = if rebase.relative {
                preferred_base
                    .checked_add(rebase.target)
                    .ok_or_else(|| MwemuError::new("Mach-O rebase overflow"))?
            } else {
                rebase.target
            };
            if !self
                .maps
                .write_qword(rebase.vmaddr, target | (rebase.high8 << 56))
            {
                return Err(MwemuError::new("cannot rebase Mach-O pointer"));
            }
        }

        Ok(())
    }

    fn map_macos_sentinels(
        &mut self,
        symbols: &mut HashMap<u64, String>,
    ) -> Result<(), MwemuError> {
        for (name, addr) in
            self.map_unix_hooks(macosapi::SENTINEL_MAP, macosapi::SENTINELS.iter().copied())?
        {
            symbols.insert(addr, name.to_owned());
        }
        Ok(())
    }

    fn load_macos_dylibs(
        &mut self,
        libs: &[String],
        symbols: &mut HashMap<u64, String>,
    ) -> Result<HashMap<String, u64>, MwemuError> {
        let mut exports = HashMap::new();
        if self.cfg.maps_folder.is_empty() {
            return Ok(exports);
        }
        let mut loaded = HashSet::new();
        let mut pending = VecDeque::from(libs.to_vec());
        while let Some(path) = pending.pop_front() {
            let name = path.rsplit('/').next().unwrap_or(&path);
            if !loaded.insert(name.to_owned()) {
                continue;
            }
            // Only a single file name may be resolved inside the selected directory.
            if name.contains(['\\', ':']) || name.is_empty() {
                continue;
            }
            let local = self.cfg.get_maps_folder(name);
            if !Path::new(&local).is_file() {
                continue;
            }
            let dylib = Macho64::parse_dylib(&local, self.cfg.arch)?;
            pending.extend(dylib.get_libs());
            let (_, entries) = self.map_macos_image(&dylib, name)?;
            for (symbol, addr) in entries {
                symbols.insert(addr, symbol.clone());
                exports.entry(symbol).or_insert(addr);
            }
        }
        Ok(exports)
    }

    /// Load a Mach-O dylib from disk and map its segments into memory.
    /// Returns (base_address, vec of (symbol_name, absolute_address)).
    pub fn map_dylib_macho64(
        &mut self,
        filename: &str,
        lib_name: &str,
    ) -> (u64, Vec<(String, u64)>) {
        match Macho64::parse_dylib(filename, self.cfg.arch)
            .and_then(|dylib| self.map_macos_image(&dylib, lib_name))
        {
            Ok(image) => image,
            Err(error) => {
                log::error!("cannot load dylib {filename}: {error}");
                (0, Vec::new())
            }
        }
    }

    fn map_macos_image(&mut self, dylib: &Macho64, name: &str) -> Result<DylibImage, MwemuError> {
        // Extracted images can have absolute addresses and gaps between segments.
        let segments = dylib.segments.iter().filter(|seg| seg.vmsize != 0);
        let start = dylib.preferred_base()?;
        let span = segments
            .clone()
            .try_fold(0, |span, seg| {
                (seg.vmaddr - start)
                    .checked_add(seg.vmsize)
                    .map(|end| span.max(end))
            })
            .ok_or_else(|| MwemuError::new("dylib address overflow"))?;
        let base = self
            .maps
            .lib64_alloc(span)
            .ok_or_else(|| MwemuError::new("cannot allocate dylib"))?;
        let stem = name.strip_suffix(".dylib").unwrap_or(name);
        for seg in segments {
            let addr = base + (seg.vmaddr - start);
            let map = format!("{stem}.{}", seg.name);
            let mem = self
                .maps
                .create_map(&map, addr, seg.vmsize, prot_to_permission(seg.initprot))
                .map_err(|e| MwemuError::new(&e))?;
            if !seg.data.is_empty() {
                mem.force_write_bytes(addr, &seg.data);
            }
        }
        self.check_guest_memory_limit()?;
        let exports = dylib
            .get_exports()
            .into_iter()
            .filter(|(_, offset)| {
                *offset < span && self.maps.get_mem_by_addr(base + offset).is_some()
            })
            .map(|(name, offset)| (name, base + offset))
            .collect();
        Ok((base, exports))
    }
}

/// Loader for a 64-bit macOS Mach-O on AArch64.
pub(crate) struct MachoAarch64;

impl FormatLoader for MachoAarch64 {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        emu.cfg.arch = Arch::Aarch64;
        emu.maps.is_64bits = true;
        emu.maps.clear();
        // CLI may have built the emu with x86 defaults; switch the
        // decode state machinery to AArch64 so the run loop doesn't
        // hit `unreachable!()` decoding ARM bytes against
        // `ArchState::X86`.
        emu.ensure_arch_state_aarch64();

        log::trace!("macho64 aarch64 detected.");
        emu.load_macho64(input.path)?;

        apply_entry_point_override(emu);
        Ok(())
    }
}

/// Loader for a 64-bit macOS Mach-O on x86_64.
pub(crate) struct MachoX64;

impl FormatLoader for MachoX64 {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        emu.cfg.arch = Arch::X86_64;
        emu.maps.is_64bits = true;
        emu.maps.clear();

        log::trace!("macho64 x86_64 detected.");
        emu.load_macho64(input.path)?;

        apply_entry_point_override(emu);
        Ok(())
    }
}

/// Loader for a macOS kernel extension.
///
/// A kext has no entry point: it is linked into the emulated kernel and
/// entered at its `start` function, the way `kextload` would.
pub(crate) struct MachoKext;

impl FormatLoader for MachoKext {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        emu.maps.clear();
        log::trace!("macho64 kext detected.");
        emu.load_kext_macho64(input.path)
            .map_err(|err| MwemuError::new(&format!("cannot load kext: {err}")))?;

        enter_kernel_init(emu);
        apply_entry_point_override(emu);
        Ok(())
    }
}
