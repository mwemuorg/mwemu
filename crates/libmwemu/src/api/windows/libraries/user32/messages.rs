use std::mem::replace;

use super::display_profile::WINDOW_BACKGROUND;
use super::user_objects::{IMAGE_BITMAP, IMAGE_CURSOR, IMAGE_ICON};
use super::window_text::{copy_text, window_text};
use super::{dialogs, list_view, paint, window_state};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::pointer_size;
use crate::winapi::environment_store::Encoding;
use crate::winapi::policy;
use crate::winapi::window_table::{PostedMessage, WindowTable};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::{
    ERROR_CONTROL_ID_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE,
    ERROR_NOACCESS, ERROR_NOT_ENOUGH_QUOTA,
};
use crate::windows::constants::process::{INFINITE, WAIT_OBJECT_0, WAIT_TIMEOUT};

const DEFAULT_CURSOR_POSITION: [i32; 2] = [
    window_state::SCREEN_WIDTH / 2,
    window_state::SCREEN_HEIGHT / 2,
];
const MAX_POSTED_MESSAGES: usize = 10_000;
const INITIAL_EDIT_LIMIT: u32 = 30_000;
const INITIAL_RICH_EDIT_LIMIT: u32 = 32_767;
const RESET_RICH_EDIT_LIMIT: u32 = 64 * 1024;
const RESET_SINGLE_LINE_EDIT_LIMIT: u32 = i32::MAX as u32 - 1;
const RICH_EDIT_CLASSES: [&str; 4] = ["RichEdit", "RichEdit20A", "RichEdit20W", "RICHEDIT50W"];

pub(crate) fn registered_message(emu: &mut Emu, name: &[u16]) -> u64 {
    match emu.atom_tables.register_user_name(name) {
        Ok(id) => id as u64,
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    }
}

