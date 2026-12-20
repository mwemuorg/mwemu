use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::exception::types::ExceptionType;
use crate::maps::buffers::BufferKind;
use crate::maps::mem64::Permission;
use crate::threading::context::CrtThreadState;
use crate::winapi::catalog::Library;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::buffers;
use crate::winapi::common::memory::{pointer_size, read_array, read_pointer, write_pointer};
use crate::winapi::common::threads;
use crate::winapi::libraries::msvcrt::strings::{StringOp, string_operation};
use crate::windows::constants::crt::*;
use crate::windows::constants::errors::ERROR_NOT_ENOUGH_MEMORY;

const X87_PRECISION_SHIFT: u16 = 8;
const X87_PRECISION_MASK: u16 = 0b11 << X87_PRECISION_SHIFT;

const CRT_ALIGNMENT: u64 = 16;

const DEFAULT_RANDOM_SEED: u32 = 1;
const RANDOM_MULTIPLIER: u32 = 214013;
const RANDOM_INCREMENT: u32 = 2531011;
const RANDOM_SHIFT: u32 = 16;

pub(crate) fn malloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let value = buffers::allocate(emu, size, CRT_ALIGNMENT, 0, BufferKind::Crt).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn calloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let count = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let value = count
        .checked_mul(size)
        .and_then(|length| {
            let address = buffers::allocate(emu, length, CRT_ALIGNMENT, 0, BufferKind::Crt)?;
            if !emu.maps.fill_range(address, 0, length as usize) {
                buffers::free(emu, address, BufferKind::Crt);
                return None;
            }
            Some(address)
        })
        .unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    buffers::free(emu, address, BufferKind::Crt);
    Ok(ApiExit::Void)
}

pub(crate) fn realloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let value = buffers::reallocate(emu, address, size, BufferKind::Crt).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn aligned_malloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let alignment = call.arg(emu, 1)?;
    let value = buffers::allocate(emu, size, alignment, 0, BufferKind::Aligned).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn aligned_free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    buffers::free(emu, address, BufferKind::Aligned);
    Ok(ApiExit::Void)
}

pub(crate) fn msize(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let value = buffers::size(emu, address, BufferKind::Crt).unwrap_or(u64::MAX);
    Ok(ApiExit::Return(value))
}

/// cdecl exports leave x86 arguments for the caller to remove.
pub(crate) fn copy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let dest = call.arg(emu, 0)?;
    let src = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    if emu.maps.copy_range(dest, src, size as usize) {
        return Ok(ApiExit::Return(dest));
    }
    Ok(ApiExit::bad_address(emu))
}

pub(crate) fn fill(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let dest = call.arg(emu, 0)?;
    let value = call.arg_u8(emu, 1)?;
    let size = call.arg(emu, 2)?;
    if emu.maps.fill_range(dest, value, size as usize) {
        return Ok(ApiExit::Return(dest));
    }
    Ok(ApiExit::bad_address(emu))
}

pub(crate) fn task_alloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let value = buffers::allocate(emu, size, 16, 0, BufferKind::Task).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn task_realloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)?;
    let value = buffers::reallocate(emu, ptr, size, BufferKind::Task).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

pub(crate) fn task_free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    buffers::free(emu, ptr, BufferKind::Task);
    Ok(ApiExit::Return(0))
}

/// Normal cdecl math calls read stack arguments on x86 and XMM arguments on x64.
pub(crate) fn math_unary(emu: &mut Emu, call: WindowsAbi, operation: fn(f64) -> f64) -> ApiResult {
    let value = call.arg_f64(emu, 0, 0)?;
    let result = operation(value);
    log_api!(emu, "value={value} => {result}");
    Ok(ApiExit::Float(result))
}

pub(crate) fn math_binary(
    emu: &mut Emu,
    call: WindowsAbi,
    operation: fn(f64, f64) -> f64,
) -> ApiResult {
    let left = call.arg_f64(emu, 0, 0)?;
    let right = call.arg_f64(emu, 1, 2)?;
    let result = operation(left, right);
    log_api!(emu, "left={left} right={right} => {result}");
    Ok(ApiExit::Float(result))
}

