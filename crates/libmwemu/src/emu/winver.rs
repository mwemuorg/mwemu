//! `--winver` selects a build by alias or version and uses its local DLL cache.
//! Unless `--winver-offline` is set, the loader downloads missing DLLs at startup
//! and on demand.
//!
//! Downloads use two public services:
//!   * winbindex (`winbindex.m417z.com`) — a community index that maps every
//!     Windows binary + version to its PE `timestamp` and `virtualSize`, i.e.
//!     exactly the two fields that form the symbol-server key. We use it to
//!     turn `(kernelbase.dll, 26100.7920)` into that key without owning the
//!     file first.
//!   * msdl (`msdl.microsoft.com`) — Microsoft's symbol server, which serves
//!     the actual binary at `…/<name>/<KEY>/<name>` where
//!     `KEY = format!("{:08X}{:X}", timestamp, virtual_size)`.
//!
//! The loader uses `maps/winver/<build>/<arch>/` as its maps folder.

use std::time::Duration;

use crate::emu::Emu;
use crate::err::MwemuError;
use crate::windows::constants::system::EXE_NAME;
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes symbol-server fetches so concurrent emulator threads don't race
/// on the shared maps cache or burst-hammer the server.
static FETCH_LOCK: Mutex<()> = Mutex::new(());

/// PE `Machine` values used to pick the right architecture from winbindex.
pub const MACHINE_I386: u64 = 0x14C; // 32-bit x86
pub const MACHINE_AMD64: u64 = 0x8664; // 64-bit x64

/// Friendly alias → Windows build (as it appears inside winbindex's `version`
/// string, e.g. "10.0.26100.7920"). A bare build number passed to `--winver`
/// is accepted verbatim, so power users can pin an exact build for repro.
///
/// Only one curated build per family is needed; add rows as new releases ship.
const WINVER_ALIASES: &[(&str, &str)] = &[
    ("win11", "26100.7920"), // 24H2/25H2 line — default
    ("win11@24h2", "26100.7920"),
    ("win11@22h2", "22621.7079"),
    ("win11@21h2", "22000.3260"),
    ("win10", "19041.7291"), // 22H2 (file version stays 19041)
    ("win10@22h2", "19041.7291"),
    ("win2019", "17763.8755"), // Windows Server 2019 / 1809
                               // Note: Windows Server 2022 (build 20348) is not indexed by winbindex, so
                               // there's no `win2022` alias — use `--iso` for that build.
];

/// Resolve a `--winver` value to a concrete build number. Friendly aliases map
/// through the table; anything else (e.g. "26100.7920") is taken verbatim.
pub fn resolve_build(name: &str) -> String {
    let n = name.trim().to_lowercase();
    WINVER_ALIASES
        .iter()
        .find(|(alias, _)| *alias == n)
        .map(|(_, build)| build.to_string())
        .unwrap_or_else(|| name.trim().to_string())
}

/// Human-readable list of the friendly aliases, for `--list-winvers` / errors.
pub fn known_aliases() -> Vec<(&'static str, &'static str)> {
    WINVER_ALIASES.to_vec()
}

/// Where a build's fetched DLLs are cached. Split by architecture
/// (`maps/winver/<build>/{x86_64,x86}/`) so 32- and 64-bit DLLs of the same
/// build don't collide in one folder.
pub fn cache_folder(build: &str, is_x64: bool) -> PathBuf {
    let arch_dir = if is_x64 { "x86_64" } else { "x86" };
    PathBuf::from(format!("maps/winver/{}/{}/", build, arch_dir))
}

