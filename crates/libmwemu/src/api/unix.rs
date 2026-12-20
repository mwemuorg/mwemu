use ahash::AHashMap;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::api::abi::take_return_address;
use crate::api::abi::unix::{ArgumentError, UnixApi};
use crate::api::dispatch::{ApiExit, Handler};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::serialization::Serialization;

pub(crate) const HOOK_STRIDE: u64 = size_of::<u32>() as u64;

pub(crate) mod memory;

#[derive(Clone, Copy)]
pub(crate) struct UnixExport {
    pub(crate) name: &'static str,
    pub(crate) body: fn(&mut Emu, UnixApi) -> ApiResult,
}

impl UnixExport {
    pub(crate) fn invoke(self, emu: &mut Emu) {
        Handler::unix(self.body).invoke(emu);
    }
}

pub(crate) struct Libc;
pub(crate) struct LibSystem;
pub(crate) struct Memory;

/// Keep the declaration order used by the loader. Synthetic addresses are
/// offsets into this array, including after a snapshot round trip.
pub(crate) struct UnixCatalog {
    entries: Vec<UnixExport>,
    by_name: AHashMap<&'static str, usize>,
}

impl UnixCatalog {
    pub(crate) fn new(groups: &[&[UnixExport]]) -> Self {
        let entries: Vec<_> = groups
            .iter()
            .flat_map(|group| group.iter().copied())
            .collect();
        let by_name = entries
            .iter()
            .enumerate()
            .map(|(i, entry)| (entry.name, i))
            .collect();
        Self { entries, by_name }
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &'static str> + Clone {
        self.entries.iter().map(|entry| entry.name)
    }

    pub(crate) fn at(&self, offset: u64) -> Option<UnixExport> {
        if !offset.is_multiple_of(HOOK_STRIDE) {
            return None;
        }
        let index = usize::try_from(offset / HOOK_STRIDE).ok()?;
        self.entries.get(index).copied()
    }

    pub(crate) fn resolve(&self, name: &str) -> Option<UnixExport> {
        self.entries.get(*self.by_name.get(name)?).copied()
    }
}

macro_rules! unix_exports {
    ($library:ident, |$name:ident| {
        $($id:ident $(as $alias:literal)? => $($handler:ident)::+ $(($($arg:expr),+))?,)*
    }) => {
        #[allow(non_upper_case_globals)]
        impl $crate::api::unix::$library {
            $(pub(crate) const $id: $crate::api::unix::UnixExport = {
                const NAME: &str = $crate::api::unix::unix_exports!(@name $id $($alias)?);
                $crate::api::unix::UnixExport {
                    name: NAME,
                    body: |emu, call| {
                        let $name = NAME;
                        $($handler)::+(emu, call $($(, $arg)+)?)
                    },
                }
            };)*
        }
        pub(crate) const EXPORTS: &[$crate::api::unix::UnixExport] = &[
            $($crate::api::unix::$library::$id,)*
        ];
    };
    (@name $id:ident) => { stringify!($id) };
    (@name $id:ident $alias:literal) => { $alias };
}

