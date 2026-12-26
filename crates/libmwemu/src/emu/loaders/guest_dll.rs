mod tls;

use goblin::pe::PE;
use rs_header::pe::image::aligned_size;
use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386};
use serde::{Deserialize, Serialize};

use self::tls::DllTls;
use super::pe::PeLoadError;
use crate::api::windows::export_index::normalize_module_name;
use crate::arch::Arch;
use crate::clr;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::guest_files::{self, GuestFileRead};
use crate::winapi::common::{file_names, modules};
use crate::winapi::policy::invoke_callback;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use crate::windows::constants::process::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use crate::windows::peb::{peb32, peb64, unlink_dynamic_entry};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct GuestDll {
    path: String,
    name: String,
    span: u64,
    entry: u64,
    ldr: u64,
    references: u32,
    dependencies: Vec<u64>,
    initializing: bool,
    tls: Option<DllTls>,
}

struct GuestImageLayout {
    span: u64,
    entry_rva: u64,
    header_offset: u32,
    portable: bool,
    tls: Option<DllTls>,
}

impl Emu {
    pub(crate) fn disable_thread_notifications(&self, module: u64) -> bool {
        // Only process attach/detach are delivered today. Static TLS still
        // requires thread initialization and cannot opt out.
        if let Some(dll) = self.guest_dlls.get(&module) {
            return dll.tls.is_none();
        }
        module != 0 && self.export_indexes.get_by_base(module).is_some()
    }

    pub(crate) fn has_dll_tls(&self) -> bool {
        self.guest_dlls.values().any(|dll| dll.tls.is_some())
    }

    pub(crate) fn guest_dll_base(&self, path: &str) -> Option<u64> {
        let key = path.replace('/', "\\");
        let key = file_names::drive_path(&key);
        let qualified = key.contains('\\') || key.contains(':');
        let name = normalize_module_name(path);
        self.guest_dlls.iter().find_map(|(&base, dll)| {
            (if qualified {
                file_names::drive_path(&dll.path).eq_ignore_ascii_case(key)
            } else {
                dll.name == name
            })
            .then_some(base)
        })
    }

    pub(crate) fn guest_dll_path(&self, base: u64) -> Option<&str> {
        self.guest_dlls.get(&base).map(|dll| dll.path.as_str())
    }

    pub(crate) fn retain_guest_dll(&mut self, path: &str) -> Option<u64> {
        let base = self.guest_dll_base(path)?;
        let dll = self.guest_dlls.get_mut(&base)?;
        dll.references = dll.references.checked_add(1)?;
        Some(base)
    }

    pub(crate) fn is_guest_dll_address(&self, addr: u64) -> bool {
        self.guest_dlls
            .range(..=addr)
            .next_back()
            .is_some_and(|(&base, dll)| addr - base < dll.span)
    }

    /// Look for imports beside this DLL without changing the process search path.
    pub(crate) fn load_guest_dll_in_directory(
        &mut self,
        path: &str,
        raw: Vec<u8>,
    ) -> Result<u64, PeLoadError> {
        self.load_dll(path, raw, Some(&mut Vec::new()))
    }

    /// Loads file-layout bytes into guest memory. All entry points execute through the emulator.
    pub(crate) fn load_guest_dll(&mut self, path: &str, raw: Vec<u8>) -> Result<u64, PeLoadError> {
        self.load_dll(path, raw, None)
    }