pub(crate) fn register_user_name(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let text = if address == 0 {
        Err(ERROR_INVALID_PARAMETER)
    } else {
        Encoding::from_wide(wide).read(emu, address)
    };
    let result = match text {
        Ok(name) => {
            let id = registered_message(emu, &name);
            log_api!(emu, "name={:?} id={id:#x}", String::from_utf16_lossy(&name));
            id
        }
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    Ok(ApiExit::Return(result))
}

fn enqueue(emu: &mut Emu, thread: u64, hwnd: u64, id: u32, wparam: u64, lparam: u64) -> bool {
    let input = &mut emu.guest_windows.user;
    let queue = input.messages.entry(thread).or_default();
    if queue.len() >= MAX_POSTED_MESSAGES {
        return false;
    }
    queue.push(PostedMessage {
        hwnd,
        id,
        wparam,
        lparam,
        time: emu.tick as u32,
        point: input.cursor_position.unwrap_or(DEFAULT_CURSOR_POSITION),
    });
    true
}

pub(crate) fn post(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [hwnd, id, wparam, lparam] = call.args(emu)?;
    log_api!(
        emu,
        "hwnd={hwnd:#x} message={id:#x} wparam={wparam:#x} lparam={lparam:#x}"
    );
    let thread = if hwnd == 0 {
        Some(emu.current_thread().id)
    } else {
        emu.guest_windows.get(hwnd).map(|w| w.thread)
    };
    let ok = if let Some(thread) = thread {
        if enqueue(emu, thread, hwnd, id as u32, wparam, lparam) {
            true
        } else {
            emu.set_last_error(ERROR_NOT_ENOUGH_QUOTA);
            false
        }
    } else {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        false
    };
    Ok(ApiExit::Return(u64::from(ok)))
}

fn message_size(emu: &Emu) -> usize {
    // WinUser.h only includes MSG.lPrivate under _MAC. On Windows x86 the next
    // DWORD after POINT can already belong to the caller's saved frame.
    if emu.cfg.arch.is_64bits() { 48 } else { 28 }
}

fn write_message(emu: &mut Emu, at: u64, m: &PostedMessage) -> bool {
    let wide = emu.cfg.arch.is_64bits();
    let size = message_size(emu);
    let mut bytes = Vec::with_capacity(size);
    if wide {
        bytes.extend(m.hwnd.to_le_bytes());
        bytes.extend(m.id.to_le_bytes());
        bytes.extend([0; 4]);
        bytes.extend(m.wparam.to_le_bytes());
        bytes.extend(m.lparam.to_le_bytes());
    } else {
        bytes.extend((m.hwnd as u32).to_le_bytes());
        bytes.extend(m.id.to_le_bytes());
        bytes.extend((m.wparam as u32).to_le_bytes());
        bytes.extend((m.lparam as u32).to_le_bytes());
    }
    bytes.extend(m.time.to_le_bytes());
    for v in m.point {
        bytes.extend(v.to_le_bytes());
    }
    bytes.resize(size, 0);
    at != 0
        && emu.maps.validate_write_range(at, bytes.len() as u64)
        && emu.maps.write_bytes(at, &bytes)
}

enum Source {
    Queued(usize),
    Paint(u64),
}

impl Source {
    fn remove(self, emu: &mut Emu, thread: u64) {
        match self {
            Self::Queued(index) => {
                if let Some(queue) = emu.guest_windows.user.messages.get_mut(&thread) {
                    queue.remove(index);
                }
            }
            // Removing WM_PAINT consumes only the one-shot internal request.
            Self::Paint(hwnd) => paint::take_internal(emu, hwnd),
        }
    }
}

struct MessageFilter {
    window: u64,
    thread_only: bool,
    minimum: u64,
    maximum: u64,
    include_timers: bool,
    include_paint: bool,
    guest_timers_only: bool,
}

impl MessageFilter {
    const ALL: Self = Self {
        window: 0,
        thread_only: false,
        minimum: 0,
        maximum: 0,
        include_timers: true,
        include_paint: true,
        guest_timers_only: false,
    };
    // A modal pump runs no guest code between messages. A timer that reaches no
    // guest procedure would keep it spinning with no instruction executed.
    const DIALOG: Self = Self {
        guest_timers_only: true,
        ..Self::ALL
    };

    fn accepts_window(&self, windows: &WindowTable, hwnd: u64) -> bool {
        self.window == 0
            || (self.thread_only && hwnd == 0)
            || (!self.thread_only && (hwnd == self.window || windows.is_child(self.window, hwnd)))
    }

    fn accepts_id(&self, id: u32) -> bool {
        if id == WM_TIMER && !self.include_timers {
            return false;
        }
        id == WM_QUIT
            || (self.minimum == 0 && self.maximum == 0)
            || (self.minimum..=self.maximum).contains(&u64::from(id))
    }

    fn paint_window(&self, emu: &Emu, thread: u64) -> Option<u64> {
        if !self.include_paint || self.thread_only || !self.accepts_id(WM_PAINT) {
            return None;
        }
        let windows = &emu.guest_windows;
        windows.user.paints.keys().copied().find(|&hwnd| {
            windows
                .get(hwnd)
                .is_some_and(|window| window.thread == thread)
                && self.accepts_window(windows, hwnd)
                && window_state::visible(emu, hwnd)
        })
    }

    fn next(
        &self,
        emu: &mut Emu,
        thread: u64,
        deadline: Option<u64>,
    ) -> Option<(Source, PostedMessage)> {
        if let Some((index, message)) = self.queued(emu, thread) {
            return Some((Source::Queued(index), message));
        }
        if let Some(hwnd) = self.paint_window(emu, thread) {
            let paint = PostedMessage {
                hwnd,
                id: WM_PAINT,
                wparam: 0,
                lparam: 0,
                time: emu.tick as u32,
                point: emu
                    .guest_windows
                    .user
                    .cursor_position
                    .unwrap_or(DEFAULT_CURSOR_POSITION),
            };
            return Some((Source::Paint(hwnd), paint));
        }
        materialize_timer(emu, thread, self, deadline)
            .map(|(index, message)| (Source::Queued(index), message))
    }

    fn queued(&self, emu: &Emu, thread: u64) -> Option<(usize, PostedMessage)> {
        let queue = emu.guest_windows.user.messages.get(&thread)?;
        let index = queue.iter().position(|m| {
            self.accepts_id(m.id) && self.accepts_window(&emu.guest_windows, m.hwnd)
        })?;
        Some((index, queue[index].clone()))
    }
}

fn materialize_timer(
    emu: &mut Emu,
    thread: u64,
    filter: &MessageFilter,
    wait_until: Option<u64>,
) -> Option<(usize, PostedMessage)> {
    if !filter.accepts_id(WM_TIMER) {
        return None;
    }
    let windows = &emu.guest_windows;
    let ((hwnd, id), timer) = emu.user_timers.next(thread, |hwnd, timer| {
        filter.accepts_window(windows, hwnd)
            && (!filter.guest_timers_only || timer.runs_guest_code(windows, hwnd))
    })?;
    let now = emu.tick as u64;
    if timer.deadline > now {
        let deadline = usize::try_from(timer.deadline).ok()?;
        if wait_until.is_some_and(|limit| timer.deadline > limit)
            || (emu.cfg.enable_threading
                && emu
                    .threads
                    .iter()
                    .any(|other| other.id != thread && other.is_runnable(deadline)))
        {
            return None;
        }
    }
    let now = now.max(timer.deadline);
    let period = u64::from(timer.period.max(USER_TIMER_MINIMUM));
    let elapsed = now.saturating_sub(timer.deadline);
    timer.deadline = now.saturating_add(period - elapsed % period);
    let m = PostedMessage {
        hwnd,
        id: WM_TIMER,
        wparam: id,
        lparam: timer.callback,
        time: now as u32,
        point: windows
            .user
            .cursor_position
            .unwrap_or(DEFAULT_CURSOR_POSITION),
    };
    emu.advance_to_guest_tick(now as usize);
    let queue = emu.guest_windows.user.messages.entry(thread).or_default();
    let index = queue.len();
    queue.push(m.clone());
    Some((index, m))
}

pub(super) fn has_dialog_input(emu: &Emu, thread: u64) -> bool {
    emu.guest_windows
        .user
        .messages
        .get(&thread)
        .is_some_and(|queue| !queue.is_empty())
        || MessageFilter::ALL.paint_window(emu, thread).is_some()
        || emu
            .user_timers
            .guest_deadline(thread, &emu.guest_windows)
            .is_some_and(|due| due <= emu.tick as u64)
}

pub(super) fn next_dialog_message(emu: &mut Emu) -> Option<PostedMessage> {
    let thread = emu.current_thread().id;
    let (source, message) = MessageFilter::DIALOG.next(emu, thread, None)?;
    // The outer message pump must still see the quit code.
    if message.id == WM_QUIT {
        return Some(message);
    }
    source.remove(emu, thread);
    emu.guest_windows
        .user
        .message_times
        .insert(thread, message.time);
    Some(message)
}

pub(crate) fn receive(emu: &mut Emu, call: WindowsAbi, peek: bool) -> ApiResult {
    let [output, window, minimum, maximum] = call.args(emu)?;
    let flags = if peek {
        call.arg_u32(emu, 4)?
    } else {
        PM_REMOVE
    };
    let thread = emu.current_thread().id;
    let thread_only = window
        == if emu.cfg.arch.is_64bits() {
            u64::MAX
        } else {
            u32::MAX.into()
        };
    log_api!(
        emu,
        "output={output:#x} hwnd={window:#x} minimum={minimum:#x} maximum={maximum:#x} flags={flags:#x}"
    );
    let failure = if peek { 0 } else { u32::MAX as u64 };
    let msg_size = message_size(emu) as u64;
    let result = if output == 0 || !emu.maps.validate_write_range(output, msg_size) {
        emu.set_last_error(ERROR_NOACCESS);
        failure
    } else if window != 0 && !thread_only && !emu.guest_windows.contains(window) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        failure
    } else {
        let filter = MessageFilter {
            window,
            thread_only,
            minimum,
            maximum,
            include_paint: flags >> 16 == 0 || ((flags >> 16) & QS_PAINT) != 0,
            include_timers: flags >> 16 == 0 || ((flags >> 16) & QS_TIMER) != 0,
            guest_timers_only: false,
        };
        let wait_until = peek.then_some(emu.tick as u64);
        if let Some((source, m)) = filter.next(emu, thread, wait_until) {
            if !write_message(emu, output, &m) {
                emu.set_last_error(ERROR_NOACCESS);
                failure
            } else {
                if flags & PM_REMOVE != 0 {
                    source.remove(emu, thread);
                }
                emu.guest_windows.user.message_times.insert(thread, m.time);
                u64::from(peek || m.id != WM_QUIT)
            }
        } else if peek {
            0
        } else {
            return Ok(ApiExit::Unsupported);
        }
    };
    Ok(ApiExit::Return(result))
}

