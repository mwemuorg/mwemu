use std::mem::replace;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_array;
use crate::winapi::common::resources::{numeric_payload, resource_payload};
use crate::winapi::common::{process, strings};
use crate::winapi::window_table::MenuItem;
use crate::windows::constants::controls::{
    MF_BYPOSITION, MF_DISABLED, MF_ENABLED, MF_GRAYED, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE,
    SC_RESTORE, SC_SIZE, UOI_TIMERPROC_EXCEPTION_SUPPRESSION, WS_SYSMENU,
};
use crate::windows::constants::errors::*;

const WINDOW_STATION: u64 = 0x0001_0002;
const UOI_FLAGS: u32 = 1;
const UOI_NAME: u32 = 2;
const UOI_TYPE: u32 = 3;
const WSF_VISIBLE: u32 = 1;
pub(super) const IMAGE_BITMAP: u32 = 0;
pub(super) const IMAGE_ICON: u32 = 1;
pub(super) const IMAGE_CURSOR: u32 = 2;
const LR_SHARED: u32 = 0x8000;
const LR_DEFAULTSIZE: u32 = 0x0040;
const RT_GROUP_CURSOR: u32 = 12;
const RT_GROUP_ICON: u32 = 14;
const RT_ICON: u32 = 3;
const RT_MENU: u32 = 4;
const RT_CURSOR: u32 = 1;

fn allocate(emu: &mut Emu, kind: String, shared: bool) -> u64 {
    let state = &mut emu.guest_windows.user;
    if shared
        && let Some((&handle, _)) = state
            .objects
            .iter()
            .find(|(_, stored)| stored.1 && stored.0 == kind)
    {
        return handle;
    }
    if let Some(handle) = state.allocate() {
        state.objects.insert(handle, (kind, shared));
        handle
    } else {
        emu.set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        0
    }
}

