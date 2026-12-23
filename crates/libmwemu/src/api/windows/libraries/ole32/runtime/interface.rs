//! Guest COM vtables point at typed method hooks in a read-only code map.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::memory::pointer_size;
use crate::winapi::policy;
use crate::winapi::signatures::Layout;

pub(super) const IID_IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];

pub(super) struct Method {
    name: &'static str,
    words: usize,
    body: fn(&mut Emu, WindowsAbi) -> ApiResult,
}

impl Method {
    pub(super) const fn new(
        name: &'static str,
        words: usize,
        body: fn(&mut Emu, WindowsAbi) -> ApiResult,
    ) -> Self {
        Self { name, words, body }
    }
}

pub(super) struct Interface {
    map_name: &'static str,
    methods: &'static [Method],
}

impl Interface {
    pub(super) const fn new(map_name: &'static str, methods: &'static [Method]) -> Self {
        Self { map_name, methods }
    }

    fn first_method(&self, base: u64, width: u64) -> u64 {
        base + (1 + self.methods.len() as u64) * width
    }

    // The first word is a complete singleton object. Other instances share its vtable.
    pub(super) fn instance(&self, emu: &mut Emu) -> Option<u64> {
        if let Some(map) = emu.maps.get_map_by_name(self.map_name) {
            return Some(map.get_base());
        }
        let width = pointer_size(emu);
        let base = emu
            .maps
            .map_lib(self.map_name, PAGE_SIZE, Permission::READ_WRITE);
        if base == 0 {
            return None;
        }
        let map = emu.maps.get_map_by_name_mut(self.map_name)?;
        let table = base + width;
        map.write_bytes(base, &table.to_le_bytes()[..width as usize]);
        for slot in 0..self.methods.len() as u64 {
            let address = self.first_method(base, width) + slot * width;
            map.write_bytes(
                table + slot * width,
                &address.to_le_bytes()[..width as usize],
            );
        }
        map.set_permission(Permission::READ_EXECUTE);
        Some(base)
    }

    pub(super) fn invoke(&self, emu: &mut Emu, address: u64, valid: fn(&Emu, u64, u64) -> bool) {
        let width = pointer_size(emu);
        let Some(base) = emu
            .maps
            .get_map_by_name(self.map_name)
            .map(|map| map.get_base())
        else {
            return;
        };
        let method = address
            .checked_sub(self.first_method(base, width))
            .filter(|offset| offset.is_multiple_of(width))
            .and_then(|offset| self.methods.get((offset / width) as usize));
        let Some(method) = method else {
            policy::unsupported(emu, "ole32", self.map_name, address);
            return;
        };
        if let Some(entry) = &mut emu.api_policy.entry {
            method.name.clone_into(&mut entry.name);
        }
        Layout::stdcall(method.words).invoke(emu, |emu, call| {
            let this = call.arg(emu, 0)?;
            if !valid(emu, base, this) {
                return Ok(ApiExit::bad_address(emu));
            }
            log_api!(emu, "this={this:#x}");
            (method.body)(emu, call)
        });
    }
}
