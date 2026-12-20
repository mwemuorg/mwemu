pub mod kernel32;
pub(crate) mod msvcrt;
pub(crate) mod ntdll;
pub mod stolen_prologue;

use crate::emu::Emu;
use crate::winapi::libraries;

pub fn gateway_by_import(emu: &mut Emu, dll: &str, api: &str, address: u64) {
    libraries::gateway_by_import(emu, dll, api, address);
}

pub fn gateway(address: u64, name: &str, emu: &mut Emu) {
    libraries::gateway_by_address(address, name, emu);
}
