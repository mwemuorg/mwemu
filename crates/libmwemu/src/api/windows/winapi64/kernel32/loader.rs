use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::api::windows::common::modules;
use crate::emu;
use crate::emu::loaders::pe_stub_exports::get_stub_exports;
use crate::windows::peb::peb64;
use goblin::pe::header::DOS_MAGIC;

pub fn is_library_loaded(emu: &mut emu::Emu, libname: &str) -> bool {
    let Some(dll) = modules::normalize_library_name(libname, false) else {
        return false;
    };
    peb64::get_module_base(&dll, emu).is_some()
}

pub fn load_library(emu: &mut emu::Emu, libname: &str) -> u64 {
    let call = WinApi(Stdcall);
    let Some(mut dll) = modules::normalize_library_name(libname, false) else {
        emu.set_last_error(0);
        call.set_return(emu, 0);
        return 0;
    };

    // API set names are virtual contracts: loading one loads (and returns)
    // the contract's host DLL, like the Windows loader.
    if modules::is_api_set_contract(&dll) {
        dll = modules::api_set_hosts(&dll)[0].to_string();
    }

    // Check if this DLL is already linked with a valid PE header.
    // During SSDT emulation, LdrInitializeThunk may have mapped placeholder
    // regions (from NtMapViewOfSection) that have no actual PE content.
    // We detect this by checking for the MZ magic at the reported base.
    let already_linked_base = peb64::get_module_base(&dll, emu).and_then(|base| {
        let mz = emu.maps.read_word(base).unwrap_or(0);
        if mz == DOS_MAGIC {
            Some(base) // valid PE: keep it
        } else {
            log::trace!(
                "load_library={} found in LDR at 0x{:x} but has no valid PE, reloading",
                dll,
                base
            );
            None // invalid PE: force reload from file
        }
    });

    match already_linked_base {
        Some(base) => base,
        None => {
            // Guard against re-entrant loading (circular imports): if the .pe map was
            // already created by an in-progress load_pe64 call further up the stack,
            // skip loading and register the existing map as the LDR entry.
            let pe_map_name = format!("{}.pe", dll.trim_end_matches(".dll"));
            if let Some(existing) = emu.maps.get_map_by_name(&pe_map_name) {
                let base = existing.get_base();
                log::trace!(
                    "dll {} already mapped (load in progress), skipping reload",
                    dll
                );
                return base;
            }

            if let Some(path) = emu.ensure_maps_dll(&dll) {
                let image = match emu.load_pe64(&path.to_string_lossy(), false, 0) {
                    Ok(image) => image,
                    Err(error) => {
                        log::error!("cannot load library {dll}: {error}");
                        return 0;
                    }
                };
                peb64::dynamic_link_module(image.base, image.header_offset, &dll, emu);
                emu.library_loaded = true; // Signal to GDB that library list changed
                image.base
            } else if let Some(exports) = get_stub_exports(&dll, emu.cfg.arch) {
                let base = emu.create_stub_pe64(&dll, &exports);
                if base != 0 {
                    peb64::dynamic_link_module(base, 0, &dll, emu);
                    emu.library_loaded = true;
                }
                base
            } else {
                log::trace!("dll {dll} not found.");
                0
            }
        }
    }
}

pub fn get_library_handle(emu: &mut emu::Emu, libname: &str) -> u64 {
    let call = WinApi(Stdcall);
    let Some(dll) = modules::normalize_library_name(libname, false) else {
        call.set_return(emu, 0);
        return 0;
    };

    peb64::get_module_base(&dll, emu).unwrap_or(0)
}