/// Compiler _ftol helpers consume ST0 and return a signed integer in EDX:EAX.
pub(crate) fn float_to_integer(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let value = emu.fpu_mut().pop_f64();
    let limit = -(i64::MIN as f64);
    let result = if value.is_finite() && value >= -limit && value < limit {
        value.trunc() as i64
    } else {
        i64::MIN
    };
    log_api!(emu, "value={value} => {result}");
    Ok(ApiExit::Return64(result as u64))
}

#[derive(Clone, Copy)]
pub(crate) enum Runtime {
    Msvcrt,
    Ucrt,
}

impl From<Library> for Runtime {
    fn from(library: Library) -> Self {
        match library {
            Library::Ucrt => Self::Ucrt,
            _ => Self::Msvcrt,
        }
    }
}

impl Runtime {
    fn state(self, emu: &mut Emu) -> &mut CrtThreadState {
        let thread = &mut emu.threads[emu.current_thread_id].windows;
        match self {
            Self::Msvcrt => &mut thread.msvcrt,
            Self::Ucrt => &mut thread.ucrt,
        }
    }

    pub(crate) fn library(self) -> &'static str {
        match self {
            Self::Msvcrt => "msvcrt",
            Self::Ucrt => "ucrtbase",
        }
    }
}

pub(crate) fn is_universal_library(library: &str) -> bool {
    library == "ucrtbase" || library == "ucrtbase.dll" || library.starts_with("api-ms-win-crt-")
}

pub(crate) fn is_universal_section(library: &str, map: &str) -> bool {
    is_universal_library(library)
        && matches!(
            map.strip_prefix(library),
            Some(".text" | ".rdata" | "fothk")
        )
}

pub(crate) fn storage(emu: &mut Emu, name: &str, width: u64) -> Option<u64> {
    if let Some(map) = emu.maps.get_map_by_name(name) {
        return Some(map.get_base());
    }
    let base = emu.maps.alloc(width)?;
    emu.maps
        .create_map(name, base, width, Permission::READ_WRITE)
        .ok()?;
    Some(base)
}

fn configure_thread_locale(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let mode = call.arg_i32(emu, 0)?;
    if mode == -1 {
        // UCRT uses this private startup mode to change the process-wide locale policy.
        return Ok(ApiExit::Unsupported);
    }
    if !matches!(
        mode,
        0 | _ENABLE_PER_THREAD_LOCALE | _DISABLE_PER_THREAD_LOCALE
    ) {
        if record_errno(emu, runtime, EINVAL) {
            return Ok(ApiExit::Return(u32::MAX.into()));
        }
        return Ok(ApiExit::after_exception(emu));
    }
    let name = format!(
        "{}_thread_locale_{}",
        runtime.library(),
        emu.current_thread().id
    );
    let Some(cell) = storage(emu, &name, size_of::<u32>() as u64) else {
        if record_errno(emu, runtime, ENOMEM) {
            return Ok(ApiExit::Return(u32::MAX.into()));
        }
        return Ok(ApiExit::after_exception(emu));
    };
    let Some(enabled) = emu.maps.read_dword(cell) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if mode != 0
        && !emu
            .maps
            .write_dword(cell, u32::from(mode == _ENABLE_PER_THREAD_LOCALE))
    {
        return Ok(ApiExit::bad_address(emu));
    }
    let previous = if enabled != 0 {
        _ENABLE_PER_THREAD_LOCALE
    } else {
        _DISABLE_PER_THREAD_LOCALE
    };
    Ok(ApiExit::Return(previous as u64))
}

pub(crate) fn errno_address(emu: &mut Emu, runtime: Runtime) -> Option<u64> {
    let address = runtime.state(emu).errno_address;
    if address != 0 {
        return Some(address);
    }
    let address = buffers::allocate(
        emu,
        size_of::<i32>() as u64,
        size_of::<i32>() as u64,
        0,
        BufferKind::Crt,
    )?;
    if !emu.maps.write_bytes(address, &0i32.to_le_bytes()) {
        buffers::free(emu, address, BufferKind::Crt);
        return None;
    }
    runtime.state(emu).errno_address = address;
    Some(address)
}

