//! Windows export bindings. Only the loader and gateways resolve guest spellings.
//! The catalog contains no guest addresses or mutable emulator state.

use std::array;
use std::sync::LazyLock;

use ahash::AHashMap;

use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi, WindowsAbi::WinApi};
use crate::api::dispatch::ApiResult;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::winapi::common::{crt, modules, nt_api::NtApi, trace};
use crate::winapi::signatures::{Layout, fallback_convention};
use crate::winapi::{libraries, policy};

macro_rules! libraries {
    (exports { $($id:ident => $name:literal,)* } aliases { $($alias:ident => $target:literal,)* }) => {
        $(pub(crate) struct $id;)*
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub(crate) enum Library { $($id,)* $($alias,)* }

        impl Library {
            const COUNT: usize = [$(Self::$id,)* $(Self::$alias,)*].len();

            pub(crate) const fn name(self) -> &'static str {
                match self { $(Self::$id => $name,)* $(Self::$alias => $target,)* }
            }

            pub(crate) fn from_name(name: &str) -> Option<Self> {
                match name.trim_end_matches(".dll") {
                    $($name => Some(Self::$id),)*
                    $($target => Some(Self::$alias),)*
                    name if modules::is_core_com_contract(name) || modules::is_core_winrt_contract(name) => Some(Self::Combase),
                    name if crt::is_universal_library(name) => Some(Self::Ucrt),
                    _ => None,
                }
            }
        }
    };
}

libraries! {
    exports {
        Advapi32 => "advapi32",
        Bcrypt => "bcrypt",
        Cabinet => "cabinet",
        Combase => "combase",
        ComCtl32 => "comctl32",
        Crypt32 => "crypt32",
        DbgHelp => "dbghelp",
        DnsApi => "dnsapi",
        Gdi32 => "gdi32",
        GdiPlus => "gdiplus",
        Iphlpapi => "iphlpapi",
        Kernel32 => "kernel32",
        KernelBase => "kernelbase",
        Libgcc => "libgcc_s_dw2-1",
        Lz32 => "lz32",
        Mfc42u => "mfc42u",
        Mscoree => "mscoree",
        Msvcrt => "msvcrt",
        Ntdll => "ntdll",
        Ole32 => "ole32",
        OleAut32 => "oleaut32",
        Shell32 => "shell32",
        Shfolder => "shfolder",
        Shlwapi => "shlwapi",
        UrlMon => "urlmon",
        User32 => "user32",
        UxTheme => "uxtheme",
        Version => "version",
        WinHttp => "winhttp",
        WinInet => "wininet",
        Winmm => "winmm",
        Ws2_32 => "ws2_32",
    }
    aliases {
        BcryptPrimitives => "bcryptprimitives",
        CryptBase => "cryptbase",
        ImageHlp => "imagehlp",
        Msvcr110 => "msvcr110",
        Ntoskrnl => "ntoskrnl",
        Ucrt => "ucrtbase",
        Vcruntime140 => "vcruntime140",
    }
}

#[derive(Debug)]
pub(crate) enum Trace {
    Name,
    Arguments {
        parameters: &'static str,
        returns: bool,
    },
}

#[derive(Debug)]
pub(crate) struct Model {
    pub layout: Layout,
    pub body: fn(&mut Emu, WindowsAbi, Library) -> ApiResult,
    pub trace: Option<Trace>,
}