pub fn GetMessageTime(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let thread = emu.current_thread().id;
    let time = emu
        .guest_windows
        .user
        .message_times
        .get(&thread)
        .copied()
        .unwrap_or(0);
    log_api!(emu, "time={time}");
    Ok(ApiExit::Return(time.into()))
}

pub fn TranslateMessage(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let message = call.arg(emu, 0)?;
    let id = message
        .checked_add(pointer_size(emu))
        .and_then(|p| emu.maps.read_dword(p));
    if id.is_some_and(|id| (WM_KEYFIRST..=WM_KEYLAST).contains(&id)) {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "message={message:#x}");
    Ok(ApiExit::Return(0))
}

pub fn PostQuitMessage(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let exit_code = call.arg_i32(emu, 0)?;
    let thread = emu.current_thread().id;
    log_api!(emu, "exit_code={exit_code}");
    enqueue(emu, thread, 0, WM_QUIT, u64::from(exit_code as u32), 0);
    Ok(ApiExit::Void)
}

const WM_NULL: u32 = 0;
const WM_SETTEXT: u32 = 0x000c;
const WM_GETTEXT: u32 = 0x000d;
const WM_GETTEXTLENGTH: u32 = 0x000e;

pub(super) fn invoke_window_proc(
    emu: &mut Emu,
    api: &str,
    procedure: u64,
    args: [u64; 4],
) -> ApiResult {
    if procedure == 0 {
        return Ok(ApiExit::Unsupported);
    }
    Ok(
        match policy::invoke_callback(emu, "user32", api, procedure, args) {
            Some(value) => ApiExit::Return(value),
            None => ApiExit::Stopped,
        },
    )
}

