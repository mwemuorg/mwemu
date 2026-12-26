//! Bridge: implement mwemu-pe's `PeLoader` for `Emu`, so the generic PE loader
//! patches *this* emulator's memory and resolves imports through *our* winapi.
//! Arch (32/64) is picked from `cfg`.

use rs_header::pe::PeLoader;

use crate::emu::Emu;
use crate::winapi::common::modules;
use crate::winapi::export_index::{IndexedExport, normalize_export_name};
use crate::winapi::{winapi32, winapi64};

impl PeLoader for Emu {
    fn is_mapped(&self, addr: u64) -> bool {
        self.maps.is_mapped(addr)
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> bool {
        self.maps.write_bytes(addr, data)
    }

    fn write_dword(&mut self, addr: u64, val: u32) -> bool {
        match self.maps.get_mem_by_addr_mut(addr) {
            Some(mem) => {
                mem.force_write_dword(addr, val);
                true
            }
            None => false,
        }
    }

    fn write_qword(&mut self, addr: u64, val: u64) -> bool {
        match self.maps.get_mem_by_addr_mut(addr) {
            Some(mem) => {
                mem.force_write_qword(addr, val);
                true
            }
            None => false,
        }
    }

    fn load_library(&mut self, libname: &str) -> u64 {
        if self.cfg.arch.is_64bits() {
            winapi64::kernel32::load_library(self, libname)
        } else {
            winapi32::kernel32::load_library(self, libname)
        }
    }

    fn resolve_api_name(&mut self, name: &str) -> u64 {
        if self.cfg.arch.is_64bits() {
            winapi64::kernel32::resolve_api_name(self, name)
        } else {
            winapi32::kernel32::resolve_api_name(self, name)
        }
    }

    fn resolve_api_name_in_module(&mut self, module: &str, name: &str) -> u64 {
        let resolve = if self.cfg.arch.is_64bits() {
            winapi64::kernel32::resolve_api_name_in_module
        } else {
            winapi32::kernel32::resolve_api_name_in_module
        };
        let address = resolve(self, module, name);
        if address != 0 {
            return address;
        }
        // A forwarder may be the first reference to an API-set host in this process.
        let Some(IndexedExport::Forwarder { value }) = self
            .export_indexes
            .get_by_name(module)
            .and_then(|index| index.resolve_name(&normalize_export_name(name)))
        else {
            return 0;
        };
        let Some((contract, _)) = value.split_once('.') else {
            return 0;
        };
        if !modules::is_api_set_contract(contract) {
            return 0;
        }
        let host = modules::api_set_hosts(contract)[0];
        if self.export_indexes.get_by_name(host).is_some() || self.link_library(host) == 0 {
            return 0;
        }
        resolve(self, module, name)
    }

    fn resolve_api_ordinal_in_module(&mut self, module: &str, ordinal: u16) -> u64 {
        // Module-scoped ordinal resolution goes through the export registry
        // that `Emu::load_pe64` / `load_pe32` populate for every mapped
        // image. The result is rebased to the guest address; zero is the
        // signal that the ordinal was not exported (or the module is
        // missing), which the binder treats as "leave the slot untouched".
        self.export_indexes
            .resolve_ordinal_in_module(module, ordinal as u32)
    }

    fn search_api_name(&mut self, name: &str) -> (u64, String, String) {
        if self.cfg.arch.is_64bits() {
            winapi64::kernel32::search_api_name(self, name)
        } else {
            winapi32::kernel32::search_api_name(self, name)
        }
    }
}
