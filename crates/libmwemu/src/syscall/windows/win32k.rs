use crate::api::abi::windows::WindowsAbi;
use crate::api::windows::policy;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{Allocation, MemoryKind, PAGE_SIZE, PageState};
use crate::syscall::windows;
use crate::winapi::common::memory::{read_pointer, writable_pointer, write_pointer};
use crate::winapi::environment_store::Encoding;
use crate::winapi::libraries::{gdi32, user32};
use crate::winapi::policy::api_try;
use crate::windows::constants::errors::{
    ERROR_INVALID_PARAMETER, STATUS_ACCESS_VIOLATION, STATUS_NO_MEMORY,
};
use crate::windows::constants::memory::PAGE_READONLY;
use crate::windows::structures::{
    Peb, Peb64, Structure, TEB, TEB64, UnicodeString, UnicodeString64,
};

const GUI_SERVICE_TABLE: u64 = 1;
const SERVICE_TABLE_SHIFT: u32 = 12;
const THREADSTATE_GETTHREADINFO: u32 = 14;

// The x64 shared section holds one entry per 16-bit GDI object index and a metadata page.
const GDI_ENTRY_SIZE: u64 = 24;
const GDI_ENTRY_COUNT: u64 = 1 << u16::BITS;
const GDI_METADATA: u64 = GDI_ENTRY_SIZE * GDI_ENTRY_COUNT;
const GDI_TABLE_SIZE: u64 = GDI_METADATA + PAGE_SIZE;
const GDI_STOCK_OBJECTS_OFFSET: u64 = GDI_METADATA + 0xb0;
const GDI_ENTRY_UNIQUE_OFFSET: u64 = 12;
const GDI_ENTRY_TYPE_OFFSET: u64 = 14;
const GDI_BASE_TYPE_MASK: u8 = 0x1f;

pub(super) fn is_gui_service(number: u64) -> bool {
    (number & u16::MAX as u64) >> SERVICE_TABLE_SHIFT == GUI_SERVICE_TABLE
}

pub(super) fn gateway(emu: &mut Emu, number: u64, call: WindowsAbi) {
    // A new module index is registered when the guest loader maps or replaces win32u.
    let name = emu
        .export_indexes
        .get_by_name("win32u")
        .and_then(|module| {
            module
                .service_names
                .get_or_init(|| windows::index_module_services(emu, "win32u"))
                .get(&number)
        })
        .cloned()
        .unwrap_or_else(|| format!("syscall {number:#x}"));
    windows::dispatch(emu, "win32u", number, &name, |emu| match name.as_str() {
        "NtGdiInit2" => init_gdi(emu, call),
        "NtUserGetThreadState" => get_thread_state(emu, call),
        "NtUserRegisterWindowMessage" => register_window_message(emu, call),
        _ => policy::unsupported_with_abi(emu, "win32u", &name, emu.pc(), call),
    });
}

fn init_gdi(emu: &mut Emu, call: WindowsAbi) {
    let Some(teb) = emu.windows_teb() else {
        return call.set_return(emu, 0);
    };
    let is64 = emu.cfg.arch.is_64bits();
    let (peb_offset, table_offset) = if is64 {
        (
            TEB64::PROCESS_ENVIRONMENT_BLOCK_OFFSET,
            Peb64::GDI_SHARED_HANDLE_TABLE_OFFSET,
        )
    } else {
        (
            TEB::PROCESS_ENVIRONMENT_BLOCK_OFFSET,
            Peb::GDI_SHARED_HANDLE_TABLE_OFFSET,
        )
    };
    let Some(peb) = read_pointer(emu, teb + peb_offset) else {
        return call.set_return(emu, 0);
    };
    let Some(field) = peb
        .checked_add(table_offset)
        .filter(|&p| writable_pointer(emu, p))
    else {
        return call.set_return(emu, 0);
    };
    let base = if let Some(table) = emu.maps.get_map_by_name("gdi_shared_handles") {
        table.get_base()
    } else {
        let Some(base) = emu.maps.alloc(GDI_TABLE_SIZE) else {
            return call.set_return(emu, 0);
        };
        let stocks = gdi32::stock_objects(emu);
        let Ok(table) =
            emu.maps
                .create_map("gdi_shared_handles", base, GDI_TABLE_SIZE, Permission::READ)
        else {
            return call.set_return(emu, 0);
        };
        for (index, handle) in stocks {
            table.force_write_bytes(
                base + GDI_STOCK_OBJECTS_OFFSET + index * 8,
                &handle.to_le_bytes(),
            );
            let entry = base + (handle as u16) as u64 * GDI_ENTRY_SIZE;
            let unique = (handle >> u16::BITS) as u16;
            table.force_write_bytes(entry + GDI_ENTRY_UNIQUE_OFFSET, &unique.to_le_bytes());
            table.force_write_bytes(
                entry + GDI_ENTRY_TYPE_OFFSET,
                &[(unique as u8) & GDI_BASE_TYPE_MASK],
            );
        }
        let mut allocation = Allocation::new(
            base,
            GDI_TABLE_SIZE,
            PAGE_READONLY,
            MemoryKind::Mapped,
            PageState::committed(PAGE_READONLY, Permission::READ),
        );
        allocation.maximum_permission = Some(Permission::READ);
        emu.maps.register_allocation(allocation);
        base
    };
    // WoW64 GDI reads the same native handle table via the paired 64-bit PEB.
    if !is64
        && let Some(native) = emu.maps.get_map_by_name("wow64_peb")
        && !emu.maps.write_qword(
            native.get_base() + Peb64::GDI_SHARED_HANDLE_TABLE_OFFSET,
            base,
        )
    {
        return call.set_return(emu, 0);
    }
    if !write_pointer(emu, field, base) {
        return call.set_return(emu, 0);
    }
    if emu.gdi_cookie == 0 {
        emu.gdi_cookie = emu.random_u64().max(1);
    }
    call.set_return(emu, emu.gdi_cookie);
}