pub(crate) fn call_window_proc(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let [procedure, hwnd, message, wparam, lparam] = call.args(emu)?;
    let message = message as u32;
    log_api!(
        emu,
        "procedure={procedure:#x} hwnd={hwnd:#x} message={message:#x} wparam={wparam:#x} lparam={lparam:#x}"
    );
    invoke_window_proc(emu, api, procedure, [hwnd, message as u64, wparam, lparam])
}

fn progress_message(emu: &mut Emu, hwnd: u64, id: u32, wparam: u64, lparam: u64) -> ApiExit {
    let bars = &mut emu.guest_windows.user.progress_bars;
    let mut bar = bars.get(&hwnd).copied().unwrap_or_default();
    let result = match id {
        PBM_SETRANGE => bar.set_range(i32::from(lparam as u16), i32::from((lparam >> 16) as u16)),
        PBM_SETRANGE32 => bar.set_range(wparam as i32, lparam as i32),
        PBM_SETPOS => bar.set_position(wparam as i32),
        PBM_DELTAPOS => bar.set_position(bar.position.saturating_add(wparam as i32)),
        PBM_SETSTEP => replace(&mut bar.step, wparam as i32),
        PBM_STEPIT => bar.advance(),
        PBM_SETBARCOLOR | PBM_SETBKCOLOR => {
            let previous = if id == PBM_SETBARCOLOR {
                replace(&mut bar.color, lparam as u32)
            } else {
                replace(&mut bar.background, lparam as u32)
            };
            bars.insert(hwnd, bar);
            return ApiExit::Return(previous as u64);
        }
        PBM_GETBARCOLOR => return ApiExit::Return(bar.color as u64),
        PBM_GETBKCOLOR => return ApiExit::Return(bar.background as u64),
        PBM_GETPOS => return ApiExit::Return(bar.position as u64),
        PBM_GETSTEP => return ApiExit::Return(bar.step as u64),
        PBM_GETRANGE => {
            if lparam != 0 {
                let range = [bar.minimum, bar.maximum].map(i32::to_le_bytes);
                if !emu
                    .maps
                    .validate_write_range(lparam, size_of_val(&range) as u64)
                    || !emu.maps.write_bytes(lparam, range.as_flattened())
                {
                    emu.set_last_error(ERROR_NOACCESS);
                    return ApiExit::Return(0);
                }
            }
            return ApiExit::Return(if wparam != 0 {
                bar.minimum
            } else {
                bar.maximum
            } as u64);
        }
        _ => return ApiExit::Unsupported,
    };
    bars.insert(hwnd, bar);
    ApiExit::Return(result as u64)
}