/// Ensure `<cache>/<basename>` exists, fetching it from the symbol server when
/// missing. `basename` is a lowercase DLL filename (e.g. "kernelbase.dll").
/// Returns the host path on success.
pub fn ensure_dll(
    cache: &Path,
    build: &str,
    basename: &str,
    machine_type: u64,
) -> Result<PathBuf, Box<dyn Error>> {
    let dest = cache.join(basename);
    // Fast path: already cached, no lock needed.
    if dest.is_file() {
        return Ok(dest);
    }
    // Serialize concurrent fetches: many emulator threads loading PEs at once
    // would otherwise hammer the symbol server and race on the shared cache /
    // index files. Re-check under the lock so we don't re-download what another
    // thread just fetched.
    let _guard = FETCH_LOCK
        .lock()
        .map_err(|_| "winver fetch lock poisoned")?;
    if dest.is_file() {
        return Ok(dest);
    }
    fs::create_dir_all(cache)?;

    let key = winbindex_key(basename, build, machine_type)?;
    let url = format!(
        "https://msdl.microsoft.com/download/symbols/{name}/{key}/{name}",
        name = basename,
        key = key
    );
    log::trace!(
        "--winver: fetching {} (key {}) from symbol server",
        basename,
        key
    );
    let bytes = http_get(&url)?;
    // The symbol server occasionally serves a small HTML/redirect body for an
    // unknown key; guard against caching garbage by requiring a PE header.
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Err(format!(
            "symbol server did not return a PE for {} (key {}, {} bytes)",
            basename,
            key,
            bytes.len()
        )
        .into());
    }
    // Write atomically-ish: temp then rename, so a killed download never leaves
    // a truncated DLL that later looks "present".
    let tmp = cache.join(format!(".{}.part", basename));
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, &dest)?;
    log::trace!("--winver: cached {} ({} KB)", basename, bytes.len() / 1024);
    Ok(dest)
}

/// Look up the symbol-server key (`{timestamp:08X}{virtual_size:X}`) for
/// `basename` at `build` via winbindex. The per-file index is cached under
/// `maps/winver/.index/<basename>.json` so repeated lookups don't re-download.
fn winbindex_key(basename: &str, build: &str, machine_type: u64) -> Result<String, Box<dyn Error>> {
    let index = load_winbindex_index(basename)?;
    // Top-level object: { "<sha256>": { "fileInfo": { "timestamp", "virtualSize",
    // "version" }, ... }, ... }. Find the entry whose version contains the build.
    let obj = index
        .as_object()
        .ok_or("winbindex: unexpected JSON (not an object)")?;
    // winbindex indexes every architecture of a given filename; filter to the one
    // we want (`machine_type`: AMD64 0x8664 or I386 0x14C) so the substring match
    // can't pick e.g. the 32-bit ntdll when we asked for the 64-bit one.
    // Apisets (api-ms-win-*) and a few forwarders carry a much lower UBR than the
    // main system DLLs (e.g. 26100.1 vs 26100.7920) because they almost never
    // change. So match the exact build first, then fall back to the same major
    // build (".26100.") picking the highest UBR available.
    let major = build.split('.').next().unwrap_or(build);
    let major_needle = format!(".{}.", major);
    let mut fallback: Option<(u64, u64, u64)> = None; // (ubr, timestamp, virtualSize)

    for entry in obj.values() {
        let fi = match entry.get("fileInfo") {
            Some(v) => v,
            None => continue,
        };
        if fi.get("machineType").and_then(|v| v.as_u64()) != Some(machine_type) {
            continue;
        }
        let version = fi.get("version").and_then(|v| v.as_str()).unwrap_or("");
        let ts = match fi.get("timestamp").and_then(|v| v.as_u64()) {
            Some(v) => v,
            None => continue,
        };
        let vsize = match fi.get("virtualSize").and_then(|v| v.as_u64()) {
            Some(v) => v,
            None => continue,
        };
        if version.contains(build) {
            return Ok(format!("{:08X}{:X}", ts as u32, vsize as u32)); // exact
        }
        if version.contains(&major_needle) {
            let ubr = version
                .split_whitespace()
                .next()
                .and_then(|v| v.rsplit('.').next())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            if fallback.is_none_or(|(u, _, _)| ubr > u) {
                fallback = Some((ubr, ts, vsize));
            }
        }
    }
    if let Some((_, ts, vsize)) = fallback {
        return Ok(format!("{:08X}{:X}", ts as u32, vsize as u32));
    }
    Err(format!(
        "no {} variant for build {} (nor major {}) in winbindex",
        basename, build, major
    )
    .into())
}

