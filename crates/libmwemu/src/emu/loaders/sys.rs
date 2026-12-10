//! Loading a Windows driver: the `.sys` path.
//!
//! A `.sys` is an ordinary PE64 image with `DriverEntry` as its entry point
//! and imports from `ntoskrnl.exe`, `HAL.dll`, `FLTMGR.SYS`, `WDFLDR.SYS` and
//! friends. Unlike a `.ko` it is already laid out, so loading is the PE path
//! with kernel-space placement:
//!
//! 1. map the sections at the kernel module base and apply base relocations,
//! 2. bind every import to the emulated kernel — an interceptable stub for a
//!    function, zeroed storage for a data export like `IoDeviceObjectType`,
//! 3. record `DriverEntry` as the module's init.
//!
//! Nothing executes as a side effect of loading. `DriverEntry` is run
//! explicitly by [`Emu::run_module_init`] / [`Emu::run_driver_entry`], which
//! also builds the `DRIVER_OBJECT` the driver expects.

use goblin::pe::section_table::{IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_WRITE};
use goblin::pe::subsystem::IMAGE_SUBSYSTEM_NATIVE;
use rs_header::elf::Perm;
use rs_header::elf::relocatable::{RelSection, RelSymbol};
use rs_header::pe::export_index::{ExportTarget, build_image_export_index};
use rs_header::pe::pe64::PE64;
use rs_header::pe::readers::{read_c_string, read_u64_le};
use rs_header::pe::shared::{
    IMAGE_DIRECTORY_ENTRY_EXPORT, IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG, IMAGE_FILE_MACHINE_AMD64,
};
use std::{collections::HashSet, fs, path::Path};

use super::format::{FormatLoader, LoadInput, apply_entry_point_override, enter_kernel_init};
use super::pe::image_regions;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::kernel::{KernelOs, ModuleImage, windows};

const SECURITY_COOKIE_OFFSET: u64 = 0x58;
// Win64 stack-cookie checks require the most significant 16 bits to be zero.
const DRIVER_SECURITY_COOKIE: u64 = 0x0000_454d_5521_4d57;

/// Libraries only a kernel-mode image imports.
const KERNEL_LIBRARIES: &[&str] = &[
    "ntoskrnl.exe",
    "hal.dll",
    "fltmgr.sys",
    "wdfldr.sys",
    "ndis.sys",
    "ksecdd.sys",
    "cng.sys",
    "netio.sys",
    "storport.sys",
    "wdf01000.sys",
    "tdi.sys",
    "fwpkclnt.sys",
    "ntstrsafe.sys",
    "clfs.sys",
    "ci.dll",
    "bootvid.dll",
    "kdcom.dll",
    "pshed.dll",
    "hidclass.sys",
    "usbd.sys",
    "scsiport.sys",
    "videoprt.sys",
    "dxgkrnl.sys",
    "ks.sys",
    "portcls.sys",
];

/// Is this PE64 a kernel-mode driver rather than a user-mode program?
///
/// The subsystem says *native*, and the imports come from the kernel: a
/// native user-mode image (smss, autochk) imports `ntdll.dll` instead.
pub fn is_kernel_driver(raw: &[u8]) -> bool {
    if !PE64::is_pe64(raw) {
        return false;
    }
    let Ok(pe) = PE64::parse("", raw) else {
        return false;
    };
    if pe.fh.machine != IMAGE_FILE_MACHINE_AMD64 || pe.opt.subsystem != IMAGE_SUBSYSTEM_NATIVE {
        return false;
    }
    let imports: Vec<String> = pe
        .image_import_descriptor
        .iter()
        .map(|d| d.name.trim().to_ascii_lowercase())
        .collect();
    !imports.iter().any(|n| n == "ntdll.dll")
}

impl Emu {
    /// Seed `__security_cookie` the way the kernel's image loader does.
    ///
    /// The Load Config directory names the cookie's address; the kernel
    /// writes a random value there before DriverEntry, and the driver's own
    /// `__security_init_cookie` fast-fails (code 6) if it still finds the
    /// compile-time default. A fixed value keeps runs reproducible.
    fn init_security_cookie(&mut self, image: &PE64, base: u64) {
        let Some(dir) = image
            .opt
            .data_directory
            .get(IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG)
        else {
            return;
        };
        if dir.virtual_address == 0 || (dir.size as u64) < SECURITY_COOKIE_OFFSET + 8 {
            return;
        }
        let cookie_va = self
            .maps
            .read_qword(base + dir.virtual_address as u64 + SECURITY_COOKIE_OFFSET)
            .unwrap_or(0);
        if cookie_va == 0 {
            return;
        }
        if let Some(mem) = self.maps.get_mem_by_addr_mut(cookie_va) {
            mem.force_write_qword(cookie_va, DRIVER_SECURITY_COOKIE);
            self.security_cookie_va = cookie_va;
            log::debug!("security cookie seeded at 0x{:x}", cookie_va);
        }
    }

