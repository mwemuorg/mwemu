use std::error::Error;
use std::io::Write as _;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::{Once, mpsc};
use std::time::{Duration, Instant};
use std::{env, fmt, thread};
#[cfg(feature = "asset-tests")]
use std::{fs::File, io::Read};

use rs_header::pe::export_index::{ExportIndexData, ExportTarget, NamedExport};

use crate::api::abi::ARM64_REGISTER_ARGS;
use crate::api::abi::windows::{X64_REGISTER_ARGS, X64_SHADOW_SPACE};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::serialization::Serialization;
use crate::winapi::catalog::WindowsApi;
use crate::winapi::export_index::ModuleExportIndex;
use crate::winapi::{winapi32, winapi64};
use crate::{emu32, emu64};

#[path = "../../libraries/rs-header/tests/fixtures/mod.rs"]
mod pe_fixtures;
pub use pe_fixtures::{LOADER32, LOADER64};

// The call to MessageBoxA and its return site in exe64win_msgbox.bin.
pub const MSGBOX64_CALL_RVA: u64 = 0x123f;
pub const MSGBOX64_RETURN_RVA: u64 = 0x1241;

pub fn roundtrip_snapshot(emu: &Emu) -> Emu {
    let bytes = Serialization::serialize(emu).expect("serialize test snapshot");
    Serialization::deserialize(&bytes).expect("restore test snapshot")
}

static INIT: Once = Once::new();

pub fn setup() {
    INIT.call_once(|| {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off"))
            .format(|buf, record| writeln!(buf, "{}", record.args()))
            .init();
    });
}

/// Errors raised when a test body exceeds its wall-clock budget.
#[derive(Debug)]
pub struct TimeoutError {
    pub elapsed: Duration,
    pub budget: Duration,
}

impl fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "test exceeded wall-clock budget: {:?} >= {:?}",
            self.elapsed, self.budget
        )
    }
}

impl Error for TimeoutError {}

/// Run `body` on a worker thread, returning `Err(TimeoutError)` if it does not
/// finish within `budget`. Cooperative only — the body is responsible for
/// reporting its own progress if it would otherwise lock up. The point is to
/// give cargo's 60-s per-test default an out: a runaway `step()`/`run()` loop
/// is killed at the budget boundary instead of stalling the whole suite.
///
/// On budget exhaustion the worker thread is detached (the `JoinHandle` is
/// dropped). That is acceptable for a test that has hit its budget — the
/// process exits shortly after cargo reports the test result. Panics inside
/// `body` propagate normally so test failures still surface as cargo's
/// `FAILED` output.
pub fn run_with_timeout<F>(budget: Duration, body: F) -> Result<(), Box<dyn Error>>
where
    F: FnOnce() + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<()>();
    let handle = thread::Builder::new()
        .name("test-body".into())
        .spawn(move || {
            body();
            let _ = tx.send(());
        })?;
    let started = Instant::now();
    match rx.recv_timeout(budget) {
        Ok(()) => Ok(()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Box::new(TimeoutError {
            elapsed: started.elapsed(),
            budget,
        })),
        Err(mpsc::RecvTimeoutError::Disconnected) => match handle.join() {
            Ok(()) => Ok(()),
            Err(payload) => resume_unwind(payload),
        },
    }
}

#[test]
#[should_panic(expected = "test worker failed")]
fn timeout_preserves_worker_panic() {
    run_with_timeout(TEST_BUDGET, || panic!("test worker failed")).unwrap();
}

pub const TEST_BUDGET: Duration = Duration::from_secs(8);

