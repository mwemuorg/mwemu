pub mod kernel32;
pub(crate) mod libgcc;
pub(crate) mod ntdll;

use crate::emu::Emu;
use crate::winapi::libraries;

pub fn gateway_by_import(emu: &mut Emu, dll: &str, api: &str, address: u32) {
    libraries::gateway_by_import(emu, dll, api, address as u64);
}

pub fn gateway(address: u32, name: &str, emu: &mut Emu) {
    libraries::gateway_by_address(address as u64, name, emu);
}
