use crate::emu::object_handle::internet::InternetLibrary;
use crate::winapi::catalog::windows_exports;
use crate::winapi::environment_store::Encoding;
use crate::winapi::libraries::http;

windows_exports! {
    WinHttp, EXPORTS, {
        WinHttpOpen => http::session(InternetLibrary::WinHttp, Encoding::Wide),
        WinHttpConnect => http::open_connection(InternetLibrary::WinHttp, Encoding::Wide),
        WinHttpOpenRequest => http::request(InternetLibrary::WinHttp, Encoding::Wide),
        WinHttpCloseHandle => http::close(InternetLibrary::WinHttp),
    } unsupported {
        "WinHttpSendRequest",
        "WinHttpReceiveResponse",
        "WinHttpReadData",
    }
}
