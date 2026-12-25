mod placement;

use self::placement::{GuestImageBase, ImageRole};
use goblin::pe::dll_characteristic::IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE;
use goblin::pe::header::{
    DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64};
use goblin::pe::section_table::{IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_WRITE};
use std::fmt;
use std::fs;

use crate::api::windows::export_index::ModuleExportIndex;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::image::ImageRegion;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE};
use crate::windows::constants::errors::ERROR_BAD_EXE_FORMAT;
use crate::windows::constants::memory::*;
use crate::windows::peb::{peb32, peb64};
use crate::windows::structures::{TEB, TEB64};
use rs_header::pe::export_index::build_image_export_index;
use rs_header::pe::image::{ImageLayout, aligned_size, section_data, section_size};
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;
use rs_header::pe::shared::{IMAGE_DIRECTORY_ENTRY_EXPORT, ImageDataDirectory};

const OPTIONAL_HEADER_OFFSET: usize = SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
const IMAGE_BASE_OFFSET32: u64 = (OPTIONAL_HEADER_OFFSET + SIZEOF_STANDARD_FIELDS_32) as u64;
const IMAGE_BASE_OFFSET64: u64 = (OPTIONAL_HEADER_OFFSET + SIZEOF_STANDARD_FIELDS_64) as u64;
const INITIAL_LDR_PREVIOUS_LINK: u32 = 0x2c1950;

#[derive(Debug)]
pub(crate) struct PeLoadError {
    code: u64,
    message: String,
}

impl PeLoadError {
    pub(super) fn new(code: u64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn win32_error(&self) -> u64 {
        self.code
    }
}

impl fmt::Display for PeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<MwemuError> for PeLoadError {
    fn from(error: MwemuError) -> Self {
        Self::new(ERROR_BAD_EXE_FORMAT, error.message)
    }
}

impl From<PeLoadError> for MwemuError {
    fn from(error: PeLoadError) -> Self {
        Self::new(&error.message)
    }
}

/// Location of a successfully loaded PE image in guest memory.
#[derive(Debug, Clone, Copy)]
pub struct PeLoadInfo {
    pub base: u64,
    pub header_offset: u32,
}

pub(super) struct MappedPe32 {
    base: u32,
    image: PE32,
    raw: Vec<u8>,
    reflective: bool,
}

impl MappedPe32 {
    pub(super) fn is_executable(&self) -> bool {
        !self.reflective && !self.image.is_dll()
    }
}

/// A relocated PE64 image whose imports can be bound after mapping dependencies.
pub struct MappedPe64 {
    pub base: u64,
    pub image: PE64,
    pub raw: Vec<u8>,
}

impl Emu {
    pub(crate) fn pe_nt_header(&self, base: u64) -> Option<u64> {
        if self.maps.read_word(base)? != DOS_MAGIC {
            return None;
        }
        let offset = self
            .maps
            .read_dword(base.checked_add(PE_POINTER_OFFSET as u64)?)?;
        let header = base.checked_add(offset as u64)?;
        (self.maps.read_dword(header)? == PE_MAGIC).then_some(header)
    }

    fn read_pe_raw(filename: &str) -> Result<Vec<u8>, MwemuError> {
        fs::read(filename)
            .map_err(|error| MwemuError::new(&format!("cannot read PE file '{filename}': {error}")))
    }

    // Register exports before binding imports, including recursively loaded DLLs.
    // Absent or malformed export directories leave the registry unchanged.
    fn register_pe_exports(
        &mut self,
        module_name: &str,
        base: u64,
        raw: &[u8],
        layout: ImageLayout<'_>,
        directories: &[ImageDataDirectory],
    ) {
        let Some(directory) = directories.get(IMAGE_DIRECTORY_ENTRY_EXPORT) else {
            return;
        };
        let Some(parsed) =
            build_image_export_index(raw, layout, directory.virtual_address, directory.size)
        else {
            return;
        };
        if !parsed.is_empty() {
            self.export_indexes.register(ModuleExportIndex::from_parsed(
                module_name.to_string(),
                base,
                parsed,
            ));
        }
    }