/// Workspace root. `CARGO_MANIFEST_DIR` is `.../crates/libmwemu`, so go up two
/// levels: the canonical `test/` and `maps/` data live at the repo root (shared
/// with the CLI), not duplicated per crate.
pub(super) fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// `rel` is a filename inside the repo top-level `test/` directory (e.g. `exe64win_msgbox.bin`).
/// Resolve relative fixture directories against the workspace, including MWEMU_TEST_DIR.
pub fn test_data_path(rel: &str) -> String {
    let dir = env::var_os("MWEMU_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("test"));
    repo_root()
        .join(dir)
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

#[cfg(feature = "asset-tests")]
fn require_asset(path: &Path, group: &str) {
    if let Err(error) = File::open(path).and_then(|mut file| file.read_exact(&mut [0])) {
        panic!(
            "cannot read {}: {error}. Run python scripts/sync_assets.py {group}",
            path.display()
        );
    }
}

#[cfg(feature = "asset-tests")]
pub fn required_sample(name: &str) -> String {
    let path = test_data_path(name);
    require_asset(Path::new(&path), "test-fixtures");
    path
}

/// Maps folder for 32-bit Windows samples (`maps/windows/x86/`).
pub fn win32_maps_folder() -> String {
    let mut s = repo_root()
        .join("maps/windows/x86")
        .to_string_lossy()
        .into_owned();
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Use the pinned DLLs and NLS tables required by the Winver regressions.
#[cfg(feature = "asset-tests")]
pub fn set_winver_maps(emu: &mut Emu, version: &str) {
    emu.set_maps_from_winver(version)
        .expect("prepare the requested Windows version");
    assert!(
        Path::new(&emu.cfg.maps_folder).join("locale.nls").is_file(),
        "missing locale.nls in {}; seed the matching Windows NLS tables",
        emu.cfg.maps_folder
    );
}

/// Maps folder for 64-bit Windows samples (`maps/windows/x86_64/`).
pub fn win64_maps_folder() -> String {
    let mut s = repo_root()
        .join("maps/windows/x86_64")
        .to_string_lossy()
        .into_owned();
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

pub fn critical_values(bits: u32) -> Vec<u64> {
    let max = match bits {
        8 => u8::MAX as u64,
        16 => u16::MAX as u64,
        32 => u32::MAX as u64,
        64 => u64::MAX,
        _ => panic!("Unsupported size"),
    };

    let sign_bit = 1u64 << (bits - 1);

    vec![
        0,
        1,
        max,
        sign_bit,
        sign_bit - 1,
        sign_bit + 1,
        0x55,                                 // 01010101
        0xAA,                                 // 10101010
        0xFFFFFFFFFFFFFFFFu64 >> (64 - bits), // all 1s for the width
    ]
}

pub fn shift_counts(bits: u32) -> Vec<u64> {
    vec![
        0,
        1,
        bits as u64 - 1,
        bits as u64,
        bits as u64 + 1,
        63,
        64,
        127,
    ]
}

/// Register a module in the export-index registry from a synthetic parsed
/// export directory, exactly as `Emu::load_pe32`/`load_pe64` do after parsing
/// a real PE. Lets `GetProcAddress`/resolver tests run without system DLLs.
pub fn register_export_module(emu: &mut Emu, module: &str, base: u64, parsed: ExportIndexData) {
    let index = ModuleExportIndex::from_parsed(module.to_string(), base, parsed);
    emu.export_indexes.register(index);
}

pub fn prepare_file_api(is64: bool, root: &Path) -> (Emu, u64) {
    let (mut emu, data) = prepare_winapi(is64);
    emu.init_file_system(Some(root)).unwrap();
    (emu, data)
}

pub const WINAPI_MODULE_BASE: u64 = 0x7000_0000;
const DATA_SIZE: u64 = 0x1000;
const WINAPI_EXPORT_RVA: u64 = 0x100;
const WINAPI_MODULE_SPACING: u64 = 0x10000;
const WINAPI_LIBRARIES: &[&str] = &[
    "kernel32.dll",
    "kernelbase.dll",
    "user32.dll",
    "iphlpapi.dll",
    "ws2_32.dll",
    "shlwapi.dll",
    "wininet.dll",
    "dnsapi.dll",
    "winhttp.dll",
    "advapi32.dll",
    "ole32.dll",
    "oleaut32.dll",
    "crypt32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "winmm.dll",
    "gdi32.dll",
    "mscoree.dll",
    "gdiplus.dll",
    "version.dll",
    "msvcrt.dll",
    "ntdll.dll",
    "libgcc_s_dw2-1.dll",
    "shell32.dll",
    "shfolder.dll",
    "comctl32.dll",
    "uxtheme.dll",
    "ntoskrnl.exe",
    "ucrtbase.dll",
    "api-ms-win-crt-runtime-l1-1-0.dll",
    "api-ms-win-crt-string-l1-1-0.dll",
    "cryptbase.dll",
    "urlmon.dll",
    "vcruntime140.dll",
    "msvcr110.dll",
];

pub fn prepare_winapi(is64: bool) -> (Emu, u64) {
    let mut emu = if is64 { emu64() } else { emu32() };
    emu.cfg.console_enabled = false;
    if is64 {
        emu.init_stack64();
    } else {
        emu.init_stack32();
    }
    let data = if is64 { 0x1_3000_0000 } else { 0x3000_0000 };
    emu.maps
        .create_map("api_data", data, DATA_SIZE, Permission::READ_WRITE)
        .unwrap();
    (emu, data)
}

pub fn register_single_export(emu: &mut Emu, library: &str, base: u64, name: &str) -> u64 {
    let exports = ExportIndexData {
        export_base: 1,
        number_of_functions: 1,
        ordinal_targets: vec![Some(ExportTarget::Direct {
            rva: WINAPI_EXPORT_RVA as u32,
        })],
        named_exports: vec![NamedExport {
            name: name.into(),
            ordinal_index: 0,
        }],
    };
    register_export_module(emu, library, base, exports);
    base + WINAPI_EXPORT_RVA
}

/// Invoke an export with registers/stack already prepared by the test.
pub fn invoke_winapi_export(emu: &mut Emu, library: &str, name: &str) {
    let index = WINAPI_LIBRARIES
        .iter()
        .position(|entry| *entry == library)
        .unwrap_or_else(|| panic!("unexpected library: {library}"));
    let base = WINAPI_MODULE_BASE + index as u64 * WINAPI_MODULE_SPACING;
    let address = register_single_export(emu, library, base, name);
    let section = format!(
        "{}.text",
        library.trim_end_matches(".dll").trim_end_matches(".exe")
    );
    if emu.cfg.arch.is_64bits() {
        winapi64::gateway(address, &section, emu);
    } else {
        winapi32::gateway(address as u32, &section, emu);
    }
}

/// x86 passes each double in two consecutive DWORD slots, low word first.
pub(crate) fn x86_f64_words(values: &[f64]) -> Vec<u64> {
    values
        .iter()
        .flat_map(|value| {
            let bits = value.to_bits();
            [bits & u32::MAX as u64, bits >> u32::BITS]
        })
        .collect()
}

fn ensure_stack(emu: &mut Emu) {
    const STACK_SIZE: u64 = 256 * 1024;
    let sp = emu.sp();
    if emu.maps.is_mapped(sp) && emu.maps.is_mapped(sp.wrapping_sub(PAGE_SIZE)) {
        return;
    }
    let base = emu
        .maps
        .alloc(STACK_SIZE)
        .expect("cannot reserve test stack");
    emu.maps
        .create_map("teststack", base, STACK_SIZE, Permission::READ_WRITE)
        .expect("cannot create test stack");
    emu.set_sp(base + STACK_SIZE / 2);
}

/// Prepare the hook frame after the return address has been consumed.
/// Each element is one guest slot. Split multiword x86 arguments at the call site.
fn prepare_winapi_args(emu: &mut Emu, args: &[u64]) -> u64 {
    ensure_stack(emu);
    let sp = emu.sp();
    let (stack, remaining) = match emu.cfg.arch {
        Arch::X86 => {
            for &word in args.iter().rev() {
                assert!(emu.stack_push32(word as u32));
            }
            return sp;
        }
        Arch::X86_64 => {
            let (registers, rest) = args.split_at(args.len().min(X64_REGISTER_ARGS));
            let regs = emu.regs_mut();
            let slots = [&mut regs.rcx, &mut regs.rdx, &mut regs.r8, &mut regs.r9];
            for (slot, &value) in slots.into_iter().zip(registers) {
                *slot = value;
            }
            (sp + X64_SHADOW_SPACE, rest)
        }
        Arch::Aarch64 => {
            let (registers, rest) = args.split_at(args.len().min(ARM64_REGISTER_ARGS));
            emu.regs_aarch64_mut().x[..registers.len()].copy_from_slice(registers);
            (sp, rest)
        }
    };
    for (index, &value) in remaining.iter().enumerate() {
        let slot = stack + (index * size_of::<u64>()) as u64;
        assert!(emu.maps.write_qword(slot, value));
    }
    sp
}

fn winapi_result(emu: &Emu) -> u64 {
    match emu.cfg.arch {
        Arch::X86 => emu.regs().get_eax(),
        Arch::X86_64 => emu.regs().rax,
        Arch::Aarch64 => emu.regs_aarch64().x[0],
    }
}

/// Leave the frame intact for tests that inspect caller cleanup, stops or transfers.
pub(crate) fn with_winapi_args(emu: &mut Emu, invoke: impl FnOnce(&mut Emu), args: &[u64]) -> u64 {
    prepare_winapi_args(emu, args);
    invoke(emu);
    winapi_result(emu)
}

/// Invoke a typed export and check that it returned with the caller stack restored.
pub(crate) fn call_winapi(emu: &mut Emu, api: WindowsApi, args: &[u64]) -> u64 {
    call_winapi_checked(emu, api.library.name(), api.name, args, |emu| {
        api.invoke(emu)
    })
}

pub fn call_winapi_export(emu: &mut Emu, library: &str, name: &str, args: &[u64]) -> u64 {
    call_winapi_checked(emu, library, name, args, |emu| {
        invoke_winapi_export(emu, library, name)
    })
}

pub(crate) fn call_winapi_import(emu: &mut Emu, library: &str, name: &str, args: &[u64]) -> u64 {
    call_winapi_checked(emu, library, name, args, |emu| {
        invoke_winapi_import(emu, library, name)
    })
}

fn call_winapi_checked(
    emu: &mut Emu,
    library: &str,
    name: &str,
    args: &[u64],
    invoke: impl FnOnce(&mut Emu),
) -> u64 {
    let sp = prepare_winapi_args(emu, args);
    invoke(emu);
    assert!(
        !emu.api_policy.stopped(),
        "{library}!{name} stopped instead of returning: {:?}",
        emu.api_policy.last_outcome
    );
    assert_eq!(
        emu.sp(),
        sp,
        "{library}!{name} must preserve the caller stack"
    );
    winapi_result(emu)
}

#[cfg(feature = "asset-tests")]
fn fixture_maps(folder: String) -> String {
    require_asset(&Path::new(&folder).join("ntdll.dll"), "maps");
    folder
}

#[cfg(feature = "asset-tests")]
pub fn system_dlls64() -> String {
    let folder = env::var_os("MWEMU_TEST_SYSTEM32").map(PathBuf::from);
    #[cfg(all(windows, target_arch = "x86_64"))]
    let folder = folder
        .or_else(|| env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32")));
    let folder = folder.unwrap_or_else(|| PathBuf::from(win64_maps_folder()));
    fixture_maps(folder.to_string_lossy().into_owned())
}

/// GUI guests import from these DLLs. Without them the Windows loader maps an
/// image with no exports and ends the process with STATUS_INVALID_IMAGE_FORMAT.
#[cfg(feature = "asset-tests")]
pub fn require_gui_dlls64() {
    let folder = PathBuf::from(system_dlls64());
    // The asset script installs into the prepared maps only, never into a
    // system directory selected by the host or by MWEMU_TEST_SYSTEM32.
    let prepared = folder == Path::new(&win64_maps_folder());
    for name in ["gdi32full.dll", "wintypes.dll"] {
        let path = folder.join(name);
        if prepared {
            require_asset(&path, "--dll gdi32full.dll --dll wintypes.dll");
        } else if !path.is_file() {
            panic!(
                "cannot read {}. Copy the DLL into that directory, or point \
                 MWEMU_TEST_SYSTEM32 at a prepared maps/windows/x86_64",
                path.display()
            );
        }
    }
}

#[cfg(feature = "asset-tests")]
pub fn fixture_maps_arm64() {
    let directory = repo_root().join("maps/windows/aarch64");
    require_asset(&directory.join("ntdll.dll"), "maps --arch arm64");
}

#[cfg(feature = "asset-tests")]
pub fn fixture_maps32() -> String {
    fixture_maps(win32_maps_folder())
}

#[cfg(feature = "asset-tests")]
pub fn fixture_maps64() -> String {
    fixture_maps(win64_maps_folder())
}

/// Exercise the same import route as a guest with an unresolved import address.
pub(crate) fn invoke_winapi_import(emu: &mut Emu, library: &str, name: &str) {
    invoke_winapi_import_at(emu, library, name, 0);
}

pub(crate) fn invoke_winapi_import_at(emu: &mut Emu, library: &str, name: &str, address: u64) {
    if emu.cfg.arch.is_64bits() {
        winapi64::gateway_by_import(emu, library, name, address);
    } else {
        winapi32::gateway_by_import(emu, library, name, address as u32);
    }
}
