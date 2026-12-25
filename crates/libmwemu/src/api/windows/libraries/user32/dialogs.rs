use serde::{Deserialize, Serialize};

use super::{messages, timers, window_relations, window_state};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::common::process::current_process_id;
use crate::winapi::common::resources::resource_payload;
use crate::winapi::common::{strings, wait};
use crate::winapi::policy;
use crate::winapi::window_table::{Dialog, Window, WindowTable};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::*;
use crate::windows::constants::system::*;

impl Emu {
    /// Queue a guest button ID for the next message box or task dialog that offers it.
    /// Other dialogs keep their default button and leave the queue untouched.
    pub fn queue_message_box_response(&mut self, button: u64) {
        self.guest_windows
            .user
            .message_box_responses
            .push_back(button);
    }

    pub(crate) fn dialog_response(&mut self, buttons: &[u64], default: u64) -> u64 {
        let responses = &mut self.guest_windows.user.message_box_responses;
        if let Some(button) = responses.front().copied().filter(|id| buttons.contains(id)) {
            responses.pop_front();
            button
        } else {
            default
        }
    }

    /// Request a click when a modal dialog offers this enabled, visible push button.
    /// Both its control ID and caption must match the next queued request.
    pub fn queue_dialog_button(&mut self, id: u16, caption: impl Into<String>) {
        self.guest_windows
            .user
            .dialog_buttons
            .push_back((id, caption.into()));
    }
}

pub(crate) fn message_box(
    emu: &mut Emu,
    call: WindowsAbi,
    api: &str,
    wide: bool,
    extended: bool,
) -> ApiResult {
    let [hwnd, text, caption, style] = call.args(emu)?;
    let language = if extended { call.arg_u16(emu, 4)? } else { 0 };
    let message = if text == 0 {
        Some(String::new())
    } else {
        strings::read_text_checked(emu, text, wide)
    };
    let title = if caption == 0 {
        Some("Error".to_string())
    } else {
        strings::read_text_checked(emu, caption, wide)
    };
    let style = style as u32;
    log_api!(
        emu,
        "hwnd={hwnd:#x} text={message:?} caption={title:?} style={style:#x} language={language}"
    );
    if emu.cfg.emulate_winapi
        && let (Some(title), Some(message)) = (&title, &message)
    {
        println!("{api}: [{title}] {message}");
    }
    let buttons: &[u64] = match style & MB_TYPEMASK {
        MB_OK => &[IDOK],
        MB_OKCANCEL => &[IDOK, IDCANCEL],
        MB_ABORTRETRYIGNORE => &[IDABORT, IDRETRY, IDIGNORE],
        MB_YESNOCANCEL => &[IDYES, IDNO, IDCANCEL],
        MB_YESNO => &[IDYES, IDNO],
        MB_RETRYCANCEL => &[IDRETRY, IDCANCEL],
        MB_CANCELTRYCONTINUE => &[IDCANCEL, IDTRYAGAIN, IDCONTINUE],
        _ => &[],
    };
    let button = if title.is_none() || message.is_none() {
        emu.set_last_error(ERROR_NOACCESS);
        0
    } else if buttons.is_empty() {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    } else {
        let default = (style & MB_DEFMASK) >> MB_DEFMASK.trailing_zeros();
        emu.dialog_response(
            buttons,
            buttons.get(default as usize).copied().unwrap_or(buttons[0]),
        )
    };
    Ok(ApiExit::Return(button))
}

const DS_SETFONT: u32 = 0x40;
const RT_DIALOG: u32 = 5;
const MAX_TEMPLATE_BYTES: u32 = 1024 * 1024;

pub(crate) enum TemplateSource {
    Resource,
    Indirect,
}

pub(crate) enum DialogMode {
    Modal,
    Modeless,
}

struct Template<'a> {
    emu: &'a Emu,
    cursor: u64,
    remaining: usize,
}