pub(crate) fn record_errno(emu: &mut Emu, runtime: Runtime, value: i32) -> bool {
    if errno_address(emu, runtime)
        .is_some_and(|address| emu.maps.write_bytes(address, &value.to_le_bytes()))
    {
        true
    } else {
        emu.exception(ExceptionType::BadAddressDereferencing);
        false
    }
}

fn errno(emu: &mut Emu, _call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let Some(address) = errno_address(emu, runtime) else {
        return Ok(ApiExit::bad_address(emu));
    };
    log_api!(emu, "=> {address:#x}");
    Ok(ApiExit::Return(address))
}

fn set_errno(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let value = call.arg_i32(emu, 0)?;
    let Some(address) = errno_address(emu, runtime) else {
        return Ok(ApiExit::Return(ENOMEM as u64));
    };
    if !emu.maps.write_bytes(address, &value.to_le_bytes()) {
        return Ok(ApiExit::bad_address(emu));
    }
    log_api!(emu, "value={value}");
    Ok(ApiExit::Return(0))
}

fn get_errno(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let Some(address) = errno_address(emu, runtime) else {
        return Ok(ApiExit::Return(ENOMEM as u64));
    };
    // Invalid-parameter callbacks are not modeled; use the documented continuation result.
    let result = if output == 0 {
        if !emu.maps.write_bytes(address, &EINVAL.to_le_bytes()) {
            return Ok(ApiExit::bad_address(emu));
        }
        EINVAL
    } else {
        let Some(bytes) = read_array::<{ size_of::<i32>() }>(emu, address) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if !emu.maps.write_bytes(output, &bytes) {
            return Ok(ApiExit::bad_address(emu));
        }
        0
    };
    log_api!(emu, "output={output:#x} => {result}");
    Ok(ApiExit::Return(result as u64))
}

fn rand(emu: &mut Emu, _call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let state = runtime.state(emu);
    let seed = state
        .random_seed
        .unwrap_or(DEFAULT_RANDOM_SEED)
        .wrapping_mul(RANDOM_MULTIPLIER)
        .wrapping_add(RANDOM_INCREMENT);
    state.random_seed = Some(seed);
    let value = (seed >> RANDOM_SHIFT) & RAND_MAX;
    log_api!(emu, "=> {value}");
    Ok(ApiExit::Return(value as u64))
}

fn srand(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let seed = call.arg_u32(emu, 0)?;
    runtime.state(emu).random_seed = Some(seed);
    log_api!(emu, "seed={seed}");
    Ok(ApiExit::Void)
}

fn arm64_fpreset(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    let regs = emu.regs_aarch64_mut();
    regs.fpcr = 0;
    regs.fpsr = 0;
    Ok(ApiExit::Void)
}

fn controlfp_s(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [output, value, mask] = call.args(emu)?;
    log_api!(emu, "current={output:#x} value={value:#x} mask={mask:#x}");
    if emu.cfg.arch == Arch::X86 && output == 0 && mask as u32 == _MCW_PC {
        let precision = match (value as u32) & _MCW_PC {
            _PC_24 => Some(0),
            _PC_53 => Some(2),
            _PC_64 => Some(3),
            _ => None,
        };
        if let Some(precision) = precision {
            let word = emu.fpu().get_ctrl();
            emu.fpu_mut()
                .set_ctrl((word & !X87_PRECISION_MASK) | (precision << X87_PRECISION_SHIFT));
            return Ok(ApiExit::Return(0));
        }
    }
    Ok(ApiExit::Unsupported)
}