    /// Read the current value of `__security_cookie` from memory.
    pub fn read_security_cookie(&self) -> Option<u64> {
        if self.security_cookie_va == 0 {
            return None;
        }
        self.maps.read_qword(self.security_cookie_va)
    }

    /// Load a Windows driver and link it against the emulated kernel.
    ///
    /// Returns the image base. `DriverEntry` is *not* executed; call
    /// [`Emu::run_module_init`] for that.
    pub fn load_sys_driver(&mut self, filename: &str) -> Result<u64, MwemuError> {
        let raw = fs::read(filename)
            .map_err(|e| MwemuError::new(&format!("cannot read {}: {}", filename, e)))?;
        if !PE64::is_pe64(&raw) {
            return Err(MwemuError::new(&format!(
                "{} is not a PE64 image",
                filename
            )));
        }
        let image =
            PE64::parse(filename, &raw).map_err(|error| MwemuError::new(&error.to_string()))?;
        if image.fh.machine != IMAGE_FILE_MACHINE_AMD64 {
            return Err(MwemuError::new(&format!(
                "unsupported driver architecture: machine 0x{:x} (only x64 drivers for now)",
                image.fh.machine
            )));
        }

        self.cfg.arch = Arch::X86_64;
        self.maps.is_64bits = true;
        self.filename = filename.to_string();
        self.cfg.filename = filename.to_string();

        self.kernel_init(KernelOs::Windows);
        windows::bootstrap(self);

        let base = self
            .kernel
            .as_ref()
            .ok_or_else(|| MwemuError::new("kernel env not present for .sys loading"))?
            .layout
            .module_base;
        let stem = Path::new(filename)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "driver".to_string());

        // --- map the image ---------------------------------------------------
        let layout = image.image_layout();
        let span = layout.mapped_size();
        let regions = image_regions(&stem, &raw, layout);
        self.maps
            .map_image(base, span, &regions)
            .map_err(|e| MwemuError::new(&format!("cannot map {}: {}", filename, e)))?;
        image.apply_relocations(&raw, self, base);
        self.init_security_cookie(&image, base);

        // --- bind imports to the emulated kernel -------------------------------
        let mut imports: Vec<String> = Vec::new();
        let mut unresolved: Vec<String> = Vec::new();
        for desc in &image.image_import_descriptor {
            let library = desc.name.trim().to_string();
            let mut lookup = if desc.original_first_thunk == 0 {
                desc.first_thunk
            } else {
                desc.original_first_thunk
            };
            let mut slot = desc.first_thunk;
            if lookup == 0 || slot == 0 {
                continue;
            }
            while let Some(data) = image.image_layout().data_at(&raw, lookup) {
                if data.len() < 8 {
                    break;
                }
                let thunk = read_u64_le(data, 0);
                if thunk == 0 {
                    break;
                }
                let name = if thunk & (1 << 63) != 0 {
                    format!("{}#{}", library, thunk & 0xffff)
                } else {
                    image
                        .image_layout()
                        .data_at(&raw, thunk as u32)
                        .map(|d| read_c_string(d, 2))
                        .unwrap_or_default()
                };
                if !name.is_empty() {
                    match self.kernel_resolve_import(&name) {
                        Some(addr) => {
                            // The IAT lives in read-only .rdata: patch it the
                            // way the loader does, not the way the driver may.
                            if let Some(mem) = self.maps.get_mem_by_addr_mut(base + slot as u64) {
                                mem.force_write_qword(base + slot as u64, addr);
                            }
                        }
                        None => log::warn!("import {}!{} did not resolve", library, name),
                    }
                    if !windows::is_implemented(&name) && windows::data_symbol_size(&name).is_none()
                    {
                        unresolved.push(name.clone());
                    }
                    imports.push(name);
                }
                lookup += 8;
                slot += 8;
            }
        }
        unresolved.sort();
        unresolved.dedup();