impl Template<'_> {
    fn take(&mut self, length: usize) -> Option<u64> {
        let start = self.cursor;
        self.remaining = self.remaining.checked_sub(length)?;
        self.cursor = start.checked_add(length as u64)?;
        Some(start)
    }

    fn skip(&mut self, length: usize) -> Option<()> {
        let start = self.take(length)?;
        self.emu
            .maps
            .can_access_range(start, length, Permission::READ)
            .then_some(())
    }

    fn word(&mut self) -> Option<u16> {
        let address = self.take(size_of::<u16>())?;
        self.emu.maps.read_word(address)
    }

    fn dword(&mut self) -> Option<u32> {
        let address = self.take(size_of::<u32>())?;
        self.emu.maps.read_dword(address)
    }

    // Both ANSI and wide entry points use UTF-16 dialog resources.
    fn name(&mut self, class: bool) -> Option<String> {
        const BUILTINS: [&str; 6] = [
            "Button",
            "Edit",
            "Static",
            "ListBox",
            "ScrollBar",
            "ComboBox",
        ];
        const FIRST_BUILTIN: u16 = 0x80;
        let mut unit = self.word()?;
        if unit == u16::MAX {
            let id = self.word()?;
            if class
                && let Some(index) = id.checked_sub(FIRST_BUILTIN)
                && let Some(name) = BUILTINS.get(index as usize)
            {
                return Some((*name).to_owned());
            }
            return Some(format!("#{id}"));
        }
        let mut units = Vec::new();
        while unit != 0 {
            units.push(unit);
            unit = self.word()?;
        }
        Some(String::from_utf16_lossy(&units))
    }

    fn bounds(&mut self) -> Option<[i32; 4]> {
        let mut bounds = [0; 4];
        // The modeled system font is 8 by 16 pixels. Dialog units use quarters and eighths.
        for value in &mut bounds {
            *value = self.word()? as i16 as i32 * 2;
        }
        Some(bounds)
    }

    fn windows(mut self, module: u64, wide: bool) -> Option<(Window, Vec<Window>)> {
        const DIALOGEX_SIGNATURE: u32 = 0xffff_0001;
        let first = self.dword()?;
        let extended = first == DIALOGEX_SIGNATURE;
        let (style, extended_style) = if extended {
            self.dword()?; // help ID
            let ex = self.dword()?;
            (self.dword()?, ex)
        } else {
            (first, self.dword()?)
        };
        let count = self.word()?;
        let bounds = self.bounds()?;
        let _menu = self.name(false)?;
        let class = self.name(true)?;
        let title = self.name(false)?;
        if style & DS_SETFONT != 0 {
            self.skip(if extended { 6 } else { 2 })?;
            self.name(false)?;
        }
        let dialog = Window {
            style,
            extended_style,
            instance: module,
            user_data: 0,
            window_procedure: None,
            dialog: None,
            parent: 0,
            owner: 0,
            class: if class.is_empty() {
                "#32770".to_owned()
            } else {
                class
            },
            title,
            control_id: 0,
            thread: self.emu.current_thread().id,
            process: current_process_id(self.emu) as u32,
            wide,
            enabled: style & WS_DISABLED == 0,
            bounds,
            menu: 0,
        };
        let mut controls = Vec::new();
        for _ in 0..count {
            let aligned = self.cursor.checked_next_multiple_of(4)?;
            self.skip((aligned - self.cursor) as usize)?;
            let (style, extended_style) = if extended {
                self.dword()?; // help ID
                let ex = self.dword()?;
                (self.dword()?, ex)
            } else {
                (self.dword()?, self.dword()?)
            };
            let bounds = self.bounds()?;
            let control_id = if extended {
                self.dword()? as u64
            } else {
                self.word()? as u64
            };
            let class = self.name(true)?;
            let title = self.name(false)?;
            let extra = self.word()? as usize;
            if extra != 0 {
                self.skip(if extended {
                    extra
                } else {
                    extra.checked_sub(2)?
                })?;
            }
            controls.push(Window {
                style,
                extended_style,
                bounds,
                control_id,
                class,
                title,
                enabled: style & WS_DISABLED == 0,
                thread: dialog.thread,
                process: dialog.process,
                wide,
                instance: module,
                user_data: 0,
                window_procedure: None,
                dialog: None,
                menu: 0,
                parent: 0,
                owner: 0,
            });
        }
        Some((dialog, controls))
    }
}

fn push_button(window: &Window) -> bool {
    window.class.eq_ignore_ascii_case("Button")
        && matches!(window.style & BS_TYPEMASK, BS_PUSHBUTTON | BS_DEFPUSHBUTTON)
}

fn tab_stop(window: &Window) -> bool {
    window.enabled && window.style & (WS_TABSTOP | WS_VISIBLE) == WS_TABSTOP | WS_VISIBLE
}