impl Model {
    #[inline(always)]
    fn invoke(&self, emu: &mut Emu, library: Library) {
        let run = |emu: &mut Emu| {
            self.layout
                .invoke(emu, |emu, call| (self.body)(emu, call, library))
        };
        match self.trace {
            None => run(emu),
            Some(Trace::Name) => {
                log_api!(emu);
                run(emu);
            }
            Some(Trace::Arguments {
                parameters,
                returns,
            }) => {
                trace::invoke(emu, self.layout.abi, None, parameters, returns, run);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Binding {
    Native(NtApi),
    Special(fn(&mut Emu, Library)),
    Model(&'static Model),
    Unsupported(WindowsAbi),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowsApi {
    pub(crate) library: Library,
    pub(crate) name: &'static str,
    binding: Binding,
}

impl WindowsApi {
    pub(crate) const fn special(
        library: Library,
        name: &'static str,
        body: fn(&mut Emu, Library),
    ) -> Self {
        Self {
            library,
            name,
            binding: Binding::Special(body),
        }
    }

    pub(crate) const fn model(library: Library, name: &'static str, model: &'static Model) -> Self {
        Self {
            library,
            name,
            binding: Binding::Model(model),
        }
    }

    pub(crate) const fn unmodeled(library: Library, name: &'static str) -> Self {
        Self::unsupported(library, name, WinApi(fallback_convention(library, name)))
    }

    pub(crate) const fn unsupported(library: Library, name: &'static str, abi: WindowsAbi) -> Self {
        Self {
            library,
            name,
            binding: Binding::Unsupported(abi),
        }
    }

    // A caller-cleaned frame looks identical after Void and a non-local exit.
    #[cfg(test)]
    pub(crate) fn model_exit(self, emu: &mut Emu) -> ApiResult {
        let Binding::Model(model) = self.binding else {
            panic!("expected a modeled export: {self:?}");
        };
        (model.body)(emu, model.layout.abi, self.library)
    }

    pub(crate) const fn layout(self) -> Option<Layout> {
        match self.binding {
            Binding::Native(service) => Some(service.import()),
            Binding::Model(model) => Some(model.layout),
            Binding::Special(_) | Binding::Unsupported(_) => None,
        }
    }

    #[inline(always)]
    pub(crate) fn invoke(self, emu: &mut Emu) {
        let export = trace::Export {
            library: self.library.name(),
            name: self.name,
        };
        trace::with_export(emu, Some(export), |emu| self.dispatch(emu));
    }

    // Keep the guest's spelling for forwarded exports and Nt/Zw aliases.
    #[inline(always)]
    pub(crate) fn invoke_guest(self, emu: &mut Emu) {
        let Some(entry) = emu.api_policy.entry.as_mut() else {
            return self.invoke(emu);
        };
        if entry.name.is_empty() {
            entry.name.push_str(self.name);
        }
        if emu.api_policy.direct_export.is_some() {
            trace::with_export(emu, None, |emu| self.dispatch(emu));
        } else {
            self.dispatch(emu);
        }
    }

    #[inline(always)]
    fn dispatch(self, emu: &mut Emu) {
        let library = self.library.name();
        match self.binding {
            Binding::Native(service) => {
                let call = WinApi(Stdcall);
                if !service.invoke(emu, call) {
                    policy::unsupported_with_abi(emu, library, self.name, emu.pc(), call);
                }
            }
            Binding::Special(body) => body(emu, self.library),
            Binding::Model(model) => model.invoke(emu, self.library),
            Binding::Unsupported(abi) => {
                policy::unsupported_with_abi(emu, library, self.name, emu.pc(), abi)
            }
        }
    }

    pub(crate) const fn with_library(self, library: Library) -> Self {
        Self { library, ..self }
    }
}

impl NtApi {
    pub(crate) const fn export(self) -> WindowsApi {
        WindowsApi {
            library: Library::Ntdll,
            name: self.name(),
            binding: Binding::Native(self),
        }
    }
}

type Exports = AHashMap<&'static str, WindowsApi>;

pub(crate) struct Catalog {
    exports: [Exports; Library::COUNT],
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            exports: array::from_fn(|_| Exports::default()),
        }
    }
}

impl Catalog {
    fn get(&self, library: Library, name: &str) -> Option<WindowsApi> {
        self.exports[library as usize].get(name).copied()
    }

    pub(crate) fn alias(&mut self, library: Library, api: WindowsApi) {
        self.share(library, &[api]);
    }

    // Local definitions override shared aliases, including architecture-specific models.
    pub(crate) fn add(&mut self, exports: &[WindowsApi]) {
        for &api in exports {
            self.exports[api.library as usize].insert(api.name, api);
        }
    }

    // Sharing a group fills gaps without replacing a DLL-specific definition.
    pub(crate) fn share(&mut self, library: Library, exports: &[WindowsApi]) {
        let entries = &mut self.exports[library as usize];
        for &api in exports {
            entries.entry(api.name).or_insert(api.with_library(library));
        }
    }
}

impl Library {
    fn catalog(arch: Arch) -> &'static Catalog {
        static X86: LazyLock<Catalog> = LazyLock::new(|| libraries::catalog(Arch::X86));
        static AMD64: LazyLock<Catalog> = LazyLock::new(|| libraries::catalog(Arch::X86_64));
        static ARM64: LazyLock<Catalog> = LazyLock::new(|| libraries::catalog(Arch::Aarch64));
        match arch {
            Arch::X86 => &X86,
            Arch::X86_64 => &AMD64,
            Arch::Aarch64 => &ARM64,
        }
    }

    pub(crate) fn modeled_names(self, arch: Arch) -> impl Iterator<Item = &'static str> {
        Self::catalog(arch).exports[self as usize]
            .values()
            .filter(|api| !matches!(api.binding, Binding::Unsupported(_)))
            .map(|api| api.name)
    }

    pub(crate) fn resolve(self, name: &str, arch: Arch) -> Option<WindowsApi> {
        let catalog = Self::catalog(arch);
        if let Some(api) = catalog.get(self, name) {
            return Some(api);
        }
        // UCRT exports _o_ wrappers for the same C entry points.
        if self == Self::Ucrt
            && let Some(target) = name.strip_prefix("_o_")
        {
            return catalog
                .get(self, target)
                .filter(|api| matches!(api.binding, Binding::Model(_)));
        }
        if !matches!(self, Self::Kernel32 | Self::KernelBase | Self::Ntdll) {
            return None;
        }
        if name == "ZwGetTickCount" {
            return Some(Ntdll::NtGetTickCount);
        }
        if let Some(service) = NtApi::resolve(name) {
            let native = catalog.get(Self::Ntdll, service.name());
            return Some(native.unwrap_or_else(|| service.export()));
        }
        if self == Self::Ntdll {
            catalog.get(Self::Kernel32, name)
        } else {
            catalog.get(Self::Ntdll, name)
        }
    }
}

// One declaration supplies both the direct Rust call and the dynamic index.
// Keep aliases separate so that each one uses its own layout and trace name.
macro_rules! windows_exports {
    ($dll:ident, $group:ident, { $($entries:tt)* } $($tail:tt)*) => {
        $crate::winapi::catalog::windows_exports!($dll, $group, |_library, _api| { $($entries)* } $($tail)*);
    };
    ($dll:ident, $group:ident, unsupported { $($missing:literal,)* }) => {
        $crate::winapi::catalog::windows_exports!($dll, $group, |_library, _api| {} unsupported { $($missing,)* });
    };
    ($dll:ident, $group:ident, |$library:ident| $($tail:tt)*) => {
        $crate::winapi::catalog::windows_exports!($dll, $group, |$library, _api| $($tail)*);
    };
    ($dll:ident, $group:ident, |$library:ident, $api:ident| $($tail:tt)*) => {
        $crate::winapi::catalog::windows_exports!($dll, $group, |$library, $api, _words| $($tail)*);
    };
    ($dll:ident, $group:ident, |$library:ident, $api:ident, $slots:ident| {
        $($id:ident $(as $alias:literal)? => $($handler:ident)::+($($arg:expr),* $(,)?) $(trace($($trace:tt)*))?,)*
    } $(unsupported { $($missing:literal,)* })?) => {
        #[allow(non_upper_case_globals)]
        impl $crate::winapi::catalog::$dll {
            $(
                pub(crate) const $id: $crate::winapi::catalog::WindowsApi = {
                    use $crate::winapi::catalog::{Library, Model, WindowsApi};
                    const NAME: &str = $crate::winapi::catalog::windows_exports!(@name $id $($alias)?);
                    const DLL: Library = Library::$dll;
                    const LAYOUT: $crate::winapi::signatures::Layout = $crate::winapi::signatures::$dll::$id.layout();
                    WindowsApi::model(DLL, NAME, &Model {
                        layout: LAYOUT,
                        body: |emu, call, $library| {
                            let $api = NAME;
                            let $slots = LAYOUT.words;
                            let _ = ($api, $library, $slots);
                            $($handler)::+(emu, call $(, $arg)*)
                        },
                        trace: $crate::winapi::catalog::windows_exports!(@trace $(($($trace)*))?),
                    })
                };
            )*
        }
        pub(crate) const $group: &[$crate::winapi::catalog::WindowsApi] = &[
            $($crate::winapi::catalog::$dll::$id,)*
            $($($crate::winapi::catalog::WindowsApi::unmodeled(
                $crate::winapi::catalog::Library::$dll, $missing,
            ),)*)?
        ];
    };
    (@name $id:ident) => { stringify!($id) };
    (@name $id:ident $alias:literal) => { $alias };
    (@trace) => { None };
    (@trace ()) => { Some($crate::winapi::catalog::Trace::Name) };
    (@trace ($params:literal, $returns:expr)) => {
        Some($crate::winapi::catalog::Trace::Arguments {
            parameters: $params,
            returns: $returns,
        })
    };
}

pub(crate) use windows_exports;