fn edit_selection(
    emu: &mut Emu,
    hwnd: u64,
    id: u32,
    wparam: u64,
    lparam: u64,
    length: u32,
) -> ApiExit {
    let selection = emu
        .guest_windows
        .user
        .edit_selection
        .entry(hwnd)
        .or_default();
    if id == EM_SETSEL {
        let start = wparam as u32;
        let end = lparam as u32;
        *selection = if start == u32::MAX {
            [selection[1].min(length); 2]
        } else {
            [start.min(length), end.min(length)]
        };
        return ApiExit::Return(0);
    }
    let [anchor, caret] = *selection;
    let start = anchor.min(caret).min(length);
    let end = anchor.max(caret).min(length);
    for (out, value) in [(wparam, start), (lparam, end)] {
        if out != 0 && !emu.maps.write_dword(out, value) {
            emu.set_last_error(ERROR_NOACCESS);
            return ApiExit::Return(u64::MAX);
        }
    }
    if end > u16::MAX as u32 {
        ApiExit::Return(u64::MAX)
    } else {
        ApiExit::Return(((end << 16) | start) as u64)
    }
}

fn replace_selection(
    emu: &mut Emu,
    hwnd: u64,
    encoding: Encoding,
    address: u64,
    plain: bool,
) -> ApiExit {
    let replacement = match encoding.read(emu, address) {
        Ok(units) => units,
        Err(error) => {
            emu.set_last_error(error);
            return ApiExit::Return(0);
        }
    };
    let user = &emu.guest_windows.user;
    let [anchor, caret] = user.edit_selection.get(&hwnd).copied().unwrap_or_default();
    let initial = if plain {
        INITIAL_EDIT_LIMIT
    } else {
        INITIAL_RICH_EDIT_LIMIT
    };
    let limit = user.edit_limits.get(&hwnd).copied().unwrap_or(initial);
    let Some(window) = emu.guest_windows.get_mut(hwnd) else {
        return ApiExit::Return(0);
    };
    let mut text: Vec<_> = window.title.encode_utf16().collect();
    let start = (anchor.min(caret) as usize).min(text.len());
    let end = (anchor.max(caret) as usize).min(text.len());
    let capacity = (limit as usize).saturating_sub(text.len() - (end - start));
    let inserted = capacity.min(replacement.len());
    text.splice(start..end, replacement[..inserted].iter().copied());
    window.title = String::from_utf16_lossy(&text);
    emu.guest_windows
        .user
        .edit_selection
        .insert(hwnd, [(start + inserted) as u32; 2]);
    ApiExit::Return(0)
}

fn character_format(
    emu: &mut Emu,
    hwnd: u64,
    id: u32,
    scope: u64,
    address: u64,
    wide: bool,
) -> ApiExit {
    const CHAR_FORMAT_A: u32 = 60;
    const CHAR_FORMAT_W: u32 = 92;
    const CHAR_FORMAT_2A: u32 = 84;
    const CHAR_FORMAT_2W: u32 = 116;
    const DEFAULT_HEIGHT_TWIPS: u32 = 200;
    const MASK: u32 = CFM_SIZE | CFM_COLOR | CFM_BOLD;
    const MASK_OFFSET: u64 = 4;
    const EFFECTS_OFFSET: u64 = 8;
    let Some(size) = emu.maps.read_dword(address) else {
        return ApiExit::Return(0);
    };
    if !matches!(
        (wide, size),
        (true, CHAR_FORMAT_W | CHAR_FORMAT_2W) | (false, CHAR_FORMAT_A | CHAR_FORMAT_2A)
    ) {
        return ApiExit::Return(0);
    }
    let user = &mut emu.guest_windows.user;
    let [start, end] = user.edit_selection.get(&hwnd).copied().unwrap_or_default();
    if scope != 0 && (scope != SCF_SELECTION || start != end) {
        return ApiExit::Unsupported;
    }
    if id == EM_SETCHARFORMAT {
        if emu.maps.try_read_bytes(address, size as usize).is_none() {
            return ApiExit::Return(0);
        }
        // Only a collapsed selection changes the insertion style without
        // requiring a full run of character formatting for existing text.
        if scope != SCF_SELECTION || emu.maps.read_dword(address + MASK_OFFSET) != Some(CFM_BOLD) {
            return ApiExit::Unsupported;
        }
        let Some(effects) = emu.maps.read_dword(address + EFFECTS_OFFSET) else {
            return ApiExit::Return(0);
        };
        user.edit_bold.insert(hwnd, effects & CFE_BOLD != 0);
        return ApiExit::Return(1);
    }
    let mut effects = CFE_AUTOCOLOR;
    if scope == SCF_SELECTION && user.edit_bold.get(&hwnd) == Some(&true) {
        effects |= CFE_BOLD;
    }
    let mut buffer = [0; CHAR_FORMAT_2W as usize];
    for (field, value) in
        buffer
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([size, MASK, effects, DEFAULT_HEIGHT_TWIPS])
    {
        *field = value.to_le_bytes();
    }
    if emu.maps.write_bytes(address, &buffer[..size as usize]) {
        ApiExit::Return(MASK as u64)
    } else {
        ApiExit::Return(0)
    }
}