    fn load_dll(
        &mut self,
        path: &str,
        raw: Vec<u8>,
        chain: Option<&mut Vec<String>>,
    ) -> Result<u64, PeLoadError> {
        if let Some(base) = self.retain_guest_dll(path) {
            return Ok(base);
        }
        let name = normalize_module_name(path);
        if name.is_empty()
            || self.export_indexes.get_by_name(&name).is_some()
            || self.guest_dlls.values().any(|dll| dll.name == name)
        {
            return Err(PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                "conflicting DLL name",
            ));
        }
        let pe = PE::parse(&raw).map_err(|error| {
            PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                format!("invalid guest DLL '{path}': {error}"),
            )
        })?;
        // Validate the parent before allowing any imported DLL to run.
        let layout = self.guest_image_layout(&pe, &raw)?;
        let mut dependencies = Vec::new();
        let imports = match chain {
            Some(chain) if !layout.portable => {
                self.load_neighbors(path, pe.libraries, chain, &mut dependencies)
            }
            _ => Ok(()),
        };
        let load = imports.and_then(|()| self.attach_guest_dll(path, name, raw, layout));
        match load {
            Ok(base) => {
                if let Some(dll) = self.guest_dlls.get_mut(&base) {
                    dll.dependencies = dependencies;
                }
            }
            Err(_) if !self.api_stopped() && !self.process_terminated => {
                self.release_dependencies(dependencies)
            }
            Err(_) => {}
        }
        load
    }

    fn load_neighbors(
        &mut self,
        path: &str,
        libraries: Vec<&str>,
        chain: &mut Vec<String>,
        dependencies: &mut Vec<u64>,
    ) -> Result<(), PeLoadError> {
        const MAX_IMPORT_DEPTH: usize = 32;
        let (dir, name) = path
            .rsplit_once('\\')
            .ok_or_else(|| PeLoadError::new(ERROR_INVALID_PARAMETER, "missing DLL directory"))?;
        if chain.len() >= MAX_IMPORT_DEPTH
            || chain.iter().any(|entry| entry.eq_ignore_ascii_case(name))
        {
            return Err(PeLoadError::new(
                ERROR_NOT_SUPPORTED,
                "cyclic or deep DLL dependency",
            ));
        }
        chain.push(name.to_owned());
        let load = (|| {
            for library in libraries {
                if library.contains(['\\', '/', ':']) || modules::is_api_set_contract(library) {
                    continue;
                }
                if let Some(base) = self.retain_guest_dll(library) {
                    dependencies.push(base);
                    continue;
                }
                if self.export_indexes.get_by_name(library).is_some() {
                    continue;
                }
                let candidate = format!(r"{dir}\{library}");
                match guest_files::read_image_file(
                    self,
                    &candidate,
                    FILE_SHARE_READ | FILE_SHARE_DELETE,
                ) {
                    GuestFileRead::File(bytes) => {
                        let base = self.load_dll(&candidate, bytes, Some(chain))?;
                        dependencies.push(base);
                    }
                    GuestFileRead::NotIntercepted => {}
                    GuestFileRead::Failed(status) => {
                        return Err(PeLoadError::new(
                            guest_files::win32_error(status),
                            "DLL dependency read failed",
                        ));
                    }
                    GuestFileRead::Stopped => {
                        return Err(PeLoadError::new(
                            ERROR_DLL_INIT_FAILED,
                            "guest stopped while reading dependency",
                        ));
                    }
                }
            }
            Ok(())
        })();
        chain.pop();
        load
    }

    fn release_dependencies(&mut self, dependencies: Vec<u64>) {
        for base in dependencies.into_iter().rev() {
            if self.release_guest_dll(base).is_none() {
                break;
            }
        }
    }

    fn attach_guest_dll(
        &mut self,
        path: &str,
        name: String,
        raw: Vec<u8>,
        layout: GuestImageLayout,
    ) -> Result<u64, PeLoadError> {
        let GuestImageLayout {
            span,
            entry_rva,
            header_offset,
            portable,
            tls,
        } = layout;
        let base = self.map_guest_pe(&format!("{name}.dll"), raw, portable)?;
        let entry = if entry_rva == 0 { 0 } else { base + entry_rva };
        if entry != 0 && !self.maps.can_access_range(entry, 1, Permission::EXECUTE) {
            self.maps.unmap_range(base, span);
            self.export_indexes.remove(&name);
            return Err(PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                "guest DLL entry point is not executable",
            ));
        }
        let ldr = if !self.maps.exists_mapname("peb") {
            Ok(0)
        } else if self.cfg.arch.is_64bits() {
            peb64::link_dynamic_entry(base, header_offset, path, self)
        } else {
            peb32::link_dynamic_entry(base, entry as u32, path, self)
        }
        .map_err(|error| {
            self.maps.unmap_range(base, span);
            self.export_indexes.remove(&name);
            PeLoadError::new(
                ERROR_DLL_INIT_FAILED,
                format!("cannot link {path}: {error}"),
            )
        })?;
        self.guest_dlls.insert(
            base,
            GuestDll {
                path: path.replace('/', "\\"),
                name,
                span,
                entry,
                ldr,
                references: 1,
                dependencies: Vec::new(),
                initializing: true,
                tls,
            },
        );
        if let Err(error) = self.initialize_module_tls(base) {
            self.remove_guest_dll(base);
            return Err(error);
        }
        if !self.notify_module_tls(base, DLL_PROCESS_ATTACH) {
            return Err(PeLoadError::new(
                ERROR_DLL_INIT_FAILED,
                "guest stopped in TLS callback",
            ));
        }
        if entry != 0 {
            match invoke_callback(
                self,
                path,
                "DllMain",
                entry,
                [base, DLL_PROCESS_ATTACH as u64, 0],
            ) {
                Some(value) if value as u32 == 0 => {
                    if invoke_callback(
                        self,
                        path,
                        "DllMain",
                        entry,
                        [base, DLL_PROCESS_DETACH as u64, 0],
                    )
                    .is_some()
                        && self.notify_module_tls(base, DLL_PROCESS_DETACH)
                    {
                        self.remove_guest_dll(base);
                    }
                    return Err(PeLoadError::new(
                        ERROR_DLL_INIT_FAILED,
                        "DllMain rejected process attach",
                    ));
                }
                None => {
                    return Err(PeLoadError::new(
                        ERROR_DLL_INIT_FAILED,
                        "guest stopped in DllMain",
                    ));
                }
                _ => {}
            }
        }
        if let Some(dll) = self.guest_dlls.get_mut(&base) {
            dll.initializing = false;
        }
        self.library_loaded = true;
        Ok(base)
    }

    fn guest_image_layout(&self, pe: &PE<'_>, raw: &[u8]) -> Result<GuestImageLayout, PeLoadError> {
        let machine = match self.cfg.arch {
            Arch::X86 => IMAGE_FILE_MACHINE_I386,
            Arch::X86_64 => IMAGE_FILE_MACHINE_AMD64,
            Arch::Aarch64 => IMAGE_FILE_MACHINE_ARM64,
        };
        let portable =
            !pe.is_64 && (!pe.is_lib || self.cfg.arch.is_64bits()) && clr::portable_module(raw);
        let native = pe.is_lib
            && pe.header.coff_header.machine == machine
            && pe.is_64 == self.cfg.arch.is_64bits();
        if !self.os.is_windows() || !(native || portable) {
            return Err(PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                "DLL does not match the guest architecture",
            ));
        }
        let opt = pe
            .header
            .optional_header
            .ok_or_else(|| PeLoadError::new(ERROR_BAD_EXE_FORMAT, "missing DLL optional header"))?;
        let alignment = opt.windows_fields.section_alignment;
        let declared = u64::from(opt.windows_fields.size_of_image);
        let span = if alignment.is_power_of_two() && u64::from(alignment) < PAGE_SIZE {
            declared.next_multiple_of(PAGE_SIZE)
        } else {
            declared
        };
        if aligned_size(opt.windows_fields.size_of_headers, alignment) > span
            || pe.sections.iter().any(|section| {
                let size = if section.virtual_size == 0 {
                    section.size_of_raw_data
                } else {
                    section.virtual_size
                };
                u64::from(section.virtual_address) + aligned_size(size, alignment) > span
            })
        {
            return Err(PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                "section exceeds declared DLL image size",
            ));
        }
        if span == 0 || span > self.maps.max_alloc_size || pe.entry as u64 >= span {
            return Err(PeLoadError::new(
                ERROR_BAD_EXE_FORMAT,
                "invalid guest DLL image or entry point",
            ));
        }
        Ok(GuestImageLayout {
            span,
            entry_rva: if portable { 0 } else { pe.entry as u64 },
            portable,
            header_offset: pe.header.dos_header.pe_pointer,
            tls: DllTls::parse(pe, span)?,
        })
    }

    pub(crate) fn release_guest_dll(&mut self, base: u64) -> Option<bool> {
        let dll = self.guest_dlls.get_mut(&base)?;
        if dll.references > 1 {
            dll.references -= 1;
            return Some(true);
        }
        if dll.initializing {
            return Some(false);
        }
        dll.initializing = true;
        let entry = dll.entry;
        if entry != 0
            && invoke_callback(
                self,
                "loader",
                "DllMain",
                entry,
                [base, DLL_PROCESS_DETACH as u64, 0],
            )
            .is_none()
        {
            return Some(false);
        }
        if !self.notify_module_tls(base, DLL_PROCESS_DETACH) {
            return Some(false);
        }
        self.remove_guest_dll(base);
        Some(true)
    }

    fn remove_guest_dll(&mut self, base: u64) {
        if let Some(dll) = self.guest_dlls.remove(&base) {
            if let Some(tls) = dll.tls {
                self.release_module_tls(tls);
            }
            if dll.ldr != 0 {
                unlink_dynamic_entry(self, dll.ldr);
            }
            self.maps.unmap_range(base, dll.span);
            self.export_indexes.remove(&dll.name);
            self.export_indexes.invalidate_bindings();
            self.release_dependencies(dll.dependencies);
            self.library_loaded = true;
        }
    }
}
