pub const ICC_LISTVIEW_CLASSES: u32 = 0x0001;
pub const ICC_TREEVIEW_CLASSES: u32 = 0x0002;
pub const ICC_BAR_CLASSES: u32 = 0x0004;
pub const ICC_TAB_CLASSES: u32 = 0x0008;
pub const ICC_UPDOWN_CLASS: u32 = 0x0010;
pub const ICC_PROGRESS_CLASS: u32 = 0x0020;
pub const ICC_HOTKEY_CLASS: u32 = 0x0040;
pub const ICC_ANIMATE_CLASS: u32 = 0x0080;
pub const ICC_WIN95_CLASSES: u32 = 0x00ff;
pub const ICC_DATE_CLASSES: u32 = 0x0100;
pub const ICC_USEREX_CLASSES: u32 = 0x0200;
pub const ICC_COOL_CLASSES: u32 = 0x0400;
pub const ICC_INTERNET_CLASSES: u32 = 0x0800;
pub const ICC_PAGESCROLLER_CLASS: u32 = 0x1000;
pub const ICC_NATIVEFNTCTL_CLASS: u32 = 0x2000;
pub const ICC_STANDARD_CLASSES: u32 = 0x4000;
pub const ICC_LINK_CLASS: u32 = 0x8000;

pub const STAP_ALLOW_NONCLIENT: u32 = 0x1;
pub const STAP_ALLOW_CONTROLS: u32 = 0x2;
pub const STAP_ALLOW_WEBCONTENT: u32 = 0x4;

pub const DESKTOP_WINDOW: u64 = 0x0001_0000;

pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_DISABLED: u32 = 0x0800_0000;

pub const GWL_STYLE: i32 = -16;
pub const GWL_EXSTYLE: i32 = -20;
pub const GWLP_HINSTANCE: i32 = -6;
pub const GWLP_ID: i32 = -12;
pub const GWLP_USERDATA: i32 = -21;

pub const WM_QUIT: u32 = 0x0012;
pub const WM_KEYFIRST: u32 = 0x0100;
pub const WM_KEYLAST: u32 = 0x0109;
pub const WM_TIMER: u32 = 0x0113;
pub const WM_APP: u32 = 0x8000;

pub const PM_REMOVE: u32 = 1;
pub const QS_POSTMESSAGE: u32 = 0x0008;
pub const QS_TIMER: u32 = 0x0010;
pub const QS_ALLPOSTMESSAGE: u32 = 0x0100;

pub const USER_TIMER_MINIMUM: u32 = 10;
pub const USER_TIMER_MAXIMUM: u32 = 0x7fff_ffff;
