use crate::winapi::catalog::windows_exports;

windows_exports! {
    UrlMon, EXPORTS, unsupported {
        "URLDownloadToFileA",
        "URLDownloadToFileW",
    }
}
