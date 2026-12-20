//! Additional libSystem (libc/pthread) stubs for macOS binaries. Nothing here
//! modifies the host: mutating filesystem calls only pretend to succeed.

use std::time::Duration;

use crate::api::abi::unix::UnixApi;
use crate::api::dispatch::ApiExit;
use crate::api::macos::libsystem::allocate_memory;
use crate::api::strconv::{IntegerKind, integer, parse_c_float};
use crate::api::unix::ApiResult;
use crate::api::unix::unix_exports;
use crate::api::unix::{MemoryAccess, MemoryError, memory, set_libc_result};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::sandbox::translate_unix;

const RAND_STATE_MAP: &str = "macos_rand_state";
const FAKE_CWD: &str = "/";
const FAKE_HOSTNAME: &str = "localhost";
const UTSNAME_FIELD: u64 = 256;

const CLOCK_REALTIME: u32 = 0;
const CLOCK_MONOTONIC_RAW: u32 = 4;
const CLOCK_MONOTONIC_RAW_APPROX: u32 = 5;
const CLOCK_MONOTONIC: u32 = 6;
const CLOCK_UPTIME_RAW: u32 = 8;
const CLOCK_UPTIME_RAW_APPROX: u32 = 9;
const EFAULT: u32 = 14;
const EINVAL: u32 = 22;

unix_exports! {
    LibSystem, |_name| {
        atoi => integer(_name, IntegerKind::Int, true),
        atol => integer(_name, IntegerKind::Long, true),
        atoll => integer(_name, IntegerKind::LongLong, true),
        strtol => integer(_name, IntegerKind::Long, false),
        strtoll => integer(_name, IntegerKind::LongLong, false),
        strtoimax => integer(_name, IntegerKind::LongLong, false),
        strtoul => integer(_name, IntegerKind::UnsignedLong, false),
        strtoull => integer(_name, IntegerKind::UnsignedLongLong, false),
        strtoumax => integer(_name, IntegerKind::UnsignedLongLong, false),
        strtoq => integer(_name, IntegerKind::LongLong, false),
        strtouq => integer(_name, IntegerKind::UnsignedLongLong, false),
        strtod => api_strtod(true),
        atof => api_strtod(false),
        strndup => api_strndup,
        toupper => change_case(true),
        tolower => change_case(false),
        abs => api_abs(true),
        labs => api_abs(false),
        llabs => api_abs(false),
        getcwd => api_getcwd,
        access => api_access,
        unlink => api_pretend_ok(_name),
        rmdir => api_pretend_ok(_name),
        mkdir => api_pretend_ok(_name),
        chmod => api_pretend_ok(_name),
        chdir => api_pretend_ok(_name),
        rename => api_pretend_ok(_name),
        alarm => api_alarm,
        sleep => api_sleep(_name, SleepInterval::Seconds),
        usleep => api_sleep(_name, SleepInterval::Microseconds),
        nanosleep => api_sleep(_name, SleepInterval::Timespec),
        gettimeofday => api_gettimeofday,
        clock_gettime => api_clock_gettime,
        srand => api_srand,
        srandom => api_srand,
        rand => api_rand(0x7fff_ffff),
        random => api_rand(0x7fff_ffff),
        arc4random => api_rand(u32::MAX as u64),
        arc4random_uniform => api_arc4random_uniform,
        arc4random_buf => api_arc4random_buf,
        fopen => api_fopen(_name),
        fdopen => api_fopen(_name),
        popen => api_fopen(_name),
        fclose => api_return(_name, 0),
        pclose => api_return(_name, 0),
        fgets => api_return(_name, 0),
        feof => api_return(_name, 1),
        fileno => api_return(_name, 1),
        dup => api_dup(false),
        dup2 => api_dup(true),
        pipe => api_return(_name, -1i64 as u64),
        perror => api_perror,
        gethostname => api_gethostname,
        uname => api_uname,
        sigaction => api_return(_name, 0),
        sigprocmask => api_return(_name, 0),
        sigemptyset => api_return(_name, 0),
        sigaddset => api_return(_name, 0),
        pthread_once => api_pthread_once,
    }
}

