use super::{window_relations, window_state};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_guest_bytes, read_pointer};
use crate::winapi::common::process::current_process_id;
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::Encoding;
use crate::winapi::window_table::{UnregisterError, Window, WindowClass};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::*;

struct ClassLayout {
    size: usize,
    style: usize,
    procedure: usize,
    instance: usize,
    name: usize,
}

impl ClassLayout {
    fn new(pointer: usize, extended: bool) -> Self {
        let dword = size_of::<u32>();
        let style = if extended { dword } else { 0 };
        let procedure = (style + dword).next_multiple_of(pointer);
        let instance = procedure + pointer + 2 * dword;
        let name = instance + 5 * pointer;
        let size = name + if extended { 2 * pointer } else { pointer };
        Self {
            size,
            style,
            procedure,
            instance,
            name,
        }
    }

    fn field(&self, index: i32, pointer: usize) -> Option<(usize, usize)> {
        let dword = size_of::<u32>();
        let field = match index {
            GCL_STYLE => (self.style, dword),
            GCL_WNDPROC => (self.procedure, pointer),
            GCL_CBCLSEXTRA => (self.procedure + pointer, dword),
            GCL_CBWNDEXTRA => (self.procedure + pointer + dword, dword),
            GCL_HMODULE => (self.instance, pointer),
            GCL_HICON => (self.instance + pointer, pointer),
            GCL_HCURSOR => (self.instance + 2 * pointer, pointer),
            GCL_HBRBACKGROUND => (self.instance + 3 * pointer, pointer),
            GCL_MENUNAME => (self.instance + 4 * pointer, pointer),
            GCL_HICONSM => (self.name + pointer, pointer),
            _ => return None,
        };
        Some(field)
    }

    fn convert(&self, input: &[u8], pointer: usize, extended: bool) -> Vec<u8> {
        let dest = Self::new(pointer, extended);
        let mut bytes = vec![0; dest.size];
        if extended {
            bytes[..4].copy_from_slice(&(dest.size as u32).to_le_bytes());
        }
        bytes[dest.style..dest.style + 4].copy_from_slice(&input[self.style..self.style + 4]);
        let length = (self.size - self.procedure).min(dest.size - dest.procedure);
        bytes[dest.procedure..dest.procedure + length]
            .copy_from_slice(&input[self.procedure..self.procedure + length]);
        bytes
    }
}

fn string(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    let units = Encoding::from_wide(wide).read(emu, address)?;
    Ok(String::from_utf16_lossy(&units))
}

fn class(emu: &Emu, address: u64, wide: bool) -> Result<String, u64> {
    if address == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if let Ok(atom) = u16::try_from(address) {
        return emu
            .guest_windows
            .class_name(atom)
            .map(str::to_owned)
            .ok_or(ERROR_CLASS_DOES_NOT_EXIST);
    }
    string(emu, address, wide)
}

pub(crate) fn register(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let record = call.arg(emu, 0)?;
    let pointer = pointer_size(emu) as usize;
    let layout = ClassLayout::new(pointer, extended);
    let result = (|| {
        if record == 0 || (extended && emu.maps.read_dword(record) != Some(layout.size as u32)) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let bytes = read_guest_bytes(emu, record, layout.size).ok_or(ERROR_NOACCESS)?;
        let ptr = read_pointer(emu, record + layout.name as u64).ok_or(ERROR_NOACCESS)?;
        let instance = read_pointer(emu, record + layout.instance as u64).ok_or(ERROR_NOACCESS)?;
        let procedure =
            read_pointer(emu, record + layout.procedure as u64).ok_or(ERROR_NOACCESS)?;
        let name = string(emu, ptr, wide)?;
        log_api!(emu, "class_name={name:?}");
        if name.is_empty() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let extra_size = emu
            .maps
            .read_dword(record + (layout.procedure + pointer) as u64)
            .ok_or(ERROR_NOACCESS)?;
        if extra_size > u16::MAX as u32 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        emu.guest_windows
            .register_class(WindowClass {
                extra: vec![0; extra_size as usize],
                procedure,
                name,
                wide,
                instance,
                descriptor: layout.convert(&bytes, pointer, true),
            })
            .map(u64::from)
            .ok_or(ERROR_CLASS_ALREADY_EXISTS)
    })();
    let atom = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(atom))
}