pub(super) fn control_message(
    emu: &mut Emu,
    api: &str,
    hwnd: u64,
    id: u32,
    wparam: u64,
    lparam: u64,
    wide: bool,
) -> Option<ApiExit> {
    let control = emu.guest_windows.get_mut(hwnd)?;
    if control.dialog.is_some()
        && (id == WM_NEXTDLGCTL || (WM_USER..=u16::MAX as u32).contains(&id))
    {
        return Some(dialogs::dialog_message(emu, api, hwnd, id, wparam, lparam));
    }
    match id {
        WM_SETFONT | WM_GETFONT
            if control.style & WS_CHILD != 0 || control.class.eq_ignore_ascii_case("Static") =>
        {
            let fonts = &mut emu.guest_windows.user.control_fonts;
            if id == WM_GETFONT {
                return Some(ApiExit::Return(
                    fonts.get(&hwnd).copied().unwrap_or_default(),
                ));
            }
            if wparam == 0 {
                fonts.remove(&hwnd);
            } else {
                fonts.insert(hwnd, wparam);
            }
            if lparam as u16 != 0 {
                paint::redraw_control(emu, hwnd);
            }
            Some(ApiExit::Return(0))
        }
        EM_SETSEL | EM_GETSEL | EM_REPLACESEL | EM_SETLIMITTEXT | EM_GETLIMITTEXT
        | EM_EXLIMITTEXT | EM_GETCHARFORMAT | EM_SETCHARFORMAT | EM_SETBKGNDCOLOR
            if control.class.eq_ignore_ascii_case("Edit")
                || RICH_EDIT_CLASSES
                    .iter()
                    .any(|name| control.class.eq_ignore_ascii_case(name)) =>
        {
            if matches!(id, EM_SETSEL | EM_GETSEL) {
                let length = control.title.encode_utf16().count() as u32;
                return Some(edit_selection(emu, hwnd, id, wparam, lparam, length));
            }
            let plain = control.class.eq_ignore_ascii_case("Edit");
            if id == EM_REPLACESEL {
                return Some(replace_selection(
                    emu,
                    hwnd,
                    Encoding::from_wide(wide),
                    lparam,
                    plain,
                ));
            }
            let multiline = control.style & ES_MULTILINE != 0;
            // These private Rich Edit messages fall through to DefWindowProc on standard EDIT.
            if plain
                && matches!(
                    id,
                    EM_EXLIMITTEXT | EM_GETCHARFORMAT | EM_SETCHARFORMAT | EM_SETBKGNDCOLOR
                )
            {
                return Some(ApiExit::Return(0));
            }
            if matches!(id, EM_GETCHARFORMAT | EM_SETCHARFORMAT) {
                return Some(character_format(emu, hwnd, id, wparam, lparam, wide));
            }
            if id == EM_SETBKGNDCOLOR {
                let colors = &mut emu.guest_windows.user.edit_backgrounds;
                let previous = if wparam == 0 {
                    colors.insert(hwnd, lparam as u32)
                } else {
                    colors.remove(&hwnd)
                };
                return Some(ApiExit::Return(previous.unwrap_or(WINDOW_BACKGROUND) as u64));
            }
            let limits = &mut emu.guest_windows.user.edit_limits;
            if id == EM_GETLIMITTEXT {
                let initial = if plain {
                    INITIAL_EDIT_LIMIT
                } else {
                    INITIAL_RICH_EDIT_LIMIT
                };
                let limit = limits.get(&hwnd).copied().unwrap_or(initial);
                return Some(ApiExit::Return(limit as u64));
            }
            let requested = if id == EM_EXLIMITTEXT { lparam } else { wparam } as u32;
            let limit = match (requested, plain, multiline) {
                (0, false, _) => RESET_RICH_EDIT_LIMIT,
                (0, true, true) => u32::MAX,
                (0, true, false) => RESET_SINGLE_LINE_EDIT_LIMIT,
                _ => requested,
            };
            limits.insert(hwnd, limit);
            Some(ApiExit::Return(plain as u64))
        }
        STM_SETICON | STM_GETICON | STM_SETIMAGE | STM_GETIMAGE
            if control.class.eq_ignore_ascii_case("Static") =>
        {
            let (kind, image) = match id {
                STM_SETICON | STM_GETICON => (IMAGE_ICON, wparam),
                _ => (wparam as u32, lparam),
            };
            if !matches!(kind, IMAGE_BITMAP | IMAGE_ICON | IMAGE_CURSOR) {
                return Some(ApiExit::Unsupported);
            }
            let images = &mut emu.guest_windows.user.static_images;
            let previous = images
                .get(&hwnd)
                .filter(|(stored, _)| *stored == kind)
                .map_or(0, |(_, handle)| *handle);
            if matches!(id, STM_SETICON | STM_SETIMAGE) {
                if image == 0 {
                    images.remove(&hwnd);
                } else {
                    images.insert(hwnd, (kind, image));
                }
            }
            Some(ApiExit::Return(previous))
        }
        BM_SETSTYLE if control.class.eq_ignore_ascii_case("Button") => {
            control.style = (control.style & !BS_TYPEMASK) | (wparam as u32 & BS_TYPEMASK);
            Some(ApiExit::Return(0))
        }
        PBM_SETRANGE..=PBM_GETBARCOLOR | PBM_SETBKCOLOR
            if control.class.eq_ignore_ascii_case("msctls_progress32") =>
        {
            Some(progress_message(emu, hwnd, id, wparam, lparam))
        }
        LVM_FIRST.. if control.class.eq_ignore_ascii_case("SysListView32") => {
            Some(list_view::message(emu, hwnd, id, wparam, lparam))
        }
        _ => None,
    }
}