fn begin_thread(emu: &mut Emu, call: WindowsAbi, runtime: Runtime, extended: bool) -> ApiResult {
    let (start, stack, param, flags, id) = if extended {
        (
            call.arg(emu, 2)?,
            call.arg_u32(emu, 1)?,
            call.arg(emu, 3)?,
            call.arg_u32(emu, 4)?,
            call.arg(emu, 5)?,
        )
    } else {
        (
            call.arg(emu, 0)?,
            call.arg_u32(emu, 1)?,
            call.arg(emu, 2)?,
            0,
            0,
        )
    };
    let result = if start == 0 {
        Err(EINVAL)
    } else {
        threads::create(emu, [stack.into(), start, param, flags.into(), id]).map_err(|error| {
            if error == ERROR_NOT_ENOUGH_MEMORY {
                EAGAIN
            } else {
                EINVAL
            }
        })
    };
    match result {
        Ok(handle) => Ok(ApiExit::Return(handle)),
        Err(error) if record_errno(emu, runtime, error) => {
            Ok(ApiExit::Return(if extended { 0 } else { u64::MAX }))
        }
        Err(_) => Ok(ApiExit::after_exception(emu)),
    }
}

fn end_thread(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let code = if extended { call.arg_u32(emu, 0)? } else { 0 };
    threads::finish_thread(emu, code);
    Ok(if emu.process_terminated || emu.api_stopped() {
        ApiExit::Stopped
    } else {
        ApiExit::ControlTransferred
    })
}

fn set_app_type(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let value = call.arg_i32(emu, 0)?;
    if let Some(cell) = storage(
        emu,
        match runtime {
            Runtime::Msvcrt => "msvcrt_app_type",
            Runtime::Ucrt => "ucrt_app_type",
        },
        4,
    ) {
        emu.maps.write_dword(cell, value as u32);
    }
    Ok(ApiExit::Void)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    FileMode,
    CommitMode,
    NewMode,
    InvalidParameter,
    ThreadInvalidParameter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Address,
    Get,
    Set,
}

fn setting(
    emu: &mut Emu,
    call: WindowsAbi,
    setting: Setting,
    access: Access,
    runtime: Runtime,
) -> ApiResult {
    let is_handler = matches!(
        setting,
        Setting::InvalidParameter | Setting::ThreadInvalidParameter
    );
    let prefix = match runtime {
        Runtime::Ucrt => "ucrt",
        Runtime::Msvcrt => "msvcrt",
    };
    let key = if setting == Setting::ThreadInvalidParameter {
        format!("{prefix}_invalid_parameter_{}", emu.current_thread().id)
    } else if is_handler {
        format!("{prefix}_invalid_parameter")
    } else if setting == Setting::NewMode {
        format!("{prefix}_new_mode")
    } else if setting == Setting::CommitMode {
        format!("{prefix}_commode")
    } else {
        format!("{prefix}_fmode")
    };
    let width = if is_handler {
        pointer_size(emu)
    } else {
        size_of::<u32>() as u64
    };
    let initialize_fmode = setting == Setting::FileMode && emu.maps.get_map_by_name(&key).is_none();
    let Some(cell) = storage(emu, &key, width) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if initialize_fmode && !emu.maps.write_dword(cell, _O_TEXT as u32) {
        return Ok(ApiExit::bad_address(emu));
    }
    if access == Access::Address {
        return Ok(ApiExit::Return(cell));
    }
    let value = if is_handler {
        read_pointer(emu, cell)
    } else {
        emu.maps.read_dword(cell).map(u64::from)
    };
    let Some(previous) = value else {
        return Ok(ApiExit::bad_address(emu));
    };
    if access == Access::Set {
        let next = call.arg(emu, 0)?;
        if (setting == Setting::FileMode && !matches!(next as i32, _O_BINARY | _O_TEXT | _O_WTEXT))
            || (setting == Setting::NewMode && next as u32 > 1)
        {
            if record_errno(emu, runtime, EINVAL) {
                return Ok(ApiExit::Return(if setting == Setting::FileMode {
                    EINVAL as u64
                } else {
                    u32::MAX as u64
                }));
            }
            return Ok(ApiExit::after_exception(emu));
        }
        let ok = if is_handler {
            write_pointer(emu, cell, next)
        } else {
            emu.maps.write_dword(cell, next as u32)
        };
        if !ok {
            return Ok(ApiExit::bad_address(emu));
        }
    }
    Ok(ApiExit::Return(if setting == Setting::FileMode {
        0
    } else {
        previous
    }))
}

