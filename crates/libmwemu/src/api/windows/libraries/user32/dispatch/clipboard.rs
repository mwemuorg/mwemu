use crate::winapi::catalog::windows_exports;

windows_exports! {
    User32, EXPORTS, unsupported {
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
        "RegisterClipboardFormatA",
        "RegisterClipboardFormatW",
        "RemoveClipboardFormatListener",
        "SetClipboardData",
        "SetClipboardViewer",
    }
}