fn get_thread_state(emu: &mut Emu, call: WindowsAbi) {
    let query = api_try!(emu, call.arg_u32(emu, 0));
    if query != THREADSTATE_GETTHREADINFO {
        return policy::unsupported_with_abi(emu, "win32u", "NtUserGetThreadState", emu.pc(), call);
    }
    let Some(teb) = emu.windows_teb() else {
        return call.set_return(emu, 0);
    };
    let offset = if emu.cfg.arch.is_64bits() {
        TEB64::WIN32_THREAD_INFO_OFFSET
    } else {
        TEB::WIN32_THREAD_INFO_OFFSET
    };
    let Some(info) = teb.checked_add(offset) else {
        return call.set_return(emu, 0);
    };
    let Some(current) = read_pointer(emu, info) else {
        return call.set_return(emu, 0);
    };
    // Win32ThreadInfo is an opaque token. Guest code must not dereference it.
    let ready = current != 0 || write_pointer(emu, info, !teb);
    call.set_return(emu, ready as u64);
}

fn register_window_message(emu: &mut Emu, call: WindowsAbi) {
    let descriptor = api_try!(emu, call.arg(emu, 0));
    let name = if emu.cfg.arch.is_64bits() {
        UnicodeString64::load(descriptor, &emu.maps)
            .ok()
            .map(|name| (name.length, name.maximum_length, name.buffer))
    } else {
        UnicodeString::load(descriptor, &emu.maps)
            .ok()
            .map(|name| (name.length, name.maximum_length, name.buffer as u64))
    };
    // Win32k validates the descriptor, then interns the NUL-terminated name.
    let text = name.and_then(|(length, maximum_length, buffer)| {
        if descriptor != 0 && length.is_multiple_of(2) && length <= maximum_length && buffer != 0 {
            Encoding::Wide.read(emu, buffer).ok()
        } else {
            None
        }
    });
    let result = match text {
        Some(name) => user32::registered_message(emu, &name),
        None => {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
    };
    call.set_return(emu, result);
}

const USER_SERVER_INFO_MAP: &str = "win32_user_server_info";
const USERCONNECT_SHARED_INFO: u64 = 8;
pub(super) const USERCONNECT_SIZE: u64 = 0x248;
pub(super) fn write_user_connect(emu: &mut Emu, data: u64) -> Result<(), u64> {
    let server = match emu.maps.get_map_by_name(USER_SERVER_INFO_MAP) {
        Some(server) => server.get_base(),
        None => {
            let address = emu
                .maps
                .map(USER_SERVER_INFO_MAP, PAGE_SIZE, Permission::READ);
            if address == 0 {
                return Err(STATUS_NO_MEMORY);
            }
            address
        }
    };
    let mut info = [0; USERCONNECT_SIZE as usize - USERCONNECT_SHARED_INFO as usize];
    info[..size_of::<u64>()].copy_from_slice(&server.to_le_bytes());
    if !emu.maps.write_bytes(data + USERCONNECT_SHARED_INFO, &info) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    Ok(())
}