pub(crate) fn default_message(
    emu: &mut Emu,
    call: WindowsAbi,
    api: &str,
    wide: bool,
    default_proc: bool,
) -> ApiResult {
    let args = call.args(emu)?;
    deliver_message(emu, api, wide, default_proc, args)
}

pub(crate) fn send_dialog_item(
    emu: &mut Emu,
    call: WindowsAbi,
    api: &str,
    wide: bool,
) -> ApiResult {
    let [dialog, control, id, wparam, lparam] = call.args(emu)?;
    let hwnd = emu.guest_windows.control(dialog, control as u32);
    log_api!(
        emu,
        "dialog={dialog:#x} control_id={} hwnd={hwnd:#x}",
        control as u32
    );
    if hwnd == 0 {
        emu.set_last_error(if emu.guest_windows.contains(dialog) {
            ERROR_CONTROL_ID_NOT_FOUND
        } else {
            ERROR_INVALID_WINDOW_HANDLE
        });
        return Ok(ApiExit::Return(0));
    }
    deliver_message(emu, api, wide, false, [hwnd, id, wparam, lparam])
}

fn deliver_message(
    emu: &mut Emu,
    api: &str,
    wide: bool,
    default_proc: bool,
    [hwnd, id, wparam, lparam]: [u64; 4],
) -> ApiResult {
    let id = id as u32;
    log_api!(
        emu,
        "hwnd={hwnd:#x} class={:?} message={id:#x} wparam={wparam:#x} lparam={lparam:#x}",
        emu.guest_windows.get(hwnd).map(|w| w.class.as_str())
    );
    let encoding = Encoding::from_wide(wide);
    let result = if !emu.guest_windows.contains(hwnd) {
        Err(ERROR_INVALID_WINDOW_HANDLE)
    } else if !default_proc
        && let Some(procedure) = emu.guest_windows.get(hwnd).and_then(|w| w.window_procedure)
    {
        return invoke_window_proc(emu, api, procedure, [hwnd, id as u64, wparam, lparam]);
    } else if !default_proc
        && let Some(exit) = control_message(emu, api, hwnd, id, wparam, lparam, wide)
    {
        return Ok(exit);
    } else if let Some(result) = paint::default_paint(emu, hwnd, id) {
        return Ok(ApiExit::Return(result));
    } else {
        match id {
            WM_GETICON | WM_SETICON => {
                let index = match wparam {
                    ICON_SMALL => 0,
                    ICON_BIG => 1,
                    ICON_SMALL2 if id == WM_GETICON => 0,
                    _ => return Ok(ApiExit::Unsupported),
                };
                let icons = emu.guest_windows.user.window_icons.entry(hwnd).or_default();
                let previous = icons[index];
                if id == WM_SETICON {
                    icons[index] = lparam;
                }
                return Ok(ApiExit::Return(previous));
            }
            WM_NULL | WM_SETFONT | WM_GETFONT => Ok(0),
            WM_GETTEXTLENGTH => {
                window_text(emu, hwnd, encoding, false).map(|s| s.len() / encoding.width())
            }
            WM_GETTEXT => copy_text(emu, hwnd, encoding, false, lparam, wparam as i32),
            WM_SETTEXT => {
                let value = if lparam == 0 {
                    Ok(Vec::new())
                } else {
                    encoding.read(emu, lparam)
                };
                value.and_then(|s| {
                    emu.guest_windows.user.edit_bold.remove(&hwnd);
                    emu.guest_windows.user.edit_selection.remove(&hwnd);
                    emu.guest_windows
                        .get_mut(hwnd)
                        .map(|w| {
                            w.title = String::from_utf16_lossy(&s);
                            1
                        })
                        .ok_or(ERROR_INVALID_WINDOW_HANDLE)
                })
            }
            _ => {
                return Ok(ApiExit::Unsupported);
            }
        }
    };
    let value = result.unwrap_or_else(|e| {
        emu.set_last_error(e);
        0
    });
    Ok(ApiExit::Return(value as u64))
}