windows_exports! {
    Msvcrt, MEMORY, {
        memcpy => copy() trace("destination source size", true),
        memmove => copy() trace("destination source size", true),
        memset => fill() trace("destination value size", true),
        strrchr => string_operation(StringOp::FindLast, false, 2) trace("string character", true),
    }
}

windows_exports! {
    Msvcrt, EXPORTS, {
        malloc => malloc() trace("size", true),
        calloc => calloc() trace("count size", true),
        realloc => realloc() trace("address size", true),
        free => free() trace("address", false),
        _aligned_malloc => aligned_malloc() trace("size alignment", true),
        _aligned_free => aligned_free() trace("address", false),
        _msize => msize() trace("address", true),
    }
}

windows_exports! {
    Msvcrt, SETTINGS, |library| {
        _configthreadlocale => configure_thread_locale(Runtime::from(library)),
        _controlfp_s => controlfp_s(),
        _errno => errno(Runtime::from(library)),
        _get_errno => get_errno(Runtime::from(library)),
        _set_errno => set_errno(Runtime::from(library)),
        rand => rand(Runtime::from(library)),
        srand => srand(Runtime::from(library)),
        _beginthread => begin_thread(Runtime::from(library), false),
        _endthread => end_thread(false),
        _beginthreadex => begin_thread(Runtime::from(library), true),
        _endthreadex => end_thread(true),
        _set_app_type => set_app_type(Runtime::from(library)),
        __set_app_type => set_app_type(Runtime::from(library)),
        __p__commode => setting(Setting::CommitMode, Access::Address, Runtime::from(library)),
        __p__fmode => setting(Setting::FileMode, Access::Address, Runtime::from(library)),
        _set_fmode => setting(Setting::FileMode, Access::Set, Runtime::from(library)),
        _set_new_mode => setting(Setting::NewMode, Access::Set, Runtime::from(library)),
        _query_new_mode => setting(Setting::NewMode, Access::Get, Runtime::from(library)),
        _get_invalid_parameter_handler => setting(Setting::InvalidParameter, Access::Get, Runtime::from(library)),
        _set_invalid_parameter_handler => setting(Setting::InvalidParameter, Access::Set, Runtime::from(library)),
        _set_thread_local_invalid_parameter_handler => setting(Setting::ThreadInvalidParameter, Access::Set, Runtime::from(library)),
        _get_thread_local_invalid_parameter_handler => setting(Setting::ThreadInvalidParameter, Access::Get, Runtime::from(library)),
    } unsupported {
        "_iob",
        "_acmdln",
        "_wcmdln",
        "__setlc_active",
        "__unguarded_readlc_active",
        "_adjust_fdiv",
        "__lconv_init",
        "_lock",
        "_unlock",
        "ptr",
        "_EH_prolog",
        "_EH_prolog3",
        "_EH_prolog3_catch",
        "_EH_prolog3_GS",
        "_except_handler3",
        "_except_handler4",
        "_except_handler4_common",
        "__CxxFrameHandler",
        "__CxxFrameHandler3",
        "__CxxFrameHandler4",
        "_XcptFilter",
        "__CppXcptFilter",
        "_set_error_mode",
        "_set_se_translator",
        "__setusermatherr",
        "_set_new_handler",
        "set_terminate",
        "set_unexpected",
        "_controlfp",
        "swprintf",
        "sscanf",
        "sscanf_s",
        "_sscanf_s_l",
        "_snprintf_s",
        "sprintf_s",
        "_sprintf_p",
        "vwprintf",
        "wprintf",
        "__stdio_common_vsprintf",
        "__stdio_common_vsprintf_s",
        "__stdio_common_vsscanf",
        "_sprintf_l",
        "_setmode",
        "wcsftime",
        "localtime",
        "_localtime64",
        "_wsystem",
    }
}

windows_exports! {
    Msvcrt, ARM64, {
        _fpreset => arm64_fpreset(),
    }
}