pub(crate) use unix_exports;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiCall {
    pub library: String,
    pub name: String,
    pub address: u64,
    pub pc: u64,
    pub stack_pointer: u64,
    pub thread_id: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApiStopReason {
    InvalidArgument(ArgumentError),
    InvalidReturnAddress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiFault {
    pub call: ApiCall,
    pub reason: ApiStopReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryAccess {
    Read,
    Write,
    ObjectBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryError {
    pub address: u64,
    pub size: u64,
    pub access: MemoryAccess,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFault {
    pub call: ApiCall,
    pub error: MemoryError,
}

pub(crate) type ApiResult = Result<ApiExit, ApiError>;

/// Unknown Unix library symbols retain the existing best-effort return.
pub(crate) fn unsupported(emu: &mut Emu) {
    if !emu.api_stopped() {
        UnixApi.set_return(emu, 0);
    }
}

pub(crate) enum ApiError {
    Argument(ArgumentError),
    Memory(MemoryError),
}

impl From<ArgumentError> for ApiError {
    fn from(error: ArgumentError) -> Self {
        Self::Argument(error)
    }
}

impl From<MemoryError> for ApiError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApiState {
    pub fault: Option<ApiFault>,
    // Keep the published V5 layout. NativeSnapshot stores memory faults separately.
    #[serde(skip)]
    pub memory_fault: Option<MemoryFault>,
    #[serde(skip)]
    pub(crate) restored_macho_symbols: HashMap<u64, String>,
    #[serde(skip)]
    entry: Option<ApiCall>,
}

impl ApiState {
    pub fn stopped(&self) -> bool {
        self.fault.is_some() || self.memory_fault.is_some()
    }

    /// Clearing diagnostics does not repair the frame or resume the call.
    pub fn clear_fault(&mut self) {
        self.fault = None;
        self.memory_fault = None;
        self.entry = None;
    }
}

pub(crate) fn begin_call(
    emu: &mut Emu,
    library: &str,
    name: &str,
    address: u64,
) -> Option<ApiCall> {
    let call = ApiCall {
        library: library.into(),
        name: name.into(),
        address,
        pc: emu.pc(),
        stack_pointer: emu.sp(),
        thread_id: emu.current_thread_id,
    };
    emu.unix_api.entry.replace(call)
}

pub(crate) fn end_call(emu: &mut Emu, previous: Option<ApiCall>) {
    emu.unix_api.entry = previous;
}

/// Direct gateway calls also need diagnostics, but intercepted calls already
/// retain the frame from before consuming the return address.
pub(crate) fn enter_gateway(emu: &mut Emu, library: &str, name: &str, address: u64) -> bool {
    if emu.unix_api.entry.is_some() {
        return false;
    }
    begin_call(emu, library, name, address);
    true
}

fn current_call(emu: &Emu) -> ApiCall {
    emu.unix_api.entry.clone().unwrap_or_else(|| ApiCall {
        library: "unknown".into(),
        name: "direct handler".into(),
        address: emu.pc(),
        pc: emu.pc(),
        stack_pointer: emu.sp(),
        thread_id: emu.current_thread_id,
    })
}

fn halt(emu: &mut Emu, call: &ApiCall) {
    emu.set_pc(call.pc);
    emu.set_sp(call.stack_pointer);
    emu.force_break = true;
    emu.is_running.store(0, Ordering::Relaxed);
    if emu.cfg.dump_on_exit
        && let Some(filename) = emu.cfg.dump_filename.as_deref()
        && let Err(e) = Serialization::dump(emu, filename)
    {
        log::error!("dump failed: {e}");
    }
}

fn stop(emu: &mut Emu, reason: ApiStopReason) {
    if emu.unix_api.stopped() {
        return;
    }
    let call = current_call(emu);
    log::error!(
        "stopping at {}!{} (0x{:x}): {:?}",
        call.library,
        call.name,
        call.address,
        reason
    );
    emu.unix_api.fault = Some(ApiFault {
        call: call.clone(),
        reason,
    });
    halt(emu, &call);
}

pub(crate) fn argument_fault(emu: &mut Emu, error: ArgumentError) {
    stop(emu, ApiStopReason::InvalidArgument(error));
}

pub(crate) fn fault(emu: &mut Emu, error: impl Into<ApiError>) {
    match error.into() {
        ApiError::Argument(error) => argument_fault(emu, error),
        ApiError::Memory(error) => {
            if emu.unix_api.stopped() {
                return;
            }
            let call = current_call(emu);
            log::error!(
                "stopping at {}!{} (0x{:x}): {:?}",
                call.library,
                call.name,
                call.address,
                error
            );
            emu.unix_api.memory_fault = Some(MemoryFault {
                call: call.clone(),
                error,
            });
            halt(emu, &call);
        }
    }
}

pub(crate) fn consume_return(emu: &mut Emu) -> bool {
    if take_return_address(emu) {
        true
    } else {
        stop(emu, ApiStopReason::InvalidReturnAddress);
        false
    }
}

/// End a handler on a frame or memory error; internal fallible helpers use `?`.
macro_rules! api_try {
    ($emu:expr, $read:expr) => {
        match $read {
            Ok(value) => value,
            Err(error) => {
                $crate::api::unix::fault($emu, error);
                return;
            }
        }
    };
}

pub(crate) use api_try;

/// Keep the capture available to library callers after the root process exits.
pub(crate) fn print_stdout(emu: &Emu) {
    if !emu.processes.in_child() && !emu.emulated_stdout.is_empty() {
        print!("{}", String::from_utf8_lossy(&emu.emulated_stdout));
    }
}

pub(crate) fn errno_location(emu: &mut Emu, _call: UnixApi, name: &str) -> ApiResult {
    let address = errno_address(emu)?;
    log::info!(
        "{}** {} Unix API {name} => {address:#x} {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    Ok(ApiExit::Return(address))
}

pub(crate) fn errno_address(emu: &mut Emu) -> Result<u64, MemoryError> {
    let name = format!("unix_errno_{:x}", emu.current_thread().id);
    if let Some(map) = emu.maps.get_map_by_name(&name) {
        return Ok(map.get_base());
    }
    let size = size_of::<i32>() as u64;
    let failure = |address| MemoryError {
        address,
        size,
        access: MemoryAccess::Write,
    };
    let base = emu.maps.alloc(size).ok_or_else(|| failure(0))?;
    emu.maps
        .create_map(&name, base, size, Permission::READ_WRITE)
        .map_err(|_| failure(base))?;
    if let Err(error) = memory::write(emu, base, &0i32.to_le_bytes()) {
        emu.maps.dealloc(base);
        return Err(error);
    }
    Ok(base)
}

pub(crate) fn set_errno(emu: &mut Emu, error: u32) -> Result<(), MemoryError> {
    let address = errno_address(emu)?;
    memory::write(emu, address, &error.to_le_bytes())
}

/// libc translates a syscall error into per-thread errno and a -1 result.
pub(crate) fn set_libc_result(emu: &mut Emu, result: Result<u64, u32>) -> ApiResult {
    let value = match result {
        Ok(value) => value,
        Err(errno) => {
            set_errno(emu, errno)?;
            u64::MAX
        }
    };
    Ok(ApiExit::Return(value))
}

pub(crate) fn getpid(emu: &mut Emu, _call: UnixApi) -> ApiResult {
    log::info!("{} Unix API getpid: {}", emu.pos, emu.processes.pid);
    Ok(ApiExit::Return(emu.processes.pid))
}

pub(crate) fn getppid(emu: &mut Emu, _call: UnixApi) -> ApiResult {
    log::info!("{} Unix API getppid: {}", emu.pos, emu.processes.ppid);
    Ok(ApiExit::Return(emu.processes.ppid))
}

pub(crate) fn getpagesize(emu: &mut Emu, _call: UnixApi) -> ApiResult {
    Ok(ApiExit::Return(PAGE_SIZE))
}

pub(crate) fn sysconf(emu: &mut Emu, call: UnixApi) -> ApiResult {
    const DARWIN_SC_NGROUPS_MAX: i32 = 4;
    const DARWIN_SC_PAGESIZE: i32 = 29;
    const LINUX_SC_NGROUPS_MAX: i32 = 3;
    const LINUX_SC_PAGESIZE: i32 = 30;
    const EINVAL: u32 = 22;
    let name = call.arg_i32(emu, 0)?;
    let value = match (emu.os.is_linux(), name) {
        (true, LINUX_SC_PAGESIZE) | (false, DARWIN_SC_PAGESIZE) => PAGE_SIZE,
        (true, LINUX_SC_NGROUPS_MAX) => 65536,
        (false, DARWIN_SC_NGROUPS_MAX) => 16,
        _ => {
            set_errno(emu, EINVAL)?;
            u64::MAX
        }
    };
    log::trace!("{} sysconf({name}): {value:#x}", emu.pos);
    Ok(ApiExit::Return(value))
}