pub(crate) fn set_system_object(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [object, index, info, size] = call.args(emu)?;
    log_api!(
        emu,
        "user_object={object:#x} index={index} info={info:#x} size={size}"
    );
    if index as u32 != UOI_TIMERPROC_EXCEPTION_SUPPRESSION {
        return Ok(ApiExit::Unsupported);
    }
    if !process::query_current_process(emu, object) || size as u32 != size_of::<u32>() as u32 {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    // TimerProc already propagates callback failures. Suppressing guest
    // exceptions would need a handler around the callback itself.
    Ok(match emu.maps.read_dword(info) {
        Some(0) => ApiExit::Return(1),
        Some(_) => ApiExit::Unsupported,
        None => ApiExit::bad_address(emu),
    })
}

pub(crate) fn system_object(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [object, index, output, capacity, needed] = call.args(emu)?;
    let index = index as u32;
    let capacity = capacity as u32;
    log_api!(
        emu,
        "user_object={object:#x} index={index} output={output:#x} capacity={capacity} needed={needed:#x}"
    );
    let kind = if object == WINDOW_STATION {
        Some(("WindowStation", "WinSta0"))
    } else {
        emu.guest_windows
            .user
            .objects
            .get(&object)
            .filter(|(name, _)| name == "desktop")
            .map(|_| ("Desktop", "Default"))
    };
    let result = (|| {
        let (kind, name) = kind.ok_or(ERROR_INVALID_HANDLE)?;
        let data = match index {
            UOI_FLAGS => [
                0u32,
                0,
                if object == WINDOW_STATION {
                    WSF_VISIBLE
                } else {
                    0
                },
            ]
            .map(u32::to_le_bytes)
            .as_flattened()
            .to_vec(),
            UOI_NAME | UOI_TYPE => strings::encode_text(
                &format!("{}\0", if index == UOI_TYPE { kind } else { name }),
                wide,
            ),
            _ => return Err(ERROR_INVALID_PARAMETER),
        };
        if needed != 0 && !emu.maps.write_dword(needed, data.len() as u32) {
            return Err(ERROR_NOACCESS);
        }
        if output == 0 || (capacity as usize) < data.len() {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if !emu.maps.validate_write_range(output, data.len() as u64)
            || !emu.maps.write_bytes(output, &data)
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    if let Err(e) = result {
        emu.set_last_error(e);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}

pub(crate) fn close_object(emu: &mut Emu, call: WindowsAbi, prefix: &str) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let entry = emu.guest_windows.user.objects.get(&handle);
    let valid = entry.is_some_and(|(k, _)| {
        k == prefix || k.strip_prefix(prefix).is_some_and(|s| s.starts_with(':'))
    });
    let owned = entry.is_some_and(|(_, shared)| !*shared);
    if valid && owned {
        emu.guest_windows.user.objects.remove(&handle);
    } else if !valid {
        emu.set_last_error(ERROR_INVALID_HANDLE);
    }
    log_api!(emu, "handle={handle:#x} owned={owned} valid={valid}");
    Ok(ApiExit::Return(valid.into()))
}

fn stock_image(image_type: u32, id: u64) -> bool {
    match image_type {
        IMAGE_ICON => matches!(id, 32512..=32518),
        IMAGE_CURSOR => matches!(id,32512..=32516|32640..=32646|32648..=32651|32671|32672),
        _ => false,
    }
}

fn first_group_image(emu: &Emu, address: u64, size: u32, kind: u32) -> Option<u16> {
    // GRPICONDIR and GRPCURSORDIR both end their first entry with the image ID.
    const HEADER: usize = 3 * size_of::<u16>();
    const ENTRY: usize = 14;
    const IMAGE_ID: usize = HEADER + ENTRY - size_of::<u16>();
    if (size as usize) < HEADER + ENTRY {
        return None;
    }
    let bytes = read_array::<{ HEADER + ENTRY }>(emu, address)?;
    let word = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let expected = if kind == IMAGE_ICON { 1 } else { 2 };
    (word(0) == 0 && word(2) == expected && word(4) != 0).then(|| word(IMAGE_ID))
}

pub(crate) fn load_image(
    emu: &mut Emu,
    call: WindowsAbi,
    image_type: Option<u32>,
    wide: bool,
) -> ApiResult {
    let [module, name] = call.args(emu)?;

    let (kind, width, height, flags) = if let Some(kind) = image_type {
        (kind, 0, 0, LR_SHARED)
    } else {
        (
            call.arg_u32(emu, 2)?,
            call.arg_i32(emu, 3)?,
            call.arg_i32(emu, 4)?,
            call.arg_u32(emu, 5)?,
        )
    };
    log_api!(
        emu,
        "instance={module:#x} resource={name:#x} image_type={kind} width={width} height={height} flags={flags:#x}"
    );
    if kind == IMAGE_BITMAP || flags & !(LR_SHARED | LR_DEFAULTSIZE) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let class = match kind {
        IMAGE_ICON => "icon",
        IMAGE_CURSOR => "cursor",
        _ => "",
    };
    let resource = if module == 0 {
        stock_image(kind, name).then_some(name)
    } else if matches!(kind, IMAGE_ICON | IMAGE_CURSOR) {
        let group = if kind == IMAGE_ICON {
            RT_GROUP_ICON
        } else {
            RT_GROUP_CURSOR
        };
        let payload = if kind == IMAGE_ICON {
            RT_ICON
        } else {
            RT_CURSOR
        };
        resource_payload(emu, module, group, name, wide)
            .ok()
            .and_then(|(address, size)| {
                let id = first_group_image(emu, address, size, kind)?;
                let (_, length) = numeric_payload(emu, module, payload, id.into()).ok()?;
                (length > 0).then_some(address)
            })
    } else {
        None
    };
    let result = if let Some(resource) = resource {
        allocate(
            emu,
            format!("{class}:{module:x}:{resource}:{width}:{height}"),
            flags & LR_SHARED != 0,
        )
    } else {
        emu.set_last_error(ERROR_RESOURCE_NAME_NOT_FOUND);
        0
    };
    Ok(ApiExit::Return(result))
}

fn valid_menu_header(emu: &Emu, address: u64, size: u32) -> bool {
    const HEADER_SIZE: usize = 2 * size_of::<u16>();
    const STANDARD_ITEM: usize = 3 * size_of::<u16>(); // flags, command, empty label
    const EXTENDED_ITEM: usize = 3 * size_of::<u32>() + 2 * size_of::<u16>();
    if (size as usize) < HEADER_SIZE {
        return false;
    }
    let Some([version_lo, version_hi, offset_lo, offset_hi]) =
        read_array::<HEADER_SIZE>(emu, address)
    else {
        return false;
    };
    let offset = u16::from_le_bytes([offset_lo, offset_hi]) as usize;
    let minimum = match u16::from_le_bytes([version_lo, version_hi]) {
        0 if offset.is_multiple_of(size_of::<u16>()) => STANDARD_ITEM,
        // MENUEX starts with a DWORD help ID and aligns each item on a DWORD.
        1 if offset >= size_of::<u32>() && offset.is_multiple_of(size_of::<u32>()) => EXTENDED_ITEM,
        _ => return false,
    };
    HEADER_SIZE + offset + minimum <= size as usize
}

pub(crate) fn load_accelerators(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    const RT_ACCELERATOR: u32 = 9;
    const ENTRY_BYTES: u32 = 8;
    const FINAL_ENTRY: u16 = 0x80;

    let [module, name] = call.args(emu)?;
    let result =
        resource_payload(emu, module, RT_ACCELERATOR, name, wide).and_then(|(address, size)| {
            if size == 0 || !size.is_multiple_of(ENTRY_BYTES) {
                return Err(ERROR_INVALID_DATA);
            }
            let last = address
                .checked_add((size - ENTRY_BYTES) as u64)
                .ok_or(ERROR_INVALID_DATA)?;
            if emu
                .maps
                .read_word(last)
                .is_none_or(|flags| flags & FINAL_ENTRY == 0)
            {
                return Err(ERROR_INVALID_DATA);
            }
            let user = &mut emu.guest_windows.user;
            if let Some(&existing) = user.accelerators.get(&address) {
                return Ok(existing);
            }
            let handle = user.allocate().ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
            user.accelerators.insert(address, handle);
            Ok(handle)
        });
    let handle = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    });
    log_api!(
        emu,
        "instance={module:#x} name={name:#x} accelerator={handle:#x}"
    );
    Ok(ApiExit::Return(handle))
}

pub(crate) fn load_menu(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [module, name] = call.args(emu)?;
    let template = resource_payload(emu, module, RT_MENU, name, wide);
    let menu = match template {
        Ok((address, size)) if valid_menu_header(emu, address, size) => {
            allocate_menu(emu, Vec::new())
        }
        Ok(_) => {
            emu.set_last_error(ERROR_INVALID_DATA);
            0
        }
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    log_api!(emu, "instance={module:#x} name={name:#x} menu={menu:#x}");
    Ok(ApiExit::Return(menu))
}

fn allocate_menu(emu: &mut Emu, commands: Vec<u32>) -> u64 {
    let Some(id) = emu.guest_windows.user.allocate() else {
        emu.set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return 0;
    };
    let items = commands
        .into_iter()
        .map(|id| MenuItem {
            id,
            state: MF_ENABLED,
        })
        .collect();
    emu.guest_windows.user.menus.insert(id, items);
    id
}

pub(crate) fn new_menu(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let menu = allocate_menu(emu, Vec::new());
    log_api!(emu, "menu={menu:#x}");
    Ok(ApiExit::Return(menu))
}

pub fn GetProcessWindowStation(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(WINDOW_STATION))
}

pub fn OpenInputDesktop(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [flags, inherit, access] = call.args(emu)?;
    log_api!(
        emu,
        "flags={flags:#x} inherit={inherit} desired_access={access:#x}"
    );
    if flags != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let desktop = allocate(emu, "desktop".into(), false);
    Ok(ApiExit::Return(desktop))
}

pub fn CopyIcon(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let key = emu
        .guest_windows
        .user
        .objects
        .get(&source)
        .map(|o| o.0.clone())
        .filter(|s| s.starts_with("icon:") || s.starts_with("cursor:"));
    let result = if let Some(kind) = key {
        allocate(emu, kind, false)
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        0
    };
    log_api!(emu, "icon={source:#x} copy={result:#x}");
    Ok(ApiExit::Return(result))
}

pub fn GetCursor(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let cursor = emu.guest_windows.user.cursor;
    log_api!(emu, "cursor={cursor:#x}");
    Ok(ApiExit::Return(cursor))
}

pub fn SetCursor(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let cursor = call.arg(emu, 0)?;
    let valid = cursor == 0
        || emu
            .guest_windows
            .user
            .objects
            .get(&cursor)
            .is_some_and(|(k, _)| k.starts_with("cursor:"));
    let previous = if valid {
        replace(&mut emu.guest_windows.user.cursor, cursor)
    } else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        0
    };
    log_api!(emu, "cursor={cursor:#x} previous={previous:#x}");
    Ok(ApiExit::Return(previous))
}

pub fn SetCursorPos(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let x = call.arg_i32(emu, 0)?;
    let y = call.arg_i32(emu, 1)?;
    emu.guest_windows.user.cursor_position = Some([x, y]);
    log_api!(emu, "x={x} y={y}");
    Ok(ApiExit::Return(1))
}

pub fn ShowCursor(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let show = call.arg_i32(emu, 0)? != 0;
    let thread = emu.current_thread().id;
    let count = emu
        .guest_windows
        .user
        .cursor_count
        .entry(thread)
        .or_default();
    *count = count.saturating_add(if show { 1 } else { -1 });
    let count = *count;
    log_api!(emu, "show={show} count={count}");
    Ok(ApiExit::Return(u64::from(count as u32)))
}

pub fn GetMenu(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let menu = emu.guest_windows.get(hwnd).map_or(0, |w| w.menu);
    log_api!(emu, "hwnd={hwnd:#x} menu={menu:#x}");
    Ok(ApiExit::Return(menu))
}

pub(crate) fn system_menu(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const SEPARATOR: u32 = 0;
    let hwnd = call.arg(emu, 0)?;
    let revert = call.arg_u32(emu, 1)? != 0;
    let menu = match emu.guest_windows.get(hwnd) {
        None => {
            emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            0
        }
        Some(_) if revert => {
            emu.guest_windows.user.reset_system_menu(hwnd);
            0
        }
        Some(window) if window.style & WS_SYSMENU == 0 => 0,
        Some(_) => {
            if let Some(&menu) = emu.guest_windows.user.system_menus.get(&hwnd) {
                menu
            } else {
                let menu = allocate_menu(
                    emu,
                    vec![
                        SC_RESTORE,
                        SC_MOVE,
                        SC_SIZE,
                        SC_MINIMIZE,
                        SC_MAXIMIZE,
                        SEPARATOR,
                        SC_CLOSE,
                    ],
                );
                if menu != 0 {
                    emu.guest_windows.user.system_menus.insert(hwnd, menu);
                }
                menu
            }
        }
    };
    log_api!(emu, "hwnd={hwnd:#x} revert={revert} menu={menu:#x}");
    Ok(ApiExit::Return(menu))
}

pub(crate) fn is_menu(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let menu = call.arg(emu, 0)?;
    let valid = emu.guest_windows.user.menus.contains_key(&menu);
    log_api!(emu, "menu={menu:#x} valid={valid}");
    Ok(ApiExit::Return(valid.into()))
}

pub fn DestroyMenu(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let menu = call.arg(emu, 0)?;
    let user = &mut emu.guest_windows.user;
    let ok = user.menus.remove(&menu).is_some();
    if ok {
        user.system_menus.retain(|_, handle| *handle != menu);
    } else {
        emu.set_last_error(ERROR_INVALID_MENU_HANDLE);
    }
    log_api!(emu, "menu={menu:#x} success={ok}");
    Ok(ApiExit::Return(ok.into()))
}

pub fn GetMenuItemCount(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let menu = call.arg(emu, 0)?;
    let count = if let Some(commands) = emu.guest_windows.user.menus.get(&menu) {
        commands.len() as u32
    } else {
        emu.set_last_error(ERROR_INVALID_MENU_HANDLE);
        u32::MAX
    };
    log_api!(emu, "menu={menu:#x} count={count}");
    Ok(ApiExit::Return(count.into()))
}

pub(crate) fn menu_item_id(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let menu = call.arg(emu, 0)?;
    let position = call.arg_u32(emu, 1)?;
    let id = emu
        .guest_windows
        .user
        .menus
        .get(&menu)
        .and_then(|items| items.get(position as usize))
        .map(|item| item.id)
        .unwrap_or(u32::MAX);
    log_api!(emu, "menu={menu:#x} position={position} id={id:#x}");
    Ok(ApiExit::Return(id.into()))
}

pub fn GetSubMenu(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [menu, position] = call.args(emu)?;
    log_api!(emu, "menu={menu:#x} position={position}");
    Ok(ApiExit::Return(0))
}

pub(crate) enum MenuAction {
    Delete,
    Enable,
}

pub(crate) fn change_menu_item(emu: &mut Emu, call: WindowsAbi, action: MenuAction) -> ApiResult {
    let menu = call.arg(emu, 0)?;
    let item = call.arg_u32(emu, 1)?;
    let flags = call.arg_u32(emu, 2)?;
    log_api!(emu, "menu={menu:#x} item={item} flags={flags:#x}");
    let failure = match action {
        MenuAction::Delete => 0,
        MenuAction::Enable => u32::MAX as u64,
    };
    let Some(items) = emu.guest_windows.user.menus.get_mut(&menu) else {
        emu.set_last_error(ERROR_INVALID_MENU_HANDLE);
        return Ok(ApiExit::Return(failure));
    };
    let position = if flags & MF_BYPOSITION != 0 {
        ((item as usize) < items.len()).then_some(item as usize)
    } else {
        items.iter().position(|entry| entry.id == item)
    };
    let Some(position) = position else {
        emu.set_last_error(ERROR_MENU_ITEM_NOT_FOUND);
        return Ok(ApiExit::Return(failure));
    };
    let result = match action {
        MenuAction::Delete => {
            items.remove(position);
            1
        }
        MenuAction::Enable => replace(
            &mut items[position].state,
            flags & (MF_GRAYED | MF_DISABLED),
        ),
    };
    Ok(ApiExit::Return(result.into()))
}
