use crate::winapi::catalog::windows_exports;
use crate::winapi::libraries::user32::messages;

windows_exports! {
    User32, EXPORTS, {
        RegisterClipboardFormatA => messages::register_user_name(false),
        RegisterClipboardFormatW => messages::register_user_name(true),
    } unsupported {
        "AddClipboardFormatListener",
        "ChangeClipboardChain",
        "CheckProcessForClipboardAccess",
        "CloseClipboard",
        "CountClipboardFormats",
        "EmptyClipboard",
        "EnumClipboardFormats",
        "GetClipboardAccessToken",
        "GetClipboardData",
        "GetClipboardFormatNameA",
        "GetClipboardFormatNameW",
        "GetClipboardMetadata",
        "GetClipboardOwner",
        "GetClipboardSequenceNumber",
        "GetClipboardViewer",
        "GetOpenClipboardWindow",
        "GetPriorityClipboardFormat",
        "IsClipboardFormatAvailable",
        "OpenClipboard",
        "RemoveClipboardFormatListener",
        "SetClipboardData",
        "SetClipboardViewer",
    }
}