/// Fetch + decompress the winbindex per-filename index, caching the decoded
/// JSON on disk.
fn load_winbindex_index(basename: &str) -> Result<serde_json::Value, Box<dyn Error>> {
    let idx_dir = PathBuf::from("maps/winver/.index");
    let idx_path = idx_dir.join(format!("{}.json", basename));
    if let Ok(text) = fs::read(&idx_path)
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&text)
    {
        return Ok(v);
    }
    let url = format!(
        "https://winbindex.m417z.com/data/by_filename_compressed/{}.json.gz",
        basename
    );
    let gz = http_get(&url)?;
    let mut decoder = flate2::read::GzDecoder::new(&gz[..]);
    let mut json = Vec::new();
    decoder.read_to_end(&mut json)?;
    fs::create_dir_all(&idx_dir)?;
    let _ = fs::write(&idx_path, &json); // best-effort cache
    Ok(serde_json::from_slice(&json)?)
}

/// Non-PE data files the loader needs (NLS code-page tables) that are *not* on
/// the symbol server. We seed them from an existing `--iso` cache if the user
/// has one; otherwise the loader runs with zeroed NLS (same as before any iso).
const SEED_DATA_FILES: &[&str] = &["C_1252.NLS", "C_437.NLS", "locale.nls"];

/// DLLs required before the loader can resolve dependencies on demand.
pub(crate) const CORE_DLLS: &[&str] = &["ntdll.dll", "kernel32.dll", "kernelbase.dll"];

impl Emu {
    fn winver_dll(
        &self,
        cache: &Path,
        build: &str,
        basename: &str,
    ) -> Result<PathBuf, Box<dyn Error>> {
        let path = cache.join(basename);
        if path.is_file() {
            return Ok(path);
        }
        if !self.cfg.winver_downloads {
            return Err(format!("offline: missing {basename} in {}", cache.display()).into());
        }

        let machine = if self.cfg.arch.is_x64() {
            MACHINE_AMD64
        } else {
            MACHINE_I386
        };
        ensure_dll(cache, build, basename, machine)
    }

    /// The loader, WinAPI and SSDT share the same cache and download policy.
    pub(crate) fn ensure_maps_dll(&mut self, dll: &str) -> Option<PathBuf> {
        let cache = Path::new(&self.cfg.maps_folder);
        let path = cache.join(dll);
        if path.is_file() {
            return Some(path);
        }
        let build = self.cfg.winver.as_deref()?;
        let basename = dll.to_ascii_lowercase();
        if !basename.ends_with(".dll") || (cfg!(test) && self.cfg.winver_downloads) {
            return None;
        }

        if self.cfg.winver_downloads && self.failed_dll_downloads.contains(&path) {
            return None;
        }
        match self.winver_dll(cache, build, &basename) {
            Ok(path) => Some(path),
            Err(error) => {
                log::warn!("winver: {dll} (build {build}): {error}");
                if self.cfg.winver_downloads {
                    self.failed_dll_downloads.insert(path);
                }
                None
            }
        }
    }

    pub(super) fn required_maps_dll(&mut self, dll: &str) -> Result<String, MwemuError> {
        self.ensure_maps_dll(dll)
            .map(|path| path.to_string_lossy().into_owned())
            .ok_or_else(|| {
                MwemuError::new(&format!(
                    "required DLL {dll} missing from {}",
                    self.cfg.maps_folder
                ))
            })
    }

    /// Select a Windows build and its architecture-specific DLL cache.
    /// Call `cfg.set_winver_downloads(false)` before setup to stay offline
    /// during both initialization and subsequent DLL loads.
    /// Set the guest architecture before selecting the build.
    pub fn set_maps_from_winver(&mut self, name: &str) -> Result<(), Box<dyn Error>> {
        self.set_maps_from_winver_in(name, Path::new(""))
    }

