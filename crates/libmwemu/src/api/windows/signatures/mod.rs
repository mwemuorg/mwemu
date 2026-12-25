//! Windows prototypes shared by dispatch, diagnostics and simulation.
//! An x86 stack word is four bytes. A by-value argument can take several words.

use super::catalog::Library;
use super::common::nt_api::NtApi;
use super::common::trace::Parameter;
use super::policy::ReturnType;
use crate::api::abi::windows::{
    CallingConvention::{self, Cdecl, Stdcall, Thiscall},
    WindowsAbi,
    WindowsAbi::WinApi,
};
use crate::api::dispatch::{ApiResult, Handler};
use crate::emu::Emu;

pub(super) struct Signature {
    pub convention: CallingConvention,
    pub result: ReturnType,
    pub arguments: u32,
    pub x86_words: u32,
    pub parameters: Option<&'static [Parameter]>,
}

// The same identifier selects the handler's frame at compile time and the
// optional prototype for tracing and simulation. A frame alone never authorizes
// simulation of an unsupported API.
pub(super) struct Contract {
    layout: Layout,
    signature: Option<Signature>,
}

impl Contract {
    const fn frame(layout: Layout) -> Self {
        Self {
            layout,
            signature: None,
        }
    }

    const fn prototype(signature: Signature) -> Self {
        let words = match signature.convention {
            Cdecl => 0,
            Stdcall | Thiscall => signature.x86_words as usize,
        };
        Self {
            layout: Layout::native(WinApi(signature.convention), words),
            signature: Some(signature),
        }
    }
}

macro_rules! signature {
    ($abi:ident, $result:ident, $count:literal $(, words = $words:literal)? $(; $($kind:ident($name:ident)),* $(,)?)?) => {
        Contract::prototype(Signature {
            convention: CallingConvention::$abi,
            result: ReturnType::$result,
            arguments: $count,
            x86_words: signature!(@words $count $(, $words)?),
            parameters: signature!(@parameters $([$($kind($name)),*])?),
        })
    };
    (@words $count:literal) => { $count };
    (@words $count:literal, $words:literal) => { $words };
    (@parameters) => { None };
    (@parameters [$($kind:ident($name:ident)),*]) => { Some(&[$(Parameter::$kind(stringify!($name))),*]) };
}

macro_rules! contracts {
    ($dll:ident $(prototypes { $($($id:ident)|+ => $sig:expr,)* })?
        frames { $($($partial:ident)|+ => $layout:expr,)* }) => {
        // Variants retain the SDK spelling shared with the export declarations.
        #[allow(non_camel_case_types, clippy::enum_variant_names)]
        pub(crate) enum $dll {
            $($($($id,)+)*)?
            $($($partial,)+)*
        }

        impl $dll {
            pub(super) const fn contract(self) -> Contract {
                match self {
                    $($($(Self::$id)|+ => $sig,)*)?
                    $($(Self::$partial)|+ => Contract::frame($layout),)*
                }
            }

            pub(crate) const fn layout(self) -> Layout {
                self.contract().layout
            }

            $(
                pub(super) fn lookup(name: &str) -> Option<Signature> {
                    let id = match name {
                        $($(stringify!($id) => Self::$id,)+)*
                        _ => return None,
                    };
                    id.contract().signature
                }
            )?
        }
    };
}

mod advapi32;
mod bcrypt;
mod crypt32;
mod gdi32;
mod kernel32;
mod kernelbase;
mod msvcrt;
mod ntdll;
mod ole32;
mod oleaut32;
mod shell32;
mod shlwapi;
mod user32;
mod wininet;
mod ws2_32;

pub(crate) use advapi32::Advapi32;
pub(crate) use bcrypt::Bcrypt;
pub(crate) use crypt32::Crypt32;
pub(crate) use gdi32::Gdi32;
pub(crate) use kernel32::Kernel32;
pub(crate) use kernelbase::KernelBase;
pub(crate) use msvcrt::Msvcrt;
pub(crate) use ntdll::Ntdll;
pub(crate) use ole32::{Combase, Ole32};
pub(crate) use oleaut32::OleAut32;
pub(crate) use shell32::Shell32;
pub(crate) use shlwapi::Shlwapi;
pub(crate) use user32::User32;
pub(crate) use wininet::WinInet;
pub(crate) use ws2_32::Ws2_32;

contracts! {
    Cabinet frames {
        CreateDecompressor => Layout::stdcall(3),
        Decompress => Layout::stdcall(6),
        CloseDecompressor => Layout::stdcall(1),
    }
}

contracts! {
    Lz32 frames {
        LZOpenFileA | LZOpenFileW => Layout::stdcall(3),
        LZCopy => Layout::stdcall(2),
        LZClose => Layout::stdcall(1),
    }
}

contracts! {
    ComCtl32 frames {
        InitCommonControls => Layout::stdcall(0),
        InitCommonControlsEx => Layout::stdcall(1),
        TaskDialog => Layout::stdcall(8),
    }
}

contracts! {
    DbgHelp frames {
        ImageNtHeader => Layout::stdcall(1),
    }
}

contracts! {
    DnsApi prototypes {
        DnsFree | DnsRecordListFree => signature!(Stdcall, Void, 2; Pointer(data), Dword(free_type)),
    } frames {
        DnsNameCompare_A | DnsNameCompare_W => Layout::stdcall(2),
        DnsQueryA | DnsQueryW | DnsQuery_A | DnsQuery_W => Layout::stdcall(6),
    }
}