pub(crate) fn info(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let [instance, identifier, output] = call.args(emu)?;
    let pointer = pointer_size(emu) as usize;
    let layout = ClassLayout::new(pointer, extended);
    let result = (|| {
        let name = class(emu, identifier, wide)?;
        log_api!(
            emu,
            "instance={instance:#x} class={name:?} output={output:#x}"
        );
        let registered = emu
            .guest_windows
            .class_info(&name, instance)
            .ok_or(ERROR_CLASS_DOES_NOT_EXIST)?;
        if output == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let source = ClassLayout::new(pointer, true);
        if registered.descriptor.len() != source.size {
            return Err(ERROR_INVALID_DATA);
        }
        let mut bytes = source.convert(&registered.descriptor, pointer, extended);
        bytes[layout.name..layout.name + pointer]
            .copy_from_slice(&identifier.to_le_bytes()[..pointer]);
        emu.maps
            .write_bytes(output, &bytes)
            .then_some(())
            .ok_or(ERROR_NOACCESS)
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(1))
}

fn exchange(bytes: &mut [u8], offset: usize, size: usize, value: Option<u64>) -> Result<u64, u64> {
    let slot = bytes
        .get_mut(offset..offset + size)
        .ok_or(ERROR_INVALID_INDEX)?;
    let mut previous = [0; size_of::<u64>()];
    previous[..size].copy_from_slice(slot);
    if let Some(value) = value {
        slot.copy_from_slice(&value.to_le_bytes()[..size]);
    }
    Ok(u64::from_le_bytes(previous))
}

pub(crate) fn class_long(
    emu: &mut Emu,
    call: WindowsAbi,
    setter: bool,
    pointer_width: bool,
) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    let index = call.arg_i32(emu, 1)?;
    let pointer = pointer_size(emu) as usize;
    let width = if pointer_width {
        pointer
    } else {
        size_of::<u32>()
    };
    let value = if setter {
        let value = call.arg(emu, 2)?;
        log_api!(emu, "hwnd={hwnd:#x} index={index} value={value:#x}");
        Some(value)
    } else {
        log_api!(emu, "hwnd={hwnd:#x} index={index}");
        None
    };
    let layout = ClassLayout::new(pointer, true);
    let Some((atom, class)) = emu.guest_windows.class_for_window(hwnd, layout.size) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    if atom == 0 && ((index == GCW_ATOM && !setter) || index == GCL_WNDPROC) {
        return Ok(ApiExit::Unsupported);
    }
    let previous = if index >= 0 {
        exchange(&mut class.extra, index as usize, width, value)
    } else if index == GCW_ATOM && !setter {
        Ok(atom as u64)
    } else if let Some((offset, size)) = layout.field(index, pointer) {
        if size > width {
            Err(ERROR_INVALID_INDEX)
        } else {
            let previous = exchange(&mut class.descriptor, offset, size, value);
            if let Some(value) = value.filter(|_| previous.is_ok()) {
                match index {
                    GCL_WNDPROC => class.procedure = value,
                    GCL_HMODULE => class.instance = value,
                    _ => {}
                }
            }
            previous
        }
    } else {
        Err(ERROR_INVALID_INDEX)
    };
    Ok(ApiExit::Return(previous.unwrap_or_else(|error| {
        emu.set_last_error(error);
        0
    })))
}

pub(crate) fn unregister(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [name, instance] = call.args(emu)?;
    log_api!(emu, "class_identifier={name:#x} instance={instance:#x}");
    let name = class(emu, name, wide);
    let result = name.and_then(|n| {
        emu.guest_windows
            .unregister_class(&n)
            .map_err(|error| match error {
                UnregisterError::NotRegistered => ERROR_CLASS_DOES_NOT_EXIST,
                UnregisterError::HasWindows => ERROR_CLASS_HAS_WINDOWS,
            })
    });
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}

pub(crate) fn create(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [
        extended_style,
        class_ptr,
        title_ptr,
        style,
        x,
        y,
        width,
        height,
        parent,
        menu,
        instance,
        _parameter,
    ] = call.args(emu)?;
    let result = (|| {
        let class = class(emu, class_ptr, wide)?;
        let title = if title_ptr == 0 {
            String::new()
        } else {
            string(emu, title_ptr, wide)?
        };
        log_api!(
            emu,
            "class_name={class:?} window_name={title:?} parent={parent:#x} style={:#x}",
            style as u32
        );
        let (parent, owner) = window_relations::window_links(emu, style as u32, parent)?;
        let registered = emu.guest_windows.class_info(&class, instance);
        let wide = registered.map_or(wide, |info| info.wide);
        let window_procedure = registered.map(|info| info.procedure);
        let process = current_process_id(emu) as u32;
        let thread = emu.current_thread().id;
        let control_id = if style as u32 & WS_CHILD != 0 {
            menu
        } else {
            0
        };
        emu.guest_windows
            .insert(Window {
                style: style as u32,
                extended_style: extended_style as u32,
                instance,
                user_data: 0,
                window_procedure,
                dialog: None,
                class,
                title,
                parent,
                owner,
                control_id,
                thread,
                process,
                wide,
                enabled: style as u32 & WS_DISABLED == 0,
                bounds: [x as i32, y as i32, width as i32, height as i32],
                menu: if style as u32 & WS_CHILD == 0 {
                    menu
                } else {
                    0
                },
            })
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)
    })();
    let handle = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    if handle != 0 {
        window_state::update_activation(emu, handle, true);
    }
    Ok(ApiExit::Return(handle))
}

pub(crate) fn find(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let (parent, after, class_ptr, title_ptr) = if extended {
        let [p, a, c, t] = call.args(emu)?;
        (p, a, c, t)
    } else {
        let [c, t] = call.args(emu)?;
        (0, 0, c, t)
    };
    let class = (class_ptr != 0)
        .then(|| class(emu, class_ptr, wide))
        .transpose();
    let title = (title_ptr != 0)
        .then(|| string(emu, title_ptr, wide))
        .transpose();
    log_api!(
        emu,
        "parent={parent:#x} after={after:#x} class_identifier={class_ptr:#x} window_name={}",
        input_string(emu, title_ptr, Encoding::from_wide(wide))
    );
    let hwnd = match (class, title) {
        (Ok(class), Ok(title)) => {
            emu.guest_windows
                .find(parent, after, class.as_deref(), title.as_deref())
        }
        _ => 0,
    };
    Ok(ApiExit::Return(hwnd))
}

pub fn DestroyWindow(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    let success = emu.guest_windows.destroy(hwnd);
    if success {
        emu.user_timers.remove_destroyed_windows(&emu.guest_windows);
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    }
    Ok(ApiExit::Return(success.into()))
}
