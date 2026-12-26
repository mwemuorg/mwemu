use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::winapi::libraries::user32::paint::PaintState;
use crate::windows::constants::controls::{CLR_DEFAULT, HWND_BOTTOM, HWND_TOP, WS_POPUP};

const FIRST_CLASS_ATOM: u16 = 0xc001;
const FIRST_HWND: u64 = 0x0001_0010;
const HWND_STEP: u64 = 0x10;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct MenuItem {
    pub id: u32,
    pub state: u32,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct ProgressBar {
    pub minimum: i32,
    pub maximum: i32,
    pub position: i32,
    pub step: i32,
    pub color: u32,
    pub background: u32,
}

impl Default for ProgressBar {
    fn default() -> Self {
        Self {
            minimum: 0,
            maximum: 100,
            position: 0,
            step: 10,
            color: CLR_DEFAULT,
            background: CLR_DEFAULT,
        }
    }
}

impl ProgressBar {
    pub fn set_range(&mut self, minimum: i32, maximum: i32) -> i32 {
        let previous = (self.maximum << 16) | (self.minimum & u16::MAX as i32);
        self.minimum = minimum;
        self.maximum = maximum;
        self.set_position(self.position);
        previous
    }

    pub fn set_position(&mut self, position: i32) -> i32 {
        let previous = self.position;
        self.position = position.min(self.maximum).max(self.minimum);
        previous
    }

    pub fn advance(&mut self) -> i32 {
        let low = self.minimum as i64;
        let high = self.maximum as i64;
        let next = self.position as i64 + self.step as i64;
        // STEPIT wraps at the ends. SETPOS and DELTAPOS stop at the nearest end.
        let position = if high <= low {
            low
        } else if next > high {
            low + (next - high) % (high - low)
        } else if next < low {
            high - (low - next) % (high - low)
        } else {
            next
        };
        self.set_position(position as i32)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ListColumn {
    pub format: u32,
    pub width: u32,
    pub subitem: u32,
    pub text: Vec<u16>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ListView {
    pub background: Option<u32>,
    pub text_color: Option<u32>,
    pub text_background: Option<u32>,
    pub virtual_items: u32,
    pub columns: Vec<ListColumn>,
    pub text_units: usize,
    pub extended_style: u32,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Dialog {
    pub procedure: Option<u64>,
    pub default_id: Option<u16>,
    pub message_result: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Window {
    pub style: u32,
    pub extended_style: u32,
    pub instance: u64,
    pub user_data: u64,
    pub window_procedure: Option<u64>,
    pub dialog: Option<Dialog>,
    pub parent: u64,
    pub owner: u64,
    pub class: String,
    pub title: String,
    pub thread: u64,
    pub process: u32,
    pub control_id: u64,
    pub wide: bool,
    pub enabled: bool,
    pub bounds: [i32; 4],
    pub menu: u64,
}

impl Window {
    pub fn parent_or_owner(&self) -> u64 {
        if self.parent != 0 {
            self.parent
        } else {
            self.owner
        }
    }

    pub fn reported_parent(&self) -> u64 {
        if self.style & WS_POPUP != 0 {
            self.owner
        } else {
            self.parent
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PostedMessage {
    pub hwnd: u64,
    pub id: u32,
    pub wparam: u64,
    pub lparam: u64,
    pub time: u32,
    pub point: [i32; 2],
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct GdiPlusImage {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pixels: u64,
    pub stream: u64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct UserState {
    pub paints: BTreeMap<u64, PaintState>,
    pub messages: BTreeMap<u64, Vec<PostedMessage>>,
    pub message_times: BTreeMap<u64, u32>,
    pub focus: BTreeMap<u64, u64>,
    pub active: BTreeMap<u64, u64>,
    pub foreground: u64,
    pub message_box_responses: VecDeque<u64>,
    pub dialog_buttons: VecDeque<(u16, String)>,
    pub input_blocked_by: Option<u64>,
    pub cursor: u64,
    pub cursor_position: Option<[i32; 2]>,
    pub cursor_count: BTreeMap<u64, i32>,
    pub process_ui_languages: Vec<u16>,
    pub dpi_aware: bool,
    pub gui_threads: BTreeSet<u64>,
    pub gdiplus_tokens: BTreeSet<u64>,
    pub images: BTreeMap<u64, GdiPlusImage>,
    pub progress_bars: BTreeMap<u64, ProgressBar>,
    pub list_views: BTreeMap<u64, ListView>,
    pub control_fonts: BTreeMap<u64, u64>,
    pub window_icons: BTreeMap<u64, [u64; 2]>,
    pub edit_bold: BTreeMap<u64, bool>,
    pub edit_selection: BTreeMap<u64, [u32; 2]>,
    pub edit_limits: BTreeMap<u64, u32>,
    pub edit_backgrounds: BTreeMap<u64, u32>,
    pub static_images: BTreeMap<u64, (u32, u64)>,
    pub modal_results: BTreeMap<u64, Option<u64>>,
    pub menus: BTreeMap<u64, Vec<MenuItem>>,
    pub system_menus: BTreeMap<u64, u64>,
    pub accelerators: BTreeMap<u64, u64>,
    pub objects: BTreeMap<u64, (String, bool)>,
    pub last_object: u64,
}

impl UserState {
    pub fn reset_system_menu(&mut self, hwnd: u64) {
        if let Some(menu) = self.system_menus.remove(&hwnd) {
            self.menus.remove(&menu);
        }
    }

    pub fn allocate(&mut self) -> Option<u64> {
        const FIRST_USER_OBJECT: u64 = 0x4000_0000;
        self.last_object = self.last_object.max(FIRST_USER_OBJECT).checked_add(1)?;
        Some(self.last_object)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WindowClass {
    pub procedure: u64,
    pub name: String,
    pub wide: bool,
    pub instance: u64,
    // Preserve the guest's WNDCLASSEX layout even after the registration buffer is reused.
    pub descriptor: Vec<u8>,
    pub extra: Vec<u8>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct WindowTable {
    classes: BTreeMap<u16, WindowClass>,
    builtin_classes: BTreeMap<String, WindowClass>,
    windows: BTreeMap<u64, Window>,
    last_window: u64,
    z_order: Vec<u64>,
    pub user: UserState,
}

pub(crate) enum UnregisterError {
    NotRegistered,
    HasWindows,
}

impl WindowTable {
    pub fn contains(&self, hwnd: u64) -> bool {
        self.windows.contains_key(&hwnd)
    }

    pub fn get(&self, hwnd: u64) -> Option<&Window> {
        self.windows.get(&hwnd)
    }

    pub fn get_mut(&mut self, hwnd: u64) -> Option<&mut Window> {
        self.windows.get_mut(&hwnd)
    }

    pub fn register_class(&mut self, class: WindowClass) -> Option<u16> {
        if self
            .classes
            .values()
            .any(|s| s.name.eq_ignore_ascii_case(&class.name))
        {
            return None;
        }
        let atom = (FIRST_CLASS_ATOM..=u16::MAX).find(|key| !self.classes.contains_key(key))?;
        self.classes.insert(atom, class);
        Some(atom)
    }

    pub fn unregister_class(&mut self, name: &str) -> Result<(), UnregisterError> {
        let atom = self
            .classes
            .iter()
            .find(|(_, s)| s.name.eq_ignore_ascii_case(name))
            .map(|(atom, _)| *atom)
            .ok_or(UnregisterError::NotRegistered)?;
        if self
            .windows
            .values()
            .any(|w| w.class.eq_ignore_ascii_case(name))
        {
            return Err(UnregisterError::HasWindows);
        }
        self.classes.remove(&atom);
        Ok(())
    }

    pub fn class_name(&self, atom: u16) -> Option<&str> {
        self.classes.get(&atom).map(|class| class.name.as_str())
    }

    pub fn class_info(&self, name: &str, instance: u64) -> Option<&WindowClass> {
        self.classes.values().find(|class| {
            class.name.eq_ignore_ascii_case(name) && (instance == 0 || class.instance == instance)
        })
    }

    pub fn class_for_window(&mut self, hwnd: u64, size: usize) -> Option<(u16, &mut WindowClass)> {
        let window = self.windows.get(&hwnd)?;
        if let Some((&atom, class)) = self
            .classes
            .iter_mut()
            .find(|(_, class)| class.name.eq_ignore_ascii_case(&window.class))
        {
            return Some((atom, class));
        }
        // Dialogs and system controls also share class data without a guest RegisterClass call.
        let class = self
            .builtin_classes
            .entry(window.class.to_ascii_lowercase())
            .or_insert_with(|| WindowClass {
                name: window.class.clone(),
                instance: 0,
                wide: window.wide,
                procedure: 0,
                descriptor: vec![0; size],
                extra: Vec::new(),
            });
        Some((0, class))
    }

    pub fn insert(&mut self, window: Window) -> Option<u64> {
        let hwnd = if self.last_window == 0 {
            FIRST_HWND
        } else {
            self.last_window.checked_add(HWND_STEP)?
        };
        self.user.gui_threads.insert(window.thread);
        self.windows.insert(hwnd, window);
        self.z_order.push(hwnd);
        self.last_window = hwnd;
        Some(hwnd)
    }

    pub fn active(&self, thread: u64) -> u64 {
        self.user.active.get(&thread).copied().unwrap_or(0)
    }

    pub fn activate(&mut self, thread: u64, hwnd: u64) -> Option<u64> {
        let old = self.active(thread);
        if hwnd == 0 {
            self.user.active.remove(&thread);
        } else {
            let window = self.get(hwnd)?;
            if window.thread != thread || !window.enabled || window.parent != 0 {
                return None;
            }
            self.user.active.insert(thread, hwnd);
        }
        if old != 0 && self.user.foreground == old {
            self.user.foreground = hwnd;
        }
        Some(old)
    }

    pub fn top_level(&self, mut hwnd: u64) -> Option<u64> {
        loop {
            let parent = self.get(hwnd)?.parent;
            if parent == 0 {
                return Some(hwnd);
            }
            hwnd = parent;
        }
    }

    pub fn root_owner(&self, mut hwnd: u64) -> Option<u64> {
        loop {
            let parent = self.get(hwnd)?.reported_parent();
            if parent == 0 {
                return Some(hwnd);
            }
            hwnd = parent;
        }
    }

    pub fn depends_on(&self, mut hwnd: u64, ancestor: u64) -> bool {
        while let Some(window) = self.get(hwnd) {
            if hwnd == ancestor {
                return true;
            }
            hwnd = window.parent_or_owner();
        }
        false
    }

    pub fn is_child(&self, ancestor: u64, mut hwnd: u64) -> bool {
        if ancestor == 0 {
            return false;
        }
        while let Some(window) = self.get(hwnd) {
            hwnd = window.parent;
            if hwnd == ancestor {
                return true;
            }
        }
        false
    }

    pub(crate) fn position_after(&mut self, hwnd: u64, after: u64) -> bool {
        if after == hwnd {
            return true;
        }
        let Some(old) = self.z_order.iter().position(|&id| id == hwnd) else {
            return false;
        };
        let position = match after {
            HWND_TOP => 0,
            HWND_BOTTOM => self.z_order.len(),
            sibling => {
                if self.get(hwnd).map(|w| w.parent) != self.get(sibling).map(|w| w.parent) {
                    return false;
                }
                let Some(i) = self.z_order.iter().position(|&id| id == sibling) else {
                    return false;
                };
                i + 1
            }
        };
        self.z_order.remove(old);
        self.z_order
            .insert(position - usize::from(old < position), hwnd);
        true
    }

    pub fn children(&self, parent: u64) -> impl DoubleEndedIterator<Item = (u64, &Window)> + Clone {
        self.z_order.iter().filter_map(move |&hwnd| {
            let w = self.windows.get(&hwnd)?;
            (w.parent == parent).then_some((hwnd, w))
        })
    }

    pub fn children_mut(&mut self, parent: u64) -> impl Iterator<Item = (u64, &mut Window)> {
        self.windows
            .iter_mut()
            .filter_map(move |(&h, w)| (w.parent == parent).then_some((h, w)))
    }

    pub fn control(&self, parent: u64, id: u32) -> u64 {
        if !self.contains(parent) {
            return 0;
        }
        self.children(parent)
            .find(|(_, w)| w.control_id as u32 == id)
            .map_or(0, |(hwnd, _)| hwnd)
    }

    pub fn enumerate(&self, parent: u64) -> Vec<u64> {
        if parent == 0 {
            return self.children(0).map(|(h, _)| h).collect();
        }
        let mut list = Vec::new();
        let mut parents = vec![parent];
        while let Some(next) = parents.pop() {
            for (h, _) in self.children(next) {
                list.push(h);
                parents.push(h);
            }
        }
        list
    }

    pub fn destroy(&mut self, hwnd: u64) -> bool {
        if !self.contains(hwnd) {
            return false;
        }
        // Destruction follows ownership as well as parentage. Child enumeration must not.
        let mut dependents = BTreeMap::<u64, Vec<u64>>::new();
        for (&handle, window) in &self.windows {
            let parent = window.parent_or_owner();
            if parent != 0 {
                dependents.entry(parent).or_default().push(handle);
            }
        }
        let mut pending = vec![hwnd];
        while let Some(handle) = pending.pop() {
            if let Some(children) = dependents.remove(&handle) {
                pending.extend(children);
            }
            self.windows.remove(&handle);
            self.user.paints.remove(&handle);
            self.user.progress_bars.remove(&handle);
            self.user.list_views.remove(&handle);
            self.user.control_fonts.remove(&handle);
            self.user.window_icons.remove(&handle);
            self.user.static_images.remove(&handle);
            self.user.edit_bold.remove(&handle);
            self.user.edit_selection.remove(&handle);
            self.user.edit_limits.remove(&handle);
            self.user.edit_backgrounds.remove(&handle);
            self.user.modal_results.remove(&handle);
            self.user.reset_system_menu(handle);
        }
        self.z_order.retain(|id| self.windows.contains_key(id));
        self.user
            .focus
            .retain(|_, id| self.windows.contains_key(id));
        self.user
            .active
            .retain(|_, id| self.windows.contains_key(id));
        if !self.windows.contains_key(&self.user.foreground) {
            self.user.foreground = 0;
        }
        true
    }

    pub fn find(&self, parent: u64, after: u64, class: Option<&str>, title: Option<&str>) -> u64 {
        if after != 0 && self.get(after).is_none_or(|w| w.parent != parent) {
            return 0;
        }
        self.windows
            .iter()
            .find(|(h, w)| {
                **h > after
                    && w.parent == parent
                    && class.is_none_or(|s| w.class.eq_ignore_ascii_case(s))
                    && title.is_none_or(|s| w.title.eq_ignore_ascii_case(s))
            })
            .map_or(0, |(&h, _)| h)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct UserTimer {
    pub thread: u64,
    pub deadline: u64,
    pub period: u32,
    pub callback: u64,
}

impl UserTimer {
    /// False when dispatching the timer message reaches no guest procedure.
    pub fn runs_guest_code(&self, windows: &WindowTable, hwnd: u64) -> bool {
        self.callback != 0
            || windows.get(hwnd).is_some_and(|window| {
                window.window_procedure.is_some()
                    || window
                        .dialog
                        .is_some_and(|dialog| dialog.procedure.is_some())
            })
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct TimerTable {
    pub(crate) period_requests: BTreeMap<u32, u32>,
    timers: BTreeMap<(u64, u64), UserTimer>,
    last_id: u32,
}

impl TimerTable {
    pub fn set(&mut self, hwnd: u64, requested: u64, timer: UserTimer) -> Option<u64> {
        let id = if hwnd != 0 || self.timers.contains_key(&(hwnd, requested)) {
            requested
        } else {
            // Windows chooses an ID when a thread timer does not replace an existing timer.
            let first = self.last_id.wrapping_add(1).max(1);
            let mut id = first;
            while self.timers.contains_key(&(0, u64::from(id))) {
                id = id.wrapping_add(1).max(1);
                if id == first {
                    return None;
                }
            }
            self.last_id = id;
            u64::from(id)
        };
        self.timers.insert((hwnd, id), timer);
        Some(id.max(1))
    }

    pub fn kill(&mut self, hwnd: u64, id: u64) -> bool {
        self.timers.remove(&(hwnd, id)).is_some()
    }

    /// Earliest deadline among the timers whose message runs guest code.
    pub fn guest_deadline(&self, thread: u64, windows: &WindowTable) -> Option<u64> {
        self.timers
            .iter()
            .filter(|((hwnd, _), timer)| {
                timer.thread == thread && timer.runs_guest_code(windows, *hwnd)
            })
            .map(|(_, timer)| timer.deadline)
            .min()
    }

    pub fn next(
        &mut self,
        thread: u64,
        accepts: impl Fn(u64, &UserTimer) -> bool,
    ) -> Option<((u64, u64), &mut UserTimer)> {
        self.timers
            .iter_mut()
            .filter(|((hwnd, _), timer)| timer.thread == thread && accepts(*hwnd, timer))
            .min_by_key(|(_, timer)| timer.deadline)
            .map(|(key, timer)| (*key, timer))
    }

    pub fn has_callback(&self, callback: u64) -> bool {
        self.timers.values().any(|timer| timer.callback == callback)
    }

    pub fn remove_thread(&mut self, thread: u64) {
        self.timers.retain(|_, timer| timer.thread != thread);
    }

    pub fn remove_destroyed_windows(&mut self, windows: &WindowTable) {
        self.timers
            .retain(|(hwnd, _), _| *hwnd == 0 || windows.contains(*hwnd));
    }
}