pub(super) fn trace(emu: &Emu, call: &str) {
    log::info!(
        "{}** {} macOS API {} {}",
        emu.colors.light_red,
        emu.pos,
        call,
        emu.colors.nc
    );
}

fn api_return(emu: &mut Emu, _call: UnixApi, name: &str, value: u64) -> ApiResult {
    trace(emu, &format!("{}() -> 0x{:x}", name, value));
    Ok(ApiExit::Return(value))
}

fn api_pretend_ok(emu: &mut Emu, call: UnixApi, name: &str) -> ApiResult {
    let path = emu.maps.read_string(call.arg(emu, 0)?);
    trace(
        emu,
        &format!("{}(\"{}\") -> 0 (host untouched)", name, path),
    );
    Ok(ApiExit::Return(0))
}

fn write_cstring(emu: &mut Emu, addr: u64, s: &[u8]) {
    emu.maps.write_bytes(addr, s);
    emu.maps.write_byte(addr + s.len() as u64, 0);
}

fn api_strtod(emu: &mut Emu, call: UnixApi, has_endptr: bool) -> ApiResult {
    let s_addr = call.arg(emu, 0)?;
    let s = emu.maps.read_string(s_addr);
    let (val, used) = parse_c_float(s.as_bytes());
    let endptr = if has_endptr { call.arg(emu, 1)? } else { 0 };
    if endptr != 0 {
        emu.maps.write_qword(endptr, s_addr + used as u64);
    }
    trace(emu, &format!("strtod(\"{}\") -> {}", s, val));
    Ok(ApiExit::Float(val))
}

fn api_strndup(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let limit = call.arg(emu, 1)?;
    let count = memory::length(emu, source, limit)?;
    let destination = allocate_memory(emu, count + 1).unwrap_or(0);
    trace(
        emu,
        &format!("strndup(0x{source:x}, {limit}) -> 0x{destination:x}"),
    );
    if destination != 0 {
        memory::terminated_copy(emu, destination, source, count)?;
    }
    Ok(ApiExit::Return(destination))
}

pub(super) fn change_case(emu: &mut Emu, call: UnixApi, upper: bool) -> ApiResult {
    let c = call.arg_u32(emu, 0)?;
    let r = match u8::try_from(c) {
        Ok(b) if upper => b.to_ascii_uppercase() as u64,
        Ok(b) => b.to_ascii_lowercase() as u64,
        Err(_) => c as u64,
    };
    Ok(ApiExit::Return(r))
}

fn api_abs(emu: &mut Emu, call: UnixApi, is_int: bool) -> ApiResult {
    let v = call.arg(emu, 0)?;
    let r = if is_int {
        (v as i32).wrapping_abs() as u32 as u64
    } else {
        (v as i64).wrapping_abs() as u64
    };
    Ok(ApiExit::Return(r))
}

fn api_getcwd(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let buf = call.arg(emu, 0)?;
    let size = call.arg(emu, 1)? as usize;
    trace(
        emu,
        &format!("getcwd(0x{:x}, {}) -> \"{}\"", buf, size, FAKE_CWD),
    );
    if buf == 0 || size <= FAKE_CWD.len() {
        return Ok(ApiExit::Return(0));
    }
    write_cstring(emu, buf, FAKE_CWD.as_bytes());
    Ok(ApiExit::Return(buf))
}

fn api_access(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let path = emu.maps.read_string(call.arg(emu, 0)?);
    let exists = translate_unix(&emu.cfg.rootfs, &path).is_ok_and(|host| host.exists());
    trace(emu, &format!("access(\"{}\") -> {}", path, exists));
    Ok(ApiExit::Return(if exists { 0 } else { -1i64 as u64 }))
}