    /// PE images use allocation granularity; other library buffers retain the
    /// page-aligned generic allocator. The caller maps the chosen range.
    pub(super) fn alloc_pe_image(&self, size: u64, bottom: u64, top: u64) -> Option<u64> {
        // This is a virtual reservation. map_image charges each backed region to the guest budget.
        const MAX_PE_IMAGE_SIZE: u64 = 1 << 31;
        if size == 0 || size > MAX_PE_IMAGE_SIZE {
            return None;
        }
        self.maps
            .find_free_range(size, ALLOCATION_GRANULARITY, bottom, top)
    }

    fn pe_base_available(&self, base: u64, span: u64, limit: u64) -> bool {
        base >= ALLOCATION_GRANULARITY
            && base.is_multiple_of(ALLOCATION_GRANULARITY)
            && base.checked_add(span).is_some_and(|end| end <= limit)
            && !self.maps.overlaps(base, span)
    }

    fn system_pe_base(&self, is_64: bool, preferred: u64, span: u64, fixed: bool) -> Option<u64> {
        // System-code interception uses dedicated library address ranges.
        if is_64 {
            if fixed && self.pe_base_available(preferred, span, USER64_ADDRESS_LIMIT) {
                return Some(preferred);
            }
            self.alloc_pe_image(span, LIBS64_MIN, LIBS64_MAX)
        } else {
            self.alloc_pe_image(span, LIBS32_MIN, LIBS32_MAX)
        }
    }

    fn set_pe_entry_point(&mut self, base: u64, entry_rva: u32) {
        self.base = base;
        let entry = base + entry_rva as u64;
        let actual = if self.cfg.entry_point == CFG_DEFAULT_BASE {
            entry
        } else {
            self.cfg.entry_point
        };
        self.current_thread_mut().windows_start_address = Some(actual);
        self.set_pc(actual);
        log::trace!("PE base: 0x{base:x}, entry point: 0x{entry:x}, initial PC: 0x{actual:x}");
    }

    /// Load and bind a PE32 image. Only the main image owns process metadata,
    /// the initial instruction pointer and TLS state.
    pub fn load_pe32(
        &mut self,
        filename: &str,
        main_image: bool,
        force_base: u32,
    ) -> Result<PeLoadInfo, MwemuError> {
        let mapped = self.map_pe32_image(filename, main_image, force_base)?;
        self.bind_pe32(
            filename,
            mapped,
            ImageRole::from_main_image(main_image),
            false,
        )
    }

    pub(crate) fn load_system_pe32(
        &mut self,
        filename: &str,
        dll: &str,
    ) -> Result<PeLoadInfo, MwemuError> {
        let mapped = self.map_pe32_image(filename, false, 0)?;
        // A recursive import must find this mapping while its IAT is still being bound.
        peb32::dynamic_link_module(mapped.base as u64, mapped.image.dos.e_lfanew, dll, self);
        self.bind_pe32(filename, mapped, ImageRole::SystemLibrary, false)
    }

    pub(super) fn map_pe32_image(
        &mut self,
        filename: &str,
        main_image: bool,
        force_base: u32,
    ) -> Result<MappedPe32, MwemuError> {
        let raw = Self::read_pe_raw(filename)?;
        Ok(self.map_pe32_bytes(
            filename,
            raw,
            ImageRole::from_main_image(main_image),
            force_base,
        )?)
    }