        // --- sections and symbols -----------------------------------------------
        let sections: Vec<RelSection> = image
            .sect_hdr
            .iter()
            .enumerate()
            .map(|(i, s)| RelSection {
                index: i,
                name: s.get_name().trim().to_string(),
                addr: base + s.virtual_address as u64,
                size: s.virtual_size.max(s.size_of_raw_data) as u64,
                perm: Perm::from_flags(
                    s.characteristics & IMAGE_SCN_MEM_READ != 0,
                    s.characteristics & IMAGE_SCN_MEM_WRITE != 0,
                    s.characteristics & IMAGE_SCN_MEM_EXECUTE != 0,
                ),
            })
            .collect();
        let entry = base + image.opt.address_of_entry_point as u64;
        let mut symbols = vec![RelSymbol {
            name: "DriverEntry".to_string(),
            addr: entry,
            size: 0,
            is_func: true,
            is_global: true,
        }];
        if let Some(dir) = image.opt.data_directory.get(IMAGE_DIRECTORY_ENTRY_EXPORT)
            && let Some(parsed) =
                build_image_export_index(&raw, image.image_layout(), dir.virtual_address, dir.size)
        {
            for e in &parsed.named_exports {
                if let Some(Some(target)) = parsed.ordinal_targets.get(e.ordinal_index as usize)
                    && let ExportTarget::Direct { rva } = target
                {
                    symbols.push(RelSymbol {
                        name: e.name.clone(),
                        addr: base + *rva as u64,
                        size: 0,
                        is_func: true,
                        is_global: true,
                    });
                }
            }
        }

        // COFF symbol table — debug builds and many drivers carry it
        #[allow(clippy::collapsible_if)]
        if image.fh.pointer_to_symbol_table != 0 && image.fh.number_of_symbols != 0 {
            if let Ok(Some(sym_table)) = goblin::pe::header::CoffHeader::symbols(
                &goblin::pe::header::CoffHeader {
                    machine: image.fh.machine,
                    number_of_sections: image.fh.number_of_sections,
                    time_date_stamp: image.fh.time_date_stamp,
                    pointer_to_symbol_table: image.fh.pointer_to_symbol_table,
                    number_of_symbol_table: image.fh.number_of_symbols,
                    size_of_optional_header: image.fh.size_of_optional_header,
                    characteristics: image.fh.characteristics,
                },
                &raw,
            ) {
                let strtab = goblin::pe::header::CoffHeader::strings(
                    &goblin::pe::header::CoffHeader {
                        machine: image.fh.machine,
                        number_of_sections: image.fh.number_of_sections,
                        time_date_stamp: image.fh.time_date_stamp,
                        pointer_to_symbol_table: image.fh.pointer_to_symbol_table,
                        number_of_symbol_table: image.fh.number_of_symbols,
                        size_of_optional_header: image.fh.size_of_optional_header,
                        characteristics: image.fh.characteristics,
                    },
                    &raw,
                )
                .ok()
                .flatten();
                let have: HashSet<String> = symbols.iter().map(|s| s.name.clone()).collect();
                for (_idx, inline_name, sym) in sym_table.iter() {
                    if sym.section_number < 1 || sym.value == 0 {
                        continue;
                    }
                    let is_func = sym.typ == 0x20;
                    let is_external = sym.storage_class == 2;
                    if !is_func && !is_external {
                        continue;
                    }
                    let name = inline_name
                        .map(String::from)
                        .or_else(|| {
                            strtab
                                .as_ref()
                                .and_then(|st| sym.name(st).ok())
                                .map(String::from)
                        })
                        .unwrap_or_default();
                    if name.is_empty() || have.contains(&name) {
                        continue;
                    }
                    let sec_idx = (sym.section_number - 1) as usize;
                    let addr = sections
                        .get(sec_idx)
                        .map(|s| s.addr + sym.value as u64)
                        .unwrap_or(base + sym.value as u64);
                    symbols.push(RelSymbol {
                        name,
                        addr,
                        size: 0,
                        is_func,
                        is_global: is_external,
                    });
                }
            }
        }

        log::info!(
            "loaded driver '{}' at 0x{:x} ({} bytes, {} sections, {} imports, DriverEntry 0x{:x})",
            stem,
            base,
            span,
            sections.len(),
            imports.len(),
            entry
        );
        if !unresolved.is_empty() {
            log::warn!(
                "driver imports {} symbol(s) with no kernel implementation: {}",
                unresolved.len(),
                unresolved.join(", ")
            );
        }

        let module = ModuleImage {
            name: stem,
            base,
            size: span,
            init: Some(entry),
            exit: None,
            sections,
            symbols,
            unresolved,
        };
        self.kernel
            .as_mut()
            .ok_or_else(|| MwemuError::new("kernel env not present for .sys loading"))?
            .module = module;

        self.base = base;
        self.pe64 = Some(image);
        self.pe64_raw = Some(raw);
        Ok(base)
    }
}

/// Loader for a Windows kernel driver (native-subsystem PE32+).
///
/// A driver has no user-mode entry point: it is linked into the emulated
/// kernel and entered at `DriverEntry`, the way the loader would.
pub(crate) struct PeSysDriver;

impl FormatLoader for PeSysDriver {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        log::trace!("PE64 kernel driver detected.");
        emu.maps.clear();
        emu.load_sys_driver(input.path)
            .map_err(|err| MwemuError::new(&format!("cannot load driver: {err}")))?;

        enter_kernel_init(emu);
        apply_entry_point_override(emu);
        Ok(())
    }
}