    pub(crate) fn set_maps_from_winver_in(
        &mut self,
        name: &str,
        root: &Path,
    ) -> Result<(), Box<dyn Error>> {
        let build = resolve_build(name);
        let is_x64 = self.cfg.arch.is_x64();
        let cache = root.join(cache_folder(&build, is_x64));
        let folder = cache.to_str().ok_or("winver cache path is not UTF-8")?;

        for dll in CORE_DLLS {
            self.winver_dll(&cache, &build, dll)
                .map_err(|error| format!("{dll}: {error}"))?;
        }

        if self.cfg.winver_downloads {
            seed_data_files(&cache, is_x64);
            seed_loader_exe(&cache, is_x64);
        }
        self.cfg.winver = Some(build);
        self.cfg.set_maps_folder(folder);
        Ok(())
    }
}

/// Copy the NLS data files into `cache` from any already-extracted iso cache,
/// best-effort. These aren't on the symbol server but barely change between
/// builds, so reusing them is fine.
fn seed_data_files(cache: &Path, is_x64: bool) {
    // NLS code-page tables are architecture-independent, so either iso cache
    // works; prefer the matching arch, fall back to the other.
    let iso_caches: &[&str] = if is_x64 {
        &[
            "maps/iso/x86_64",
            "../../maps/iso/x86_64",
            "maps/iso/x86",
            "../../maps/iso/x86",
        ]
    } else {
        &[
            "maps/iso/x86",
            "../../maps/iso/x86",
            "maps/iso/x86_64",
            "../../maps/iso/x86_64",
        ]
    };
    for f in SEED_DATA_FILES {
        let dest = cache.join(f);
        if dest.is_file() {
            continue;
        }
        for src_dir in iso_caches {
            let src = Path::new(src_dir).join(f);
            if src.is_file() {
                let _ = fs::copy(&src, &dest);
                break;
            }
        }
    }
}

/// Copy `loader.exe` into `cache` from the bundled `maps/windows/<arch>/`
/// folder, best-effort. This placeholder host EXE is an mwemu support file (not
/// a symbol-server artifact) that shellcode loading uses as the PEB's main
/// image; without it the PEB ImageBase would point at a missing file.
pub(crate) fn seed_loader_exe(cache: &Path, is_x64: bool) {
    let dest = cache.join(EXE_NAME);
    if dest.is_file() {
        return;
    }
    // The bundled loader lives under maps/windows/<arch>/; try the CWD-relative
    // path and the one relative to the crate (tests run from the crate dir).
    let arch = if is_x64 { "x86_64" } else { "x86" };
    let candidates = [
        format!("maps/windows/{}", arch),
        format!("../../maps/windows/{}", arch),
    ];
    for src_dir in &candidates {
        let src = Path::new(src_dir).join(EXE_NAME);
        if src.is_file() {
            let _ = fs::copy(&src, &dest);
            return;
        }
    }
}

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

/// Follow symbol-server redirects without retrying a failed request.
fn http_get(url: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    http_get_once(url).map_err(|e| e as Box<dyn Error>)
}

fn http_get_once(url: &str) -> Result<Vec<u8>, Box<ureq::Error>> {
    // The TLS/HTTP stack (ureq/rustls/ring) dumps OCSP responses and HTTP headers
    // at debug level, which floods mwemu's output when running under -v. Drop the
    // global log level to Warn for the duration of the request and restore it
    // after, so the noise is suppressed regardless of how the consumer (CLI,
    // pymwemu, …) configured logging. (Fetches are serialized by FETCH_LOCK, so
    // this brief global change doesn't race with other winver downloads.)
    let prev_level = log::max_level();
    log::set_max_level(log::LevelFilter::Warn);
    let result = (|| -> Result<Vec<u8>, Box<ureq::Error>> {
        let resp = ureq::get(url)
            .set("User-Agent", USER_AGENT)
            .timeout(Duration::from_secs(60))
            .call()?;
        let mut bytes = Vec::new();
        resp.into_reader()
            .read_to_end(&mut bytes)
            .map_err(|e| Box::new(ureq::Error::from(e)))?;
        Ok(bytes)
    })();
    log::set_max_level(prev_level);
    result
}
