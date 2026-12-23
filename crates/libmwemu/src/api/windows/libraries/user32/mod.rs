pub(crate) mod dispatch;

mod get_async_key_state;
pub(crate) use get_async_key_state::GetAsyncKeyState;

pub(crate) mod bitmaps;
pub(crate) mod rectangles;
pub use rectangles::{CopyRect, EqualRect, IsRectEmpty, PtInRect, SetRect, SetRectEmpty};

pub(crate) mod window_text;

pub(crate) mod enumerate_windows;

pub(crate) mod window_classes;
pub use window_classes::DestroyWindow;

pub(crate) mod window_relations;
pub use window_relations::{
    EnableWindow, GetDlgCtrlID, GetDlgItem, GetParent, GetWindowThreadProcessId, IsChild, IsWindow,
    IsWindowEnabled, IsWindowUnicode, SetParent,
};

pub(crate) mod char_conversion;

pub(crate) mod input_state;
pub(crate) use input_state::{
    BlockInput, GetKeyState, GetKeyboardState, IsGUIThread, IsProcessDPIAware, SetKeyboardState,
    SetProcessDPIAware, WaitForInputIdle,
};

pub(crate) mod timers;
pub use timers::{KillTimer, SetTimer};

mod list_view;
pub(crate) mod messages;
pub(crate) mod paint;
pub(crate) use messages::registered_message;
pub use messages::{
    GetMessageTime, MsgWaitForMultipleObjects, MsgWaitForMultipleObjectsEx, PostQuitMessage,
    TranslateMessage, WaitMessage,
};

pub(crate) mod window_state;
pub use window_state::{
    GetDesktopWindow, GetFocus, GetForegroundWindow, GetTopWindow, IsWindowVisible, SetFocus,
    SetForegroundWindow, SetWindowPos,
};

pub(crate) mod dialogs;

pub(crate) mod display_profile;
pub use display_profile::{
    EnumDisplayMonitors, GetCaretBlinkTime, GetDoubleClickTime, GetKeyboardLayout, GetKeyboardType,
    GetSysColor, GetSystemMetrics,
};

pub(crate) mod user_objects;
pub use user_objects::{
    CopyIcon, DestroyMenu, GetCursor, GetMenu, GetMenuItemCount, GetProcessWindowStation,
    GetSubMenu, OpenInputDesktop, SetCursor, SetCursorPos, ShowCursor,
};

pub(crate) mod input_text;