fn api_alarm(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let seconds = call.arg_u32(emu, 0)?;
    let now = emu.guest_elapsed();
    let remaining = emu.processes.alarm_deadline.map_or(0, |deadline| {
        let left = deadline.saturating_sub(now);
        left.as_secs() + (left.subsec_nanos() != 0) as u64
    });
    emu.processes.alarm_deadline =
        (seconds != 0).then(|| now + Duration::from_secs(seconds as u64));
    trace(emu, &format!("alarm(seconds={seconds}) -> {remaining}"));
    Ok(ApiExit::Return(remaining))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SleepInterval {
    Seconds,
    Microseconds,
    Timespec,
}

fn api_sleep(emu: &mut Emu, call: UnixApi, name: &str, interval: SleepInterval) -> ApiResult {
    let duration = match interval {
        SleepInterval::Seconds => Duration::from_secs(call.arg_u32(emu, 0)? as u64),
        SleepInterval::Microseconds => Duration::from_micros(call.arg_u32(emu, 0)? as u64),
        SleepInterval::Timespec => {
            let request = call.arg(emu, 0)?;
            let Some((secs, nanos)) = emu
                .maps
                .read_qword(request)
                .zip(request.checked_add(8).and_then(|p| emu.maps.read_qword(p)))
            else {
                return time_error(emu, EFAULT);
            };
            if (secs as i64) < 0 || nanos >= 1_000_000_000 {
                return time_error(emu, EINVAL);
            }
            Duration::new(secs, nanos as u32)
        }
    };
    trace(emu, &format!("{name}({duration:?})"));
    if !duration.is_zero() {
        emu.sleep_guest_thread(duration);
    }
    Ok(ApiExit::Return(0))
}

fn time_error(emu: &mut Emu, error: u32) -> ApiResult {
    set_libc_result(emu, Err(error))
}

/// struct timeval on Darwin: { long tv_sec; int tv_usec; }
fn api_gettimeofday(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let tv = call.arg(emu, 0)?;
    let now = emu.guest_unix_time();
    if tv != 0 {
        emu.maps.write_qword(tv, now.as_secs());
        emu.maps.write_dword(tv + 8, now.subsec_micros());
    }
    trace(emu, &format!("gettimeofday() -> {}", now.as_secs()));
    Ok(ApiExit::Return(0))
}

/// struct timespec: { long tv_sec; long tv_nsec; }
fn api_clock_gettime(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let id = call.arg_u32(emu, 0)?;
    let ts = call.arg(emu, 1)?;
    let now = match id {
        CLOCK_REALTIME => emu.guest_unix_time(),
        CLOCK_MONOTONIC
        | CLOCK_MONOTONIC_RAW
        | CLOCK_MONOTONIC_RAW_APPROX
        | CLOCK_UPTIME_RAW
        | CLOCK_UPTIME_RAW_APPROX => emu.guest_elapsed(),
        _ => return time_error(emu, EINVAL),
    };
    if !emu.maps.validate_write_range(ts, 16) {
        return time_error(emu, EFAULT);
    }
    emu.maps.write_qword(ts, now.as_secs());
    emu.maps.write_qword(ts + 8, now.subsec_nanos() as u64);
    trace(emu, &format!("clock_gettime() -> {}", now.as_secs()));
    Ok(ApiExit::Return(0))
}

/// PRNG state lives in a tiny emulated map so it survives between calls
/// and is serialized with the rest of the emulator memory.
fn rand_state_addr(emu: &mut Emu) -> Result<u64, MemoryError> {
    if let Some(map) = emu.maps.get_map_by_name(RAND_STATE_MAP) {
        return Ok(map.get_base());
    }
    let size = size_of::<u64>() as u64;
    let failure = |address| MemoryError {
        address,
        size,
        access: MemoryAccess::Write,
    };
    let base = emu.maps.alloc(size).ok_or_else(|| failure(0))?;
    emu.maps
        .create_map(RAND_STATE_MAP, base, size, Permission::READ_WRITE)
        .map_err(|_| failure(base))?;
    memory::write(emu, base, &1u64.to_le_bytes())?;
    Ok(base)
}

/// Deterministic 64-bit LCG using the Knuth MMIX constants.
fn next_rand(emu: &mut Emu) -> Result<u64, MemoryError> {
    let addr = rand_state_addr(emu)?;
    let state = memory::read_u64(emu, addr, 0)?;
    let next = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    memory::write(emu, addr, &next.to_le_bytes())?;
    Ok(next >> 32)
}

fn api_srand(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let seed = call.arg_u32(emu, 0)? as u64;
    let addr = rand_state_addr(emu)?;
    memory::write(emu, addr, &seed.to_le_bytes())?;
    trace(emu, &format!("srand({seed})"));
    Ok(ApiExit::Void)
}

fn api_rand(emu: &mut Emu, _call: UnixApi, max: u64) -> ApiResult {
    let r = next_rand(emu)? & max;
    Ok(ApiExit::Return(r))
}

fn api_arc4random_uniform(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let bound = call.arg_u32(emu, 0)? as u64;
    let r = if bound == 0 {
        0
    } else {
        next_rand(emu)? % bound
    };
    Ok(ApiExit::Return(r))
}

fn api_arc4random_buf(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let buf = call.arg(emu, 0)?;
    let n = call.arg(emu, 1)?;
    memory::range(emu, buf, n, MemoryAccess::Write)?;
    for i in 0..n {
        let b = next_rand(emu)? as u8;
        emu.maps.write_byte(buf + i, b);
    }
    Ok(ApiExit::Void)
}

fn api_fopen(emu: &mut Emu, call: UnixApi, name: &str) -> ApiResult {
    let path = emu.maps.read_string(call.arg(emu, 0)?);
    trace(emu, &format!("{}(\"{}\") -> NULL", name, path));
    Ok(ApiExit::Return(0))
}

/// dup(fd) hands back fd itself; dup2(fd, target) returns target.
fn api_dup(emu: &mut Emu, call: UnixApi, is_dup2: bool) -> ApiResult {
    let fd = call.arg(emu, 0)?;
    let r = if is_dup2 { call.arg(emu, 1)? } else { fd };
    trace(emu, &format!("dup({}) -> {}", fd, r));
    Ok(ApiExit::Return(r))
}

fn api_perror(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let s = emu.maps.read_string(call.arg(emu, 0)?);
    let line = if s.is_empty() {
        "Unknown error\n".to_string()
    } else {
        format!("{}: Unknown error\n", s)
    };
    trace(emu, &format!("perror(\"{}\")", s));
    emu.emulated_stdout.extend_from_slice(line.as_bytes());
    Ok(ApiExit::Void)
}

fn api_gethostname(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let buf = call.arg(emu, 0)?;
    let len = call.arg(emu, 1)? as usize;
    if buf == 0 || len <= FAKE_HOSTNAME.len() {
        return Ok(ApiExit::Return(-1i64 as u64));
    }
    write_cstring(emu, buf, FAKE_HOSTNAME.as_bytes());
    trace(emu, &format!("gethostname() -> \"{}\"", FAKE_HOSTNAME));
    Ok(ApiExit::Return(0))
}

/// struct utsname on Darwin: five char[256] fields.
fn api_uname(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let buf = call.arg(emu, 0)?;
    let machine = if emu.cfg.arch.is_aarch64() {
        "arm64"
    } else {
        "x86_64"
    };
    let fields = [
        "Darwin",
        FAKE_HOSTNAME,
        "24.0.0",
        "Darwin Kernel Version 24.0.0",
        machine,
    ];
    for (i, f) in fields.iter().enumerate() {
        let addr = buf + i as u64 * UTSNAME_FIELD;
        emu.maps.memset(addr, 0, UTSNAME_FIELD as usize);
        write_cstring(emu, addr, f.as_bytes());
    }
    trace(emu, &format!("uname() -> Darwin {}", machine));
    Ok(ApiExit::Return(0))
}

/// pthread_once(once, init): run `init` the first time only. Darwin's
/// pthread_once_t is { long sig; char opaque[8]; }; the opaque word marks done.
fn api_pthread_once(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let once = call.arg(emu, 0)?;
    let init = call.arg(emu, 1)?;
    const DONE: u64 = size_of::<u64>() as u64;
    if memory::read_u64(emu, once, DONE)? != 0 {
        return Ok(ApiExit::Return(0));
    }
    memory::write_field(emu, once, DONE, &1u64.to_le_bytes())?;
    trace(
        emu,
        &format!("pthread_once(0x{:x}) -> calling 0x{:x}", once, init),
    );
    let result = if emu.cfg.arch.is_aarch64() {
        emu.aarch64_call64(init, &[])
    } else {
        emu.linux_call64(init, &[])
    };
    if let Err(e) = result {
        log::warn!("pthread_once: init routine failed: {}", e);
    }
    Ok(ApiExit::Return(0))
}