fn next_tab(windows: &WindowTable, hwnd: u64, current: u64, previous: bool) -> u64 {
    let mut controls = windows
        .children(hwnd)
        .filter(|(_, w)| tab_stop(w))
        .map(|(h, _)| h);
    // Window handles increase in template order. Wrap once at either end.
    if previous {
        controls
            .clone()
            .rfind(|&h| h < current)
            .or_else(|| controls.next_back())
            .unwrap_or(current)
    } else {
        controls
            .clone()
            .find(|&h| h > current)
            .or_else(|| controls.next())
            .unwrap_or(current)
    }
}

pub(crate) fn next_tab_item(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, control, previous] = call.args(emu)?;
    let previous = previous as u32 != 0;
    log_api!(
        emu,
        "dialog={hwnd:#x} control={control:#x} previous={previous}"
    );
    let windows = &emu.guest_windows;
    if !windows.contains(hwnd) || (control != 0 && !windows.is_child(hwnd, control)) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(next_tab(windows, hwnd, control, previous)))
}

fn move_focus(emu: &mut Emu, hwnd: u64, target: u64, default_id: Option<u16>) {
    let thread = emu.current_thread().id;
    let windows = &mut emu.guest_windows;
    let Some(control) = windows.get(target) else {
        return;
    };
    if control.thread != thread || !control.enabled || control.parent != hwnd {
        return;
    }
    let highlight = if push_button(control) {
        target
    } else {
        default_id.map_or(0, |id| windows.control(hwnd, id as u32))
    };
    highlight_button(windows, hwnd, highlight);
    window_state::set_focus(emu, target);
}