pub fn WaitMessage(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let thread = emu.current_thread().id;
    if emu
        .guest_windows
        .user
        .messages
        .get(&thread)
        .is_none_or(Vec::is_empty)
        && MessageFilter::ALL.paint_window(emu, thread).is_none()
        && materialize_timer(emu, thread, &MessageFilter::ALL, None).is_none()
    {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "thread={thread}");
    Ok(ApiExit::Return(1))
}

fn wait_for_input(emu: &mut Emu, count: u32, timeout: u32, mask: u32) -> u64 {
    // Mixed waits still need a joint check of the message queue and kernel objects.
    if count != 0 {
        return WAIT_TIMEOUT;
    }
    let thread = emu.current_thread().id;
    if mask & QS_PAINT != 0 && MessageFilter::ALL.paint_window(emu, thread).is_some() {
        return WAIT_OBJECT_0;
    }
    let input = &emu.guest_windows.user;
    if input.messages.get(&thread).is_some_and(|queue| {
        queue.iter().any(|message| match message.id {
            WM_TIMER => mask & QS_TIMER != 0,
            _ => mask & (QS_POSTMESSAGE | QS_ALLPOSTMESSAGE) != 0,
        })
    }) {
        return WAIT_OBJECT_0;
    }

    let deadline = (timeout != INFINITE).then(|| (emu.tick as u64).saturating_add(timeout as u64));
    if mask & QS_TIMER != 0
        && materialize_timer(emu, thread, &MessageFilter::ALL, deadline).is_some()
    {
        return WAIT_OBJECT_0;
    }
    if let Some(deadline) = deadline
        && (!emu.cfg.enable_threading || emu.threads.len() == 1)
    {
        emu.advance_to_guest_tick(deadline as usize);
    }
    WAIT_TIMEOUT
}

pub fn MsgWaitForMultipleObjects(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [count, handles, wait_all, timeout, mask] = call.args(emu)?;
    log_api!(
        emu,
        "count={count} handles={handles:#x} wait_all={wait_all} timeout={timeout} mask={mask:#x}"
    );
    let result = wait_for_input(emu, count as u32, timeout as u32, mask as u32);
    Ok(ApiExit::Return(result))
}

pub fn MsgWaitForMultipleObjectsEx(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [count, handles, timeout, mask, flags] = call.args(emu)?;
    log_api!(
        emu,
        "count={count} handles={handles:#x} timeout={timeout} mask={mask:#x} flags={flags:#x}"
    );
    let result = wait_for_input(emu, count as u32, timeout as u32, mask as u32);
    Ok(ApiExit::Return(result))
}

pub(crate) fn message_beep(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let kind = call.arg_u32(emu, 0)?;
    // The guest requests an asynchronous system sound. Keep the notification in the trace.
    log_api!(emu, "type={kind:#x}");
    Ok(ApiExit::Return(1))
}