    pub(super) fn map_main_pe32(
        &mut self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<MappedPe32, MwemuError> {
        Ok(self.map_pe32_bytes(filename, bytes.to_vec(), ImageRole::Main, 0)?)
    }

    fn pe_region_name(&self, stem: &str, role: ImageRole) -> String {
        // A host EXE and its companion DLL can share a stem. Keep their
        // memory regions distinct without changing export lookup names.
        if role == ImageRole::GuestDll && self.maps.exists_mapname(&format!("{stem}.pe")) {
            format!("{stem}.dll")
        } else {
            stem.to_owned()
        }
    }

    fn map_pe32_bytes(
        &mut self,
        filename: &str,
        raw: Vec<u8>,
        role: ImageRole,
        force_base: u32,
    ) -> Result<MappedPe32, PeLoadError> {
        let map_name = self.pe_region_name(&self.filename_to_mapname(filename), role);
        if !PE32::is_pe32(&raw) {
            return Err(MwemuError::new(&format!("'{filename}' is not a PE32 image")).into());
        }
        let pe32 = PE32::parse(filename, &raw)
            .map_err(|error| PeLoadError::new(ERROR_BAD_EXE_FORMAT, error.to_string()))?;
        let mut image_span = pe32.image_layout().mapped_size();
        let is_reflective = role != ImageRole::GuestDll
            && raw
                .windows(b"ReflectiveLoader".len())
                .any(|w| w == b"ReflectiveLoader");
        if is_reflective {
            image_span = image_span.max(raw.len() as u64);
        }
        let base = if force_base != 0 {
            force_base
        } else if role == ImageRole::Main && self.cfg.code_base_addr != CFG_DEFAULT_BASE {
            u32::try_from(self.cfg.code_base_addr).map_err(|_| {
                MwemuError::new("configured PE32 base exceeds the x86 address space")
            })?
        } else if role == ImageRole::SystemLibrary {
            self.system_pe_base(false, pe32.opt.image_base as u64, image_span, false)
                .ok_or_else(|| {
                    MwemuError::new(&format!("cannot allocate PE32 library '{filename}'"))
                })? as u32
        } else {
            GuestImageBase {
                preferred: pe32.opt.image_base as u64,
                coff_flags: pe32.fh.characteristics,
                dll_flags: pe32.opt.dll_characteristics,
                relocatable: !is_reflective && pe32.can_relocate(&raw),
                is_64: false,
            }
            .choose(self, filename, image_span, role)? as u32
        };
        let regions = if is_reflective {
            vec![ImageRegion {
                name: format!("{map_name}.pe"),
                offset: 0,
                size: image_span,
                permission: Permission::READ_WRITE_EXECUTE,
                data: &raw,
            }]
        } else {
            image_regions(&map_name, &raw, pe32.image_layout())
        };
        self.maps
            .map_image(base as u64, image_span, &regions)
            .map_err(|error| {
                MwemuError::new(&format!("cannot map PE32 image '{filename}': {error}"))
            })?;

        // ASLR updates the guest header. Relocation deltas still use the on-disk base.
        if !is_reflective
            && pe32.opt.dll_characteristics & IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE != 0
            && base != pe32.opt.image_base
        {
            let offset = pe32.dos.e_lfanew as u64 + IMAGE_BASE_OFFSET32;
            self.update_mapped_image_base(
                base as u64,
                image_span,
                &regions,
                offset,
                &base.to_le_bytes(),
            )?;
        }

        Ok(MappedPe32 {
            base,
            image: pe32,
            raw,
            reflective: is_reflective,
        })
    }

    fn update_mapped_image_base(
        &mut self,
        base: u64,
        span: u64,
        regions: &[ImageRegion<'_>],
        offset: u64,
        value: &[u8],
    ) -> Result<(), MwemuError> {
        let fits = regions.first().is_some_and(|header| {
            header.offset == 0 && offset + value.len() as u64 <= header.data.len() as u64
        });
        if !fits || !self.maps.write_bytes(base + offset, value) {
            self.maps.unmap_range(base, span);
            return Err(MwemuError::new(
                "PE ImageBase lies outside the mapped header",
            ));
        }
        Ok(())
    }

    pub(super) fn bind_main_pe32(
        &mut self,
        filename: &str,
        mapped: MappedPe32,
        guest_startup: bool,
    ) -> Result<PeLoadInfo, MwemuError> {
        self.bind_pe32(filename, mapped, ImageRole::Main, guest_startup)
    }

    fn bind_pe32(
        &mut self,
        filename: &str,
        mapped: MappedPe32,
        role: ImageRole,
        guest_startup: bool,
    ) -> Result<PeLoadInfo, MwemuError> {
        let main_image = role == ImageRole::Main;
        let guest_dependency = role == ImageRole::GuestDll;
        let MappedPe32 {
            base,
            image: mut pe32,
            raw,
            reflective: is_reflective,
        } = mapped;
        let map_name = self.filename_to_mapname(filename);
        let is_maps = filename.contains("windows/x86/");
        if main_image {
            self.set_pe_entry_point(base as u64, pe32.opt.address_of_entry_point);
            if self.maps.get_map_by_name("peb").is_some() {
                peb32::update_peb_image_base(self, base);
            }
        }
        if !is_reflective {
            pe32.apply_relocations(&raw, self, base);
        }
        self.register_pe_exports(
            &map_name,
            base as u64,
            &raw,
            pe32.image_layout(),
            &pe32.opt.data_directory,
        );

        // The guest loader owns static imports and process TLS during SSDT startup.
        if !guest_startup
            && !is_reflective
            && (main_image || guest_dependency || self.cfg.emulate_winapi)
            && (!is_maps || self.cfg.emulate_winapi)
        {
            pe32.iat_binding(&raw, self, base);
            pe32.delay_load_binding(&raw, self, base);
        }
        let info = PeLoadInfo {
            base: base as u64,
            header_offset: pe32.dos.e_lfanew,
        };
        if main_image {
            if !guest_startup {
                peb32::create_ldr_entry(
                    self,
                    base,
                    self.pc() as u32,
                    &map_name,
                    0,
                    INITIAL_LDR_PREVIOUS_LINK,
                )?;
                let exe_name = self.cfg.exe_name.clone();
                peb32::update_ldr_entry_base(&exe_name, base as u64, self);
                self.initialize_pe32_tls(&pe32, &raw, base);
            }
            self.process_execute_flags = None;
            self.pe32_flat_loaded = is_reflective;
            self.pe32 = Some(pe32);
            self.pe32_raw = Some(raw);
        }
        Ok(info)
    }

    /// Map a section for the x86 guest loader. It resolves imports and runs DLL initialization.
    pub(crate) fn map_dll_pe32(&mut self, filename: &str) -> Result<(u64, u64), MwemuError> {
        let mapped = self.map_pe32_image(filename, false, 0)?;
        let base = mapped.base as u64;
        let size = mapped.image.image_layout().mapped_size();
        mapped
            .image
            .apply_relocations(&mapped.raw, self, mapped.base);
        let name = self.filename_to_mapname(filename);
        self.register_pe_exports(
            &name,
            base,
            &mapped.raw,
            mapped.image.image_layout(),
            &mapped.image.opt.data_directory,
        );
        Ok((base, size))
    }

    /// Map and relocate a PE64 DLL without binding its imports.
    pub fn map_dll_pe64(&mut self, filename: &str) -> Result<MappedPe64, MwemuError> {
        self.map_pe64_image(filename, false, 0)
    }

    fn map_pe64_image(
        &mut self,
        filename: &str,
        main_image: bool,
        force_base: u64,
    ) -> Result<MappedPe64, MwemuError> {
        let raw = Self::read_pe_raw(filename)?;
        Ok(self.map_pe64_bytes(
            filename,
            raw,
            ImageRole::from_main_image(main_image),
            force_base,
        )?)
    }

    fn map_pe64_bytes(
        &mut self,
        filename: &str,
        raw: Vec<u8>,
        role: ImageRole,
        force_base: u64,
    ) -> Result<MappedPe64, PeLoadError> {
        if !PE64::is_pe64(&raw) {
            return Err(MwemuError::new(&format!("'{filename}' is not a PE64 image")).into());
        }
        let image = PE64::parse(filename, &raw)
            .map_err(|error| PeLoadError::new(ERROR_BAD_EXE_FORMAT, error.to_string()))?;
        let image_span = image.image_layout().mapped_size();
        let base = if force_base != 0 {
            force_base
        } else if role == ImageRole::Main && self.cfg.code_base_addr != CFG_DEFAULT_BASE {
            self.cfg.code_base_addr
        } else if role == ImageRole::SystemLibrary {
            self.system_pe_base(
                true,
                image.opt.image_base,
                image_span,
                !image.has_relocations(),
            )
            .ok_or_else(|| MwemuError::new(&format!("cannot allocate PE64 library '{filename}'")))?
        } else {
            GuestImageBase {
                preferred: image.opt.image_base,
                coff_flags: image.fh.characteristics,
                dll_flags: image.opt.dll_characteristics,
                relocatable: image.can_relocate(&raw),
                is_64: true,
            }
            .choose(self, filename, image_span, role)?
        };
        let map_name = self.filename_to_mapname(filename);
        let region_name = self.pe_region_name(&map_name, role);
        let regions = image_regions(&region_name, &raw, image.image_layout());
        self.maps
            .map_image(base, image_span, &regions)
            .map_err(|error| {
                MwemuError::new(&format!("cannot map PE64 image '{filename}': {error}"))
            })?;
        // LdrInitializeThunk applies the EXE's relocation directory when it starts the process.
        let guest_relocates = role == ImageRole::Main
            && !image.is_dll()
            && self.cfg.emulate_winapi
            && self.resolve_ntdll_export("LdrInitializeThunk") != 0;
        if !guest_relocates
            && image.opt.dll_characteristics & IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE != 0
            && base != image.opt.image_base
        {
            let offset = image.dos.e_lfanew as u64 + IMAGE_BASE_OFFSET64;
            self.update_mapped_image_base(base, image_span, &regions, offset, &base.to_le_bytes())?;
        }
        if !guest_relocates {
            image.apply_relocations(&raw, self, base);
        }
        self.register_pe_exports(
            &map_name,
            base,
            &raw,
            image.image_layout(),
            &image.opt.data_directory,
        );
        Ok(MappedPe64 { base, image, raw })
    }

    /// Load and bind a PE64 image. Dependency loading preserves main-image state.
    pub fn load_pe64(
        &mut self,
        filename: &str,
        main_image: bool,
        force_base: u64,
    ) -> Result<PeLoadInfo, MwemuError> {
        let mapped = self.map_pe64_image(filename, main_image, force_base)?;
        self.bind_pe64_image(filename, main_image, mapped)
    }

    pub(super) fn load_any_cpu_pe64(
        &mut self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<(), MwemuError> {
        let mapped = self.map_main_pe32(filename, bytes)?;
        let base = mapped.base as u64;
        let opt = &mapped.image.opt;
        self.init_pe_stack64(
            opt.size_of_stack_reserve as u64,
            opt.size_of_stack_commit as u64,
        )?;
        self.set_pe_entry_point(base, 0);
        peb64::update_peb_image_base(self, base);
        self.install_managed_entry64()?;
        let map_name = self.filename_to_mapname(filename);
        peb64::create_ldr_entry(
            self,
            base,
            self.pc(),
            &map_name,
            0,
            INITIAL_LDR_PREVIOUS_LINK as u64,
        )?;
        let exe_name = self.cfg.exe_name.clone();
        peb64::update_ldr_entry_base(&exe_name, base, self);
        self.pe32 = Some(mapped.image);
        self.pe32_raw = Some(mapped.raw);
        Ok(())
    }

    pub(super) fn load_main_pe64(
        &mut self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PeLoadInfo, MwemuError> {
        let mapped = self.map_pe64_bytes(filename, bytes.to_vec(), ImageRole::Main, 0)?;
        if self.cfg.arch == Arch::X86_64 {
            let image = &mapped.image;
            let (reserve, commit) = if image.is_dll() {
                (0, 0)
            } else {
                (
                    image.opt.size_of_stack_reserve,
                    image.opt.size_of_stack_commit,
                )
            };
            self.init_pe_stack64(reserve, commit)?;
        }
        self.bind_pe64_image(filename, true, mapped)
    }

    fn bind_pe64_image(
        &mut self,
        filename: &str,
        main_image: bool,
        mapped: MappedPe64,
    ) -> Result<PeLoadInfo, MwemuError> {
        let MappedPe64 {
            base,
            mut image,
            raw,
        } = mapped;
        if main_image {
            self.set_pe_entry_point(base, image.opt.address_of_entry_point);
            if self.maps.get_map_by_name("peb").is_some() {
                peb64::update_peb_image_base(self, base);
            }
        }
        // SSDT mode defers the main image's imports to LdrInitializeThunk.
        // Dependencies need bound imports even when API stubs handle their exports.
        if !self.cfg.emulate_winapi || !main_image {
            image.iat_binding(&raw, self, base);
            image.delay_load_binding(&raw, self, base);
        }
        let info = PeLoadInfo {
            base,
            header_offset: image.dos.e_lfanew,
        };
        if main_image {
            if !self.cfg.emulate_winapi {
                let map_name = self.filename_to_mapname(filename);
                peb64::create_ldr_entry(
                    self,
                    base,
                    self.pc(),
                    &map_name,
                    0,
                    INITIAL_LDR_PREVIOUS_LINK as _,
                )?;
                let exe_name = self.cfg.exe_name.clone();
                peb64::update_ldr_entry_base(&exe_name, base, self);
            }
            self.initialize_pe64_tls(&image, &raw, base);
            self.pe64 = Some(image);
            self.pe64_raw = Some(raw);
        }
        Ok(info)
    }

    pub(super) fn map_guest_pe(
        &mut self,
        name: &str,
        raw: Vec<u8>,
        portable: bool,
    ) -> Result<u64, PeLoadError> {
        if portable {
            // The PE32 import and entry thunks are x86 code. The running CLR
            // reads the mapped metadata directly, including for managed EXEs.
            let mapped = self.map_pe32_bytes(name, raw, ImageRole::GuestDll, 0)?;
            return Ok(mapped.base as u64);
        }
        if self.cfg.arch.is_64bits() {
            let MappedPe64 {
                base,
                mut image,
                raw,
            } = self.map_pe64_bytes(name, raw, ImageRole::GuestDll, 0)?;
            image.iat_binding(&raw, self, base);
            image.delay_load_binding(&raw, self, base);
            Ok(base)
        } else {
            let mapped = self.map_pe32_bytes(name, raw, ImageRole::GuestDll, 0)?;
            Ok(self
                .bind_pe32(name, mapped, ImageRole::GuestDll, false)?
                .base)
        }
    }

    fn initialize_pe32_tls(&mut self, pe32: &PE32, raw: &[u8], base: u32) {
        let delta = (base as u64).wrapping_sub(pe32.opt.image_base as u64);
        self.tls_callbacks = pe32
            .get_tls_callbacks(raw, 0)
            .into_iter()
            .map(|cb| cb.wrapping_add(delta))
            .collect();
        log::trace!("PE32 has {} TLS callback(s)", self.tls_callbacks.len());
        if let Some(tls_dir) = pe32.get_tls_directory(raw) {
            let delta = base.wrapping_sub(pe32.opt.image_base);
            let tls_index_va = tls_dir.tls_index.wrapping_add(delta) as u64;
            self.maps.write_dword(tls_index_va, 0);
            log::trace!("TLS: wrote _tls_index=0 at 0x{:x}", tls_index_va);

            let data_start = tls_dir.tls_data_start.wrapping_add(delta) as u64;
            let data_end = tls_dir.tls_data_end.wrapping_add(delta) as u64;
            let template_sz = data_end.saturating_sub(data_start) as usize;
            let total_sz = template_sz + tls_dir.zero_fill_size as usize;

            if total_sz > 0
                && let Some(tls_data_addr) = self.maps.alloc((total_sz as u64).max(PAGE_SIZE))
            {
                let _ = self.maps.create_map(
                    ".tls_data",
                    tls_data_addr,
                    (total_sz as u64).max(PAGE_SIZE),
                    Permission::READ_WRITE,
                );
                if template_sz > 0 {
                    self.maps.memcpy(tls_data_addr, data_start, template_sz);
                }
                // TEB+0x2C -> pointer array; array[0] -> tls data
                if let Some(tls_ptrs_addr) = self.maps.alloc(PAGE_SIZE) {
                    let _ = self.maps.create_map(
                        ".tls_ptrs",
                        tls_ptrs_addr,
                        PAGE_SIZE,
                        Permission::READ_WRITE,
                    );
                    self.maps.write_dword(tls_ptrs_addr, tls_data_addr as u32);
                    if self.maps.exists_mapname("teb") {
                        let teb_base = self.maps.get_mem("teb").get_base();
                        self.maps.write_dword(
                            teb_base + TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
                            tls_ptrs_addr as u32,
                        );
                        log::trace!(
                            "TLS: TEB+0x2C=0x{:x} -> [0]=0x{:x} ({}+{} bytes)",
                            tls_ptrs_addr,
                            tls_data_addr,
                            template_sz,
                            tls_dir.zero_fill_size
                        );
                    }
                }
            }
        }
    }

    fn initialize_pe64_tls(&mut self, pe64: &PE64, raw: &[u8], base: u64) {
        let delta = base.wrapping_sub(pe64.opt.image_base);
        self.tls_callbacks = pe64
            .get_tls_callbacks(raw, 0)
            .into_iter()
            .map(|cb| cb.wrapping_add(delta))
            .collect();
        log::trace!("PE64 has {} TLS callback(s)", self.tls_callbacks.len());
        if let Some(tls_dir) = pe64.get_tls_directory(raw) {
            let delta = base.wrapping_sub(pe64.opt.image_base);
            let tls_index_va = tls_dir.tls_index.wrapping_add(delta);
            self.maps.write_dword(tls_index_va, 0);
            log::trace!("TLS: wrote _tls_index=0 at 0x{:x}", tls_index_va);

            let data_start = tls_dir.tls_data_start.wrapping_add(delta);
            let data_end = tls_dir.tls_data_end.wrapping_add(delta);
            let template_sz = data_end.saturating_sub(data_start) as usize;
            let total_sz = template_sz + tls_dir.zero_fill_size as usize;

            if total_sz > 0
                && let Some(tls_data_addr) = self.maps.alloc((total_sz as u64).max(PAGE_SIZE))
            {
                let _ = self.maps.create_map(
                    ".tls_data",
                    tls_data_addr,
                    (total_sz as u64).max(PAGE_SIZE),
                    Permission::READ_WRITE,
                );
                if template_sz > 0 {
                    self.maps.memcpy(tls_data_addr, data_start, template_sz);
                }
                // TEB+0x58 -> pointer array; array[0] -> tls data
                if let Some(tls_ptrs_addr) = self.maps.alloc(PAGE_SIZE) {
                    let _ = self.maps.create_map(
                        ".tls_ptrs",
                        tls_ptrs_addr,
                        PAGE_SIZE,
                        Permission::READ_WRITE,
                    );
                    self.maps.write_qword(tls_ptrs_addr, tls_data_addr);
                    if self.maps.exists_mapname("teb") {
                        let teb_base = self.maps.get_mem("teb").get_base();
                        self.maps.write_qword(
                            teb_base + TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
                            tls_ptrs_addr,
                        );
                        log::trace!(
                            "TLS: TEB+0x58=0x{:x} -> [0]=0x{:x} ({}+{} bytes)",
                            tls_ptrs_addr,
                            tls_data_addr,
                            template_sz,
                            tls_dir.zero_fill_size
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn image_regions<'a>(
    module: &str,
    raw: &'a [u8],
    layout: ImageLayout<'_>,
) -> Vec<ImageRegion<'a>> {
    if layout.is_flat() {
        // Windows maps low-alignment images as one executable copy-on-write
        // view. Use the existing writable approximation until image COW exists.
        return vec![ImageRegion {
            name: format!("{module}.pe"),
            offset: 0,
            size: layout.mapped_size(),
            permission: Permission::READ_WRITE_EXECUTE,
            data: &raw[..raw.len().min(layout.size as usize)],
        }];
    }
    let mut regions = vec![ImageRegion {
        name: format!("{module}.pe"),
        offset: 0,
        size: aligned_size(layout.headers, layout.alignment),
        permission: Permission::READ_WRITE,
        data: &raw[..raw.len().min(layout.headers as usize)],
    }];
    for section in layout.sections {
        let size = section_size(section, layout.alignment);
        if size == 0 {
            continue;
        }
        let original_name = section.get_name();
        let section_name = original_name.replace([' ', '\t', '\n', '\r'], "");
        let section_name = if section_name.is_empty() {
            format!("{:x}", section.virtual_address)
        } else {
            section_name
        };
        let mut name = format!("{module}{section_name}");
        if regions.iter().any(|region| region.name == name) {
            name = format!("{name}_{:x}", section.virtual_address);
        }
        // Windows init patches .didat before calling VirtualProtect; keep the
        // existing writable approximation until image COW is implemented.
        let permission = Permission::from_flags(
            section.characteristics & IMAGE_SCN_MEM_READ != 0,
            section.characteristics & IMAGE_SCN_MEM_WRITE != 0 || original_name.trim() == ".didat",
            section.characteristics & IMAGE_SCN_MEM_EXECUTE != 0,
        );
        regions.push(ImageRegion {
            name,
            offset: section.virtual_address as u64,
            size,
            permission,
            data: section_data(raw, section, layout.alignment),
        });
    }
    regions
}