fn highlight_button(windows: &mut WindowTable, hwnd: u64, highlight: u64) {
    for (handle, button) in windows.children_mut(hwnd).filter(|(_, w)| push_button(w)) {
        let kind = if handle == highlight {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        button.style = (button.style & !BS_TYPEMASK) | kind;
    }
}

pub(super) fn dialog_message(
    emu: &mut Emu,
    api: &str,
    hwnd: u64,
    id: u32,
    wparam: u64,
    lparam: u64,
) -> ApiExit {
    let Some(dialog) = emu
        .guest_windows
        .get_mut(hwnd)
        .and_then(|w| w.dialog.as_mut())
    else {
        return ApiExit::Unsupported;
    };
    // Nested messages share DWLP_MSGRESULT. DLGPROC returns only the handled flag.
    dialog.message_result = 0;
    if let Some(procedure) = dialog.procedure {
        let args = [hwnd, id as u64, wparam, lparam];
        let Some(handled) = policy::invoke_callback(emu, "user32", api, procedure, args) else {
            return ApiExit::Stopped;
        };
        let Some(dialog) = emu.guest_windows.get(hwnd).and_then(|w| w.dialog) else {
            return ApiExit::Return(0);
        };
        if handled != 0 {
            return ApiExit::Return(dialog.message_result);
        }
    }
    // The guest may change the default button or destroy the dialog during DLGPROC.
    let windows = &mut emu.guest_windows;
    let Some(dialog) = windows.get_mut(hwnd).and_then(|w| w.dialog.as_mut()) else {
        return ApiExit::Return(0);
    };
    let default_id = dialog.default_id;
    match id {
        DM_GETDEFID => {
            let value = default_id.map_or(0, |id| (DC_HASDEFID as u64) << u16::BITS | id as u64);
            return ApiExit::Return(value);
        }
        DM_SETDEFID => {
            let id = wparam as u16;
            let target = windows.control(hwnd, id as u32);
            if id != 0 && !windows.get(target).is_some_and(push_button) {
                return ApiExit::Return(1);
            }
            if let Some(dialog) = windows.get_mut(hwnd).and_then(|w| w.dialog.as_mut()) {
                dialog.default_id = (id != 0).then_some(id);
            }
            highlight_button(windows, hwnd, target);
            return ApiExit::Return(1);
        }
        DM_REPOSITION => return ApiExit::Unsupported,
        WM_NEXTDLGCTL => {}
        _ => return ApiExit::Return(0),
    }
    let target = if lparam as u16 != 0 {
        wparam
    } else {
        let windows = &emu.guest_windows;
        let current = windows
            .user
            .focus
            .get(&emu.current_thread().id)
            .copied()
            .filter(|&control| windows.is_child(hwnd, control))
            .unwrap_or(0);
        next_tab(windows, hwnd, current, wparam != 0)
    };
    move_focus(emu, hwnd, target, default_id);
    ApiExit::Return(1)
}

fn install(
    emu: &mut Emu,
    mut dialog: Window,
    controls: Vec<Window>,
    procedure: u64,
) -> Result<(u64, u64), u64> {
    let default_id = controls
        .iter()
        .find(|control| push_button(control) && control.style & BS_TYPEMASK == BS_DEFPUSHBUTTON)
        .map(|w| w.control_id as u16);
    dialog.dialog = Some(Dialog {
        procedure: (procedure != 0).then_some(procedure),
        default_id,
        message_result: 0,
    });
    let Some(hwnd) = emu.guest_windows.insert(dialog) else {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    };
    let mut focus = 0;
    for mut control in controls {
        let can_focus = tab_stop(&control);
        control.parent = hwnd;
        let Some(child) = emu.guest_windows.insert(control) else {
            emu.guest_windows.destroy(hwnd);
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        };
        if can_focus && focus == 0 {
            focus = child;
        }
    }
    Ok((hwnd, focus))
}

pub(crate) fn end_dialog(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, result] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} result={result:#x}");
    let Some(slot) = emu.guest_windows.user.modal_results.get_mut(&hwnd) else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    // EndDialog takes effect only after the current dialog procedure returns.
    *slot = Some(result);
    Ok(ApiExit::Return(1))
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ModalDialog {
    api: String,
    hwnd: u64,
    disabled_owner: Option<u64>,
    previous_active: u64,
    previous_focus: Option<u64>,
}

impl ModalDialog {
    fn requested_button(&self, windows: &WindowTable) -> Option<(u16, u64)> {
        let (id, caption) = windows.user.dialog_buttons.front()?;
        let handle = windows.control(self.hwnd, *id as u32);
        let control = windows.get(handle)?;
        (control.enabled
            && control.style & WS_VISIBLE != 0
            && push_button(control)
            && control.title == *caption)
            .then_some((*id, handle))
    }

    pub(crate) fn ready(&self, emu: &Emu, thread: u64) -> bool {
        !matches!(
            emu.guest_windows.user.modal_results.get(&self.hwnd),
            Some(None)
        ) || messages::has_dialog_input(emu, thread)
            || self.requested_button(&emu.guest_windows).is_some()
    }

    fn pump(&self, emu: &mut Emu) -> ApiResult {
        loop {
            match emu.guest_windows.user.modal_results.get(&self.hwnd) {
                Some(Some(value)) => return Ok(ApiExit::Return(*value)),
                None => return Ok(ApiExit::Return(0)),
                Some(None) => {}
            }
            let (target, message, wparam, lparam) =
                if let Some(msg) = messages::next_dialog_message(emu) {
                    if msg.id == WM_QUIT {
                        return Ok(ApiExit::Return(1));
                    }
                    (msg.hwnd, msg.id, msg.wparam, msg.lparam)
                } else if let Some((id, handle)) = self.requested_button(&emu.guest_windows) {
                    emu.guest_windows.user.dialog_buttons.pop_front();
                    // BN_CLICKED is zero in the high word of wParam.
                    (self.hwnd, WM_COMMAND, id as u64, handle)
                } else {
                    return Ok(ApiExit::Void);
                };
            match timers::deliver(emu, &self.api, target, message, wparam, lparam)? {
                ApiExit::Return(_) | ApiExit::Void => {}
                other => return Ok(other),
            }
        }
    }

    fn run(self, emu: &mut Emu) -> ApiResult {
        let exit = self.pump(emu);
        match exit {
            // A nested callback still owns its guest stack and cannot yield.
            Ok(ApiExit::Void) if wait::can_suspend(emu) => wait::suspend_dialog(emu, self),
            Ok(ApiExit::Void) => {
                self.close(emu);
                return Ok(ApiExit::Unsupported);
            }
            Ok(ApiExit::Stopped) => {}
            _ => self.close(emu),
        }
        exit
    }

    pub(crate) fn resume(self, emu: &mut Emu) -> Option<u64> {
        // The caller's ABI frame has already been consumed. Never dispatch it twice.
        match self.pump(emu) {
            Ok(ApiExit::Return(value)) => {
                self.close(emu);
                return Some(value);
            }
            Ok(ApiExit::Void) => wait::suspend_dialog(emu, self),
            Ok(ApiExit::Stopped) => {}
            _ => policy::callback_failed(emu, "user32", &self.api),
        }
        None
    }

    fn close(&self, emu: &mut Emu) {
        let thread = emu.current_thread().id;
        emu.guest_windows.destroy(self.hwnd);
        emu.user_timers.remove_destroyed_windows(&emu.guest_windows);
        if let Some(owner) = self.disabled_owner {
            window_relations::set_enabled(emu, owner, true);
        }
        if self.previous_active != 0 {
            emu.guest_windows.activate(thread, self.previous_active);
        }
        if let Some(previous) = self
            .previous_focus
            .filter(|h| emu.guest_windows.contains(*h))
        {
            emu.guest_windows.user.focus.insert(thread, previous);
        }
    }
}

pub(crate) fn create(
    emu: &mut Emu,
    call: WindowsAbi,
    api: &str,
    wide: bool,
    source: TemplateSource,
    mode: DialogMode,
) -> ApiResult {
    let modal = matches!(mode, DialogMode::Modal);
    let [module, name, owner, procedure, parameter] = call.args(emu)?;
    log_api!(
        emu,
        "instance={module:#x} template={name:#x} owner={owner:#x} procedure={procedure:#x} parameter={parameter:#x}"
    );
    if owner != 0 && owner != DESKTOP_WINDOW && !emu.guest_windows.contains(owner) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    let failure = if modal { u64::MAX } else { 0 };
    let (address, size) = match source {
        TemplateSource::Resource => match resource_payload(emu, module, RT_DIALOG, name, wide) {
            Ok(resource) => resource,
            Err(error) => {
                emu.set_last_error(error);
                return Ok(ApiExit::Return(failure));
            }
        },
        // Indirect templates have no length field. Read only the fields the guest describes.
        TemplateSource::Indirect => (name, MAX_TEMPLATE_BYTES),
    };
    if size > MAX_TEMPLATE_BYTES {
        return Ok(ApiExit::Unsupported);
    }
    let windows = Template {
        emu,
        cursor: address,
        remaining: size as usize,
    }
    .windows(module, wide);
    let Some((mut dialog, controls)) = windows else {
        emu.set_last_error(ERROR_INVALID_DATA);
        return Ok(ApiExit::Return(failure));
    };
    if owner != 0 {
        (dialog.parent, dialog.owner) =
            match window_relations::window_links(emu, dialog.style, owner) {
                Ok(links) => links,
                Err(error) => {
                    emu.set_last_error(error);
                    return Ok(ApiExit::Return(failure));
                }
            };
    }
    let (hwnd, focus) = match install(emu, dialog, controls, procedure) {
        Ok(handles) => handles,
        Err(error) => {
            emu.set_last_error(error);
            return Ok(ApiExit::Return(failure));
        }
    };
    let thread = emu.current_thread().id;
    let previous_active = emu.guest_windows.active(thread);
    let previous_focus = emu.guest_windows.user.focus.get(&thread).copied();
    let restore_owner = modal && owner != 0 && !window_relations::set_enabled(emu, owner, false);
    if modal {
        emu.guest_windows.user.modal_results.insert(hwnd, None);
        emu.guest_windows.activate(thread, hwnd);
    } else {
        window_state::update_activation(emu, hwnd, true);
    }
    if procedure != 0 {
        let Some(set_focus) = policy::invoke_callback(
            emu,
            "user32",
            api,
            procedure,
            [hwnd, WM_INITDIALOG as u64, focus, parameter],
        ) else {
            return Ok(ApiExit::Stopped);
        };
        if set_focus != 0 && focus != 0 && emu.guest_windows.contains(focus) {
            emu.guest_windows.user.focus.insert(thread, focus);
        }
    }
    if !modal {
        return Ok(ApiExit::Return(if emu.guest_windows.contains(hwnd) {
            hwnd
        } else {
            0
        }));
    }
    ModalDialog {
        api: api.to_owned(),
        hwnd,
        disabled_owner: restore_owner.then_some(owner),
        previous_active,
        previous_focus,
    }
    .run(emu)
}