contracts! {
    GdiPlus frames {
        GdipAlloc | GdipFree | GdiplusShutdown | GdipDisposeImage => Layout::stdcall(1),
        GdipCreateBitmapFromStream | GdipLoadImageFromStream | GdipGetImageWidth
        | GdipGetImageHeight | GdipGetImagePixelFormat => Layout::stdcall(2),
        GdiplusStartup | GdipCreateHBITMAPFromBitmap => Layout::stdcall(3),
        GdipBitmapGetPixel => Layout::stdcall(4),
    }
}

contracts! {
    Iphlpapi frames {
        GetAdaptersInfo | GetNetworkParams => Layout::stdcall(2),
        GetIfTable | GetIpAddrTable | GetTcpTable | GetUdpTable => Layout::stdcall(3),
        GetAdaptersAddresses => Layout::stdcall(5),
    }
}

contracts! {
    Libgcc frames {
        __deregister_frame_info | __register_frame_info => Layout::CRT,
    }
}

contracts! {
    Mscoree prototypes {
        _CorDllMain => signature!(Stdcall, Win32Bool, 3; Pointer(module), Dword(reason), Pointer(reserved)),
    } frames {}
}

contracts! {
    Shfolder frames {
        SHGetFolderPathA | SHGetFolderPathW => Layout::stdcall(5),
    }
}

contracts! {
    Mfc42u frames {
        AfxGetModuleState => Layout::stdcall(0),
    }
}

contracts! {
    UrlMon prototypes {
        URLDownloadToFileA => signature!(Stdcall, Hresult, 5; Pointer(caller), AnsiString(url), AnsiString(file_name), Dword(reserved), Pointer(callback)),
        URLDownloadToFileW => signature!(Stdcall, Hresult, 5; Pointer(caller), WideString(url), WideString(file_name), Dword(reserved), Pointer(callback)),
    } frames {}
}

contracts! {
    UxTheme frames {
        GetThemeAppProperties | IsAppThemed | IsThemeActive => Layout::stdcall(0),
    }
}

contracts! {
    Version frames {
        GetFileVersionInfoSizeA | GetFileVersionInfoSizeW => Layout::stdcall(2),
        GetFileVersionInfoSizeExA | GetFileVersionInfoSizeExW => Layout::stdcall(3),
        GetFileVersionInfoA | GetFileVersionInfoW | VerQueryValueA | VerQueryValueW => Layout::stdcall(4),
        GetFileVersionInfoExA | GetFileVersionInfoExW => Layout::stdcall(5),
    }
}

contracts! {
    WinHttp frames {
        WinHttpCloseHandle => Layout::stdcall(1),
        WinHttpConnect => Layout::stdcall(4),
        WinHttpOpen => Layout::stdcall(5),
        WinHttpOpenRequest => Layout::stdcall(7),
    }
}

contracts! {
    Winmm prototypes {
        timeBeginPeriod | timeEndPeriod => signature!(Stdcall, TimerStatus, 1; Dword(period)),
    } frames {
        timeGetTime => Layout::stdcall(0),
        timeGetDevCaps => Layout::stdcall(2),
    }
}

pub(super) fn lookup(library: &str, name: &str) -> Option<Signature> {
    match library.trim_end_matches(".dll") {
        "advapi32" => Advapi32::lookup(name),
        "bcrypt" => Bcrypt::lookup(name),
        "combase" => Combase::lookup(name),
        "crypt32" => Crypt32::lookup(name),
        "dnsapi" => DnsApi::lookup(name),
        "gdi32" => Gdi32::lookup(name),
        "kernel32" => Kernel32::lookup(name),
        "kernelbase" => KernelBase::lookup(name),
        "mscoree" => Mscoree::lookup(name),
        "msvcrt" | "ucrtbase" => Msvcrt::lookup(name),
        "ole32" => Ole32::lookup(name),
        "oleaut32" => OleAut32::lookup(name),
        "shell32" => Shell32::lookup(name),
        "urlmon" => UrlMon::lookup(name),
        "user32" => User32::lookup(name),
        "wininet" => WinInet::lookup(name),
        "winmm" => Winmm::lookup(name),
        "ws2_32" => Ws2_32::lookup(name),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub abi: WindowsAbi,
    pub words: usize,
}

impl Layout {
    pub(crate) const CRT: Self = Self {
        abi: WinApi(Cdecl),
        words: 0,
    };

    pub(crate) const fn stdcall(words: usize) -> Self {
        Self::native(WinApi(Stdcall), words)
    }

    pub(crate) const fn native(abi: WindowsAbi, words: usize) -> Self {
        Self { abi, words }
    }

    pub(crate) fn invoke(
        self,
        emu: &mut Emu,
        body: impl FnOnce(&mut Emu, WindowsAbi) -> ApiResult,
    ) {
        Handler::windows(self.abi, self.words, body).invoke(emu);
    }
}

// Only unmodeled exports need an ABI without a typed frame. The convention
// alone is not enough to determine the stack size or simulate a return.
pub(crate) const fn fallback_convention(library: Library, name: &str) -> CallingConvention {
    match (library, name.as_bytes()) {
        (Library::Msvcrt | Library::Msvcr110 | Library::Ucrt | Library::Libgcc, _)
        | (Library::Advapi32, b"TraceMessage")
        | (
            Library::Kernel32 | Library::KernelBase,
            b"__C_specific_handler" | b"__misaligned_access" | b"__wargv" | b"_local_unwind",
        )
        | (
            Library::KernelBase,
            b"__argc"
            | b"TraceMessage"
            | b"__wgetmainargs"
            | b"_amsg_exit"
            | b"_c_exit"
            | b"_cexit"
            | b"_invalid_parameter"
            | b"_onexit"
            | b"_purecall"
            | b"_time64"
            | b"atexit"
            | b"time"
            | b"wprintf",
        )
        | (Library::Ntdll, b"sscanf") => Cdecl,
        _ => Stdcall,
    }
}
