use std::cmp;
use std::fs;
use std::path::Path;

use super::{libc_extra, process, pthread, sync};
use crate::api::abi::unix::{UnixApi, VariadicConvention::Darwin};
use crate::api::macos::globals::{FILE_BUFFER, FILE_CAPACITY, FILE_CURRENT, FILE_WRITE_SPACE};
use crate::api::macos::libc_extra::change_case;
use crate::api::unix::{self, MemoryAccess, MemoryError, api_try, memory};
use crate::api::{Handler, HandlerRegistry, api_handlers, printf};
use crate::emu::Emu;
use crate::kernel::heap::Region;
use crate::maps::mem64::Permission;
use crate::sandbox::translate_unix;
use crate::syscall::macos::bsd::{self, Operation};
use crate::threading::process::{exit_status, signal_status};

const SIGABRT: u64 = 6;
const SIGALRM: u64 = 14;

const LARGE_ALLOC_THRESHOLD: u64 = 0x8000;

/// Allocates from the O1Heap arena for small sizes, maps a dedicated
/// region otherwise (same threshold as kernel32!HeapAlloc).
pub(super) fn allocate_memory(emu: &mut Emu, size: u64) -> Option<u64> {
    if size < LARGE_ALLOC_THRESHOLD {
        return emu.heap_mut()?.allocate(size as usize);
    }

    let allocation = emu.maps.alloc(size)?;
    emu.maps
        .create_map(
            &format!("alloc_{:x}", allocation),
            allocation,
            size,
            Permission::READ_WRITE,
        )
        .ok()?;
    Some(allocation)
}

/// Classification of a pointer allocated by `allocate_memory`.
enum AllocKind {
    Arena { size: usize },
    Map { base: u64, size: usize },
    Invalid,
}

fn classify(emu: &Emu, addr: u64) -> AllocKind {
    if let Some(heap) = emu.heap_arenas.first()
        && let Some(size) = heap.allocation_size(addr)
    {
        return AllocKind::Arena { size };
    }

    match emu.maps.get_mem_by_addr(addr) {
        Some(mem) if mem.get_base() == addr && mem.get_name().starts_with("alloc_") => {
            AllocKind::Map {
                base: addr,
                size: mem.size(),
            }
        }
        _ => AllocKind::Invalid,
    }
}

/// Releases a pointer allocated by `allocate_memory` (or any alloc_ map).
fn release(emu: &mut Emu, addr: u64) {
    match classify(emu, addr) {
        AllocKind::Arena { .. } => {
            if let Some(heap) = emu.heap_arenas.first_mut() {
                heap.free(addr);
            }
        }
        AllocKind::Map { base, .. } => emu.maps.dealloc(base),
        AllocKind::Invalid => {}
    }
}

pub(crate) const HOOK_MAP: &str = "libSystem.B.mwemu";

const HANDLERS: HandlerRegistry = api_handlers!(|emu, _name| {
    "printf" | "vprintf" => api_printf(emu, _name, PrintTarget::Stdout),
    "fprintf" | "vfprintf" => api_printf(emu, _name, PrintTarget::Stream),
    "sprintf" | "vsprintf" => api_printf(emu, _name, PrintTarget::Buffer),
    "snprintf" | "vsnprintf" => api_printf(emu, _name, PrintTarget::SizedBuffer),
    "asprintf" => api_asprintf(emu),
    "devname" => api_devname(emu),
    "fmtcheck" => api_fmtcheck(emu),
    "strvis" => api_strvis(emu),
    "ttyname" => api_ttyname(emu),
    "puts" => api_puts(emu),
    "putchar" => api_putchar(emu),
    "exit" | "_exit" => api_exit(emu),
    "abort" => api_abort(emu),
    "malloc" | "malloc_type_malloc" => api_malloc(emu),
    "calloc" => api_calloc(emu),
    "realloc" => api_realloc(emu),
    "free" => api_free(emu),
    "atexit" => api_atexit(emu),
    "write" => bsd_call(emu, Operation::Write, 3),
    "read" => bsd_call(emu, Operation::Read, 3),
    "open" => bsd_call(emu, Operation::Open, 2),
    "close" => bsd_call(emu, Operation::Close, 1),
    "strdup" => api_strdup(emu),
    "strsep" => api_strsep(emu),
    "mmap" => bsd_call(emu, Operation::Mmap, 6),
    "munmap" => bsd_call(emu, Operation::Munmap, 2),
    "mprotect" => bsd_call(emu, Operation::Mprotect, 3),
    "madvise" => api_madvise(emu),
    "bsearch" => api_bsearch(emu),
    "qsort" => api_qsort(emu),

    "setlocale" => api_setlocale(emu),
    "getenv" => api_getenv(emu),
    "setenv" => api_setenv(emu),
    "isatty" => api_isatty(emu),
    "ioctl" => bsd_call(emu, Operation::Ioctl, 2),
    "getopt" | "getopt_long" => api_getopt_long(emu),
    "signal" => api_signal(emu),
    "kill" => api_kill(emu),
    "getuid" => bsd_call(emu, Operation::Getuid, 0),
    "geteuid" => bsd_call(emu, Operation::Getuid, 0),
    "getgid" => bsd_call(emu, Operation::Getgid, 0),
    "getegid" => bsd_call(emu, Operation::Getgid, 0),
    "getpwuid" => api_getpwuid(emu),
    "getpwnam" => api_getpwnam(emu),
    "getgrgid" => api_getgrgid(emu),
    "getgroups" => bsd_call(emu, Operation::Getgroups, 2),
    "getgrouplist_2" => api_getgrouplist_2(emu),
    "getlogin" => api_getlogin(emu),
    "getaudit_addr" => api_getaudit_addr(emu),
    "sysconf" => unix::sysconf(emu),
    "getpagesize" => unix::getpagesize(emu),
    "__error" => unix::errno_location(emu, _name),
    "__stack_chk_fail" => api___stack_chk_fail(emu),
    "__maskrune" => api___maskrune(emu),
    "__tolower" => change_case(emu, false),
    "__assert_rtn" => api___assert_rtn(emu),
    "err" => api_err(emu),
    "errx" => api_errx(emu),
    "warn" => api_warn(emu),
    "warnx" => api_warnx(emu),
    "strerror" => api_strerror(emu),
    "fflush" => api_fflush(emu),
    "__swbuf" => api___swbuf(emu),
    "fputc" => api_fputc(emu),
    "fputs" => api_fputs(emu),
    "fwrite" => api_fwrite(emu),
    "ferror" => api_ferror(emu),
    "strcoll" => api_strcoll(emu),
    "time" => api_time(emu),
    "localtime" => api_localtime(emu),
    "strftime" => api_strftime(emu),
    "readlink" => api_readlink(emu),
    "strmode" => api_strmode(emu),
    "user_from_uid" => api_user_from_uid(emu),
    "group_from_gid" => api_group_from_gid(emu),
    "reallocf" => api_realloc(emu),
    "nl_langinfo" => api_nl_langinfo(emu),
    "mbrtowc" => api_mbrtowc(emu),
    "wcwidth" => api_wcwidth(emu),
    "getbsize" => api_getbsize(emu),
    "fflagstostr" => api_fflagstostr(emu),
    "compat_mode" => api_compat_mode(emu),
    "sysctl" => api_sysctl(emu),
    "sysctlbyname" => api_sysctlbyname(emu),
    "getxattr" => api_getxattr(emu),
    "listxattr" => api_listxattr(emu),
    "humanize_number" => api_humanize_number(emu),
    "strtonum" => api_strtonum(emu),
    "uuid_unparse_upper" => api_uuid_unparse_upper(emu),
    "mbr_identifier_translate" => api_mbr_identifier_translate(emu),

    // termcap
    "tgetent" | "tgetstr" | "tgoto" | "tputs" => zero_stub(emu, _name),

    // FTS filesystem traversal ($INODE64 variants)
    "fts_open$INODE64" | "fts_open" => api_fts_open(emu),
    "fts_read$INODE64" | "fts_read" => api_fts_read(emu),
    "fts_close$INODE64" | "fts_close" => api_fts_close(emu),
    "fts_set$INODE64" | "fts_set" => api_fts_set(emu),
    "fts_children$INODE64" | "fts_children" => api_fts_children(emu),

    // stat family ($INODE64 variants)
    "stat$INODE64" | "stat" | "stat64" => api_stat(emu),
    "lstat$INODE64" | "lstat" | "lstat64" => api_lstat(emu),
    "fstat$INODE64" | "fstat" | "fstat64" => api_fstat(emu),
});

const REGISTRIES: &[HandlerRegistry] = &[
    memory::HANDLERS,
    HANDLERS,
    process::HANDLERS,
    pthread::HANDLERS,
    sync::HANDLERS,
    libc_extra::HANDLERS,
];

pub(crate) fn exports() -> impl Iterator<Item = &'static str> {
    REGISTRIES
        .iter()
        .flat_map(|registry| registry.names.iter().copied())
}

pub(crate) fn is_guarded(name: &str) -> bool {
    name.starts_with("acl_")
}

fn resolve(name: &str) -> Option<Handler> {
    REGISTRIES
        .iter()
        .find_map(|registry| registry.find(name))
        .or_else(|| is_guarded(name).then_some(zero_stub))
}

pub fn gateway(symbol: &str, emu: &mut Emu) {
    // Mach-O adds one underscore to the C name. Direct callers may use either spelling.
    let name = symbol.strip_prefix('_').unwrap_or(symbol);
    if let Some(handler) = resolve(name) {
        handler(emu, name);
    } else if let Some(handler) = resolve(symbol) {
        handler(emu, symbol);
    } else {
        unsupported(emu, symbol);
    }
}

enum PrintTarget {
    Stdout,
    Stream,
    Buffer,
    SizedBuffer,
}

fn api_printf(emu: &mut Emu, name: &str, target: PrintTarget) {
    let call = UnixApi;
    let (format_index, buffer) = match target {
        PrintTarget::Stdout => (0, None),
        PrintTarget::Stream => {
            let _stream = api_try!(emu, call.arg(emu, 0));
            (1, None)
        }
        PrintTarget::Buffer => (1, Some((api_try!(emu, call.arg(emu, 0)), u64::MAX))),
        PrintTarget::SizedBuffer => {
            let dest = api_try!(emu, call.arg(emu, 0));
            let size = api_try!(emu, call.arg(emu, 1));
            (2, Some((dest, size)))
        }
    };
    let format = api_try!(emu, call.arg(emu, format_index));
    let first = format_index + 1;
    let result = if name.starts_with('v') {
        let list = api_try!(emu, call.arg(emu, first));
        api_try!(emu, printf::format_darwin_list(emu, format, list))
    } else {
        api_try!(emu, printf::format(emu, format, first, Darwin))
    };
    let len = result.len() as u64;
    log::info!("macOS API {name} format={format:#x} output={result:?} length={len}");
    if let Some((dest, size)) = buffer {
        if size != 0 {
            let mut bytes = result.into_bytes();
            bytes.truncate(len.min(size - 1) as usize);
            bytes.push(0);
            api_try!(emu, memory::write(emu, dest, &bytes));
        }
    } else {
        emu.emulated_stdout.extend_from_slice(result.as_bytes());
    }
    call.set_return(emu, len);
}

fn api_asprintf(emu: &mut Emu) {
    let call = UnixApi;
    let ret_ptr = api_try!(emu, call.arg(emu, 0));
    let fmt_addr = api_try!(emu, call.arg(emu, 1));
    let result = api_try!(emu, printf::format(emu, fmt_addr, 2, Darwin));
    let s = alloc_string(emu, &result);
    emu.maps.write_qword(ret_ptr, s);
    log::info!(
        "{}** {} macOS API asprintf(\"{}\") -> \"{}\" {}",
        emu.colors.light_red,
        emu.pos,
        emu.maps.read_string(fmt_addr),
        result,
        emu.colors.nc
    );
    call.set_return(emu, result.len() as u64);
}

fn api_fmtcheck(emu: &mut Emu) {
    let call = UnixApi;
    let fmt_suspect = api_try!(emu, call.arg(emu, 0));
    let _fmt_default = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API fmtcheck() -> fmt_suspect {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, fmt_suspect);
}

fn api_devname(emu: &mut Emu) {
    let call = UnixApi;
    let dev = api_try!(emu, call.arg_u32(emu, 0));
    let _mode = api_try!(emu, call.arg(emu, 1));
    let name = if dev == 0xFFFFFFFF { "??" } else { "ttys000" };
    let s = alloc_string(emu, name);
    log::info!(
        "{}** {} macOS API devname(0x{:x}) -> \"{}\" {}",
        emu.colors.light_red,
        emu.pos,
        dev,
        name,
        emu.colors.nc
    );
    call.set_return(emu, s);
}

fn api_strvis(emu: &mut Emu) {
    let call = UnixApi;
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let _flag = api_try!(emu, call.arg(emu, 2));
    let s = emu.maps.read_string(src);
    let len = s.len();
    for (i, b) in s.bytes().enumerate() {
        emu.maps.write_byte(dst + i as u64, b);
    }
    emu.maps.write_byte(dst + len as u64, 0);
    call.set_return(emu, len as u64);
}

fn api_ttyname(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg(emu, 0));
    if fd == 0 {
        let s = alloc_string(emu, "/dev/ttys000");
        log::info!(
            "{}** {} macOS API ttyname({}) -> \"/dev/ttys000\" {}",
            emu.colors.light_red,
            emu.pos,
            fd,
            emu.colors.nc
        );
        call.set_return(emu, s);
    } else {
        log::info!(
            "{}** {} macOS API ttyname({}) -> NULL {}",
            emu.colors.light_red,
            emu.pos,
            fd,
            emu.colors.nc
        );
        call.set_return(emu, 0);
    }
}

fn api_puts(emu: &mut Emu) {
    let call = UnixApi;
    let s_addr = api_try!(emu, call.arg(emu, 0));
    let s = emu.maps.read_string(s_addr);
    log::info!(
        "{}** {} macOS API puts(\"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        s,
        emu.colors.nc
    );
    emu.emulated_stdout.extend_from_slice(s.as_bytes());
    emu.emulated_stdout.push(b'\n');
    call.set_return(emu, 0);
}

fn api_putchar(emu: &mut Emu) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg_u8(emu, 0));
    log::info!(
        "{}** {} macOS API putchar('{}') {}",
        emu.colors.light_red,
        emu.pos,
        c as char,
        emu.colors.nc
    );
    emu.emulated_stdout.push(c);
    call.set_return(emu, c as u64);
}

impl Emu {
    /// Deliver the default SIGALRM action between instructions. Exiting a child
    /// restores the parent, so the caller must fetch its PC again.
    #[inline]
    pub(crate) fn deliver_macos_alarm(&mut self) -> bool {
        let Some(deadline) = self.processes.alarm_deadline else {
            return false;
        };
        if self.guest_elapsed() < deadline {
            return false;
        }
        self.processes.alarm_deadline = None;
        end_process(self, signal_status(SIGALRM));
        true
    }
}

fn api_exit(emu: &mut Emu) {
    let call = UnixApi;
    let status = api_try!(emu, call.arg(emu, 0));
    api_try!(emu, flush_file_buffer_to_stdout(emu));
    unix::print_stdout(emu);
    log::info!(
        "{}** {} macOS API exit({}) {}",
        emu.colors.light_red,
        emu.pos,
        status,
        emu.colors.nc
    );
    end_process(emu, exit_status(status));
}

/// End the process; if it was a forked child, its parent resumes with
/// fork() returning the child's pid.
fn end_process(emu: &mut Emu, wait_status: u64) {
    let call = UnixApi;
    if let Some(child) = emu.process_exit(wait_status) {
        process::run_atfork(emu, process::AtForkPhase::Parent);
        log::info!(
            "{}** {} macOS child pid {} ended, parent pid {} resumes {}",
            emu.colors.light_red,
            emu.pos,
            child,
            emu.processes.pid,
            emu.colors.nc
        );
        call.set_return(emu, child);
    }
}

fn api_abort(emu: &mut Emu) {
    log::info!(
        "{}** {} macOS API abort() {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    end_process(emu, signal_status(SIGABRT));
}

fn api_malloc(emu: &mut Emu) {
    let call = UnixApi;
    let size = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API malloc({}) {}",
        emu.colors.light_red,
        emu.pos,
        size,
        emu.colors.nc
    );
    if size > 0 {
        let base = if emu.cfg.memory_guard {
            emu.kernel_alloc(Region::Slab, size, "malloc", "malloc", false)
        } else {
            match allocate_memory(emu, size) {
                Some(a) => a,
                None => {
                    log::error!("macOS malloc: out of memory (size=0x{:x})", size);
                    call.set_return(emu, 0);
                    return;
                }
            }
        };
        log::info!("  -> 0x{:x}", base);
        call.set_return(emu, base);
    } else {
        call.set_return(emu, 0);
    }
}

fn api_calloc(emu: &mut Emu) {
    let call = UnixApi;
    let count = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    let total = count.saturating_mul(size);
    log::info!(
        "{}** {} macOS API calloc({}, {}) {}",
        emu.colors.light_red,
        emu.pos,
        count,
        size,
        emu.colors.nc
    );
    if total > 0 {
        let base = if emu.cfg.memory_guard {
            emu.kernel_alloc(Region::Slab, total, "malloc", "calloc", true)
        } else {
            let Some(b) = allocate_memory(emu, total) else {
                log::error!("macOS calloc: out of memory (size=0x{:x})", total);
                call.set_return(emu, 0);
                return;
            };
            for i in 0..total {
                emu.maps.write_byte(b + i, 0);
            }
            b
        };
        log::info!("  -> 0x{:x}", base);
        call.set_return(emu, base);
    } else {
        call.set_return(emu, 0);
    }
}

fn api_realloc(emu: &mut Emu) {
    let call = UnixApi;
    let ptr = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API realloc(0x{:x}, {}) {}",
        emu.colors.light_red,
        emu.pos,
        ptr,
        size,
        emu.colors.nc
    );
    if size == 0 {
        if ptr != 0 && emu.cfg.memory_guard {
            emu.kernel_free(ptr, "realloc");
        }
        call.set_return(emu, 0);
        return;
    }
    let base = if emu.cfg.memory_guard {
        emu.kernel_alloc(Region::Slab, size, "malloc", "realloc", false)
    } else {
        match allocate_memory(emu, size) {
            Some(addr) => addr,
            None => {
                log::error!("macOS realloc: out of memory (size=0x{:x})", size);
                call.set_return(emu, 0);
                return;
            }
        }
    };
    if ptr != 0 {
        for i in 0..size {
            match emu.maps.read_byte(ptr + i) {
                Some(b) => emu.maps.write_byte(base + i, b),
                None => break,
            };
        }
        if emu.cfg.memory_guard {
            emu.kernel_free(ptr, "realloc");
        } else {
            release(emu, ptr);
        }
    }
    log::info!("  -> 0x{:x}", base);
    call.set_return(emu, base);
}

fn api_free(emu: &mut Emu) {
    let call = UnixApi;
    let ptr = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API free(0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        ptr,
        emu.colors.nc
    );
    if emu.cfg.memory_guard {
        emu.kernel_free(ptr, "free");
    } else {
        release(emu, ptr);
    }
}

fn api_atexit(emu: &mut Emu) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API atexit() {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn bsd_call(emu: &mut Emu, operation: Operation, fixed: usize) {
    let call = UnixApi;
    let mut args = [0; 6];
    for (index, value) in args.iter_mut().take(fixed).enumerate() {
        *value = api_try!(emu, call.arg(emu, index));
    }
    if matches!(operation, Operation::Ioctl) && bsd::ioctl_has_output(args[1]) {
        args[2] = api_try!(emu, call.integer_vararg(emu, 2, 0, Darwin));
    }
    let result = operation.run(emu, args);
    unix::set_libc_result(emu, result);
}

fn api_bsearch(emu: &mut Emu) {
    let call = UnixApi;
    let key_ptr = api_try!(emu, call.arg(emu, 0));
    let base_ptr = api_try!(emu, call.arg(emu, 1));
    let nel = api_try!(emu, call.arg(emu, 2)) as usize;
    let width = api_try!(emu, call.arg(emu, 3)) as usize;
    let _compar = api_try!(emu, call.arg(emu, 4));

    // The key is typically a pointer to a string (e.g. keyword lookup in ps).
    // Read the key string via dereferencing the key pointer.
    if nel == 0 || width == 0 {
        call.set_return(emu, 0);
        return;
    }
    let key_str_ptr = api_try!(emu, memory::read_u64(emu, key_ptr, 0));
    let key_str = if key_str_ptr != 0 {
        emu.maps.read_string(key_str_ptr)
    } else {
        emu.maps.read_string(key_ptr)
    };

    // Linear scan: each element's first 8 bytes are a pointer to its name string.
    let mut found: u64 = 0;
    let table_size = nel.saturating_mul(width) as u64;
    api_try!(
        emu,
        memory::range(emu, base_ptr, table_size, MemoryAccess::Read)
    );
    for i in 0..nel {
        let elem_addr = base_ptr + (i * width) as u64;
        let name_ptr = api_try!(emu, memory::read_u64(emu, elem_addr, 0));
        if name_ptr == 0 {
            continue;
        }
        let name = emu.maps.read_string(name_ptr);
        if name == key_str {
            found = elem_addr;
            break;
        }
    }

    log::info!(
        "{}** {} macOS API bsearch(\"{}\", 0x{:x}, {}, {}) -> 0x{:x} {}",
        emu.colors.light_red,
        emu.pos,
        key_str,
        base_ptr,
        nel,
        width,
        found,
        emu.colors.nc
    );
    call.set_return(emu, found);
}

fn api_qsort(emu: &mut Emu) {
    let call = UnixApi;
    let _base = api_try!(emu, call.arg(emu, 0));
    let nel = api_try!(emu, call.arg(emu, 1));
    let _width = api_try!(emu, call.arg(emu, 2));
    let _compar = api_try!(emu, call.arg(emu, 3));
    log::info!(
        "{}** {} macOS API qsort({} elements) -> no-op {}",
        emu.colors.light_red,
        emu.pos,
        nel,
        emu.colors.nc
    );
}

fn api_strdup(emu: &mut Emu) {
    let call = UnixApi;
    let source = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, memory::length(emu, source, u64::MAX)) + 1;
    let destination = if emu.cfg.memory_guard {
        emu.kernel_alloc(Region::Slab, size, "malloc", "strdup", false)
    } else {
        allocate_memory(emu, size).unwrap_or(0)
    };
    log::info!(
        "{}** {} macOS API strdup(0x{source:x}) -> 0x{destination:x} {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    if destination != 0 {
        api_try!(emu, memory::copy(emu, destination, source, size));
    }
    call.set_return(emu, destination);
}

fn api_strsep(emu: &mut Emu) {
    let call = UnixApi;
    let stringp_ptr = api_try!(emu, call.arg(emu, 0)); // char **stringp
    let delim_ptr = api_try!(emu, call.arg(emu, 1));

    let sp = match emu.maps.read_qword(stringp_ptr) {
        Some(v) => v,
        None => {
            call.set_return(emu, 0);
            return;
        }
    };

    if sp == 0 {
        log::info!(
            "{}** {} macOS API strsep(NULL) -> NULL {}",
            emu.colors.light_red,
            emu.pos,
            emu.colors.nc
        );
        call.set_return(emu, 0);
        return;
    }

    let s = emu.maps.read_string(sp);
    let delim = emu.maps.read_string(delim_ptr);

    let token_end = s.find(|c: char| delim.contains(c));
    match token_end {
        Some(pos) => {
            emu.maps.write_byte(sp + pos as u64, 0);
            emu.maps.write_qword(stringp_ptr, sp + pos as u64 + 1);
        }
        None => {
            emu.maps.write_qword(stringp_ptr, 0);
        }
    }

    log::info!(
        "{}** {} macOS API strsep(\"{}\", \"{}\") -> 0x{:x} {}",
        emu.colors.light_red,
        emu.pos,
        s,
        delim,
        sp,
        emu.colors.nc
    );
    call.set_return(emu, sp);
}

fn api_madvise(emu: &mut Emu) {
    let call = UnixApi;
    let addr = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    let advice = api_try!(emu, call.arg(emu, 2));
    log::info!(
        "{}** {} macOS API madvise(0x{:x}, 0x{:x}, {}) {}",
        emu.colors.light_red,
        emu.pos,
        addr,
        len,
        advice,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

// ==================== macOS / ls-required API stubs ====================

fn api_setlocale(emu: &mut Emu) {
    let call = UnixApi;
    let category = api_try!(emu, call.arg(emu, 0));
    let locale_addr = api_try!(emu, call.arg(emu, 1));
    let locale = if locale_addr != 0 {
        emu.maps.read_string(locale_addr)
    } else {
        String::new()
    };
    log::info!(
        "{}** {} macOS API setlocale({}, \"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        category,
        locale,
        emu.colors.nc
    );
    let ret = alloc_string(emu, "C");
    call.set_return(emu, ret);
}

fn api_getenv(emu: &mut Emu) {
    let call = UnixApi;
    let name_addr = api_try!(emu, call.arg(emu, 0));
    let name = emu.maps.read_string(name_addr);
    log::info!(
        "{}** {} macOS API getenv(\"{}\") -> NULL {}",
        emu.colors.light_red,
        emu.pos,
        name,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_setenv(emu: &mut Emu) {
    let call = UnixApi;
    let name_addr = api_try!(emu, call.arg(emu, 0));
    let val_addr = api_try!(emu, call.arg(emu, 1));
    let name = emu.maps.read_string(name_addr);
    let val = if val_addr != 0 {
        emu.maps.read_string(val_addr)
    } else {
        String::new()
    };
    log::info!(
        "{}** {} macOS API setenv(\"{}\", \"{}\") -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        name,
        val,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_isatty(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg(emu, 0));
    // stdin (0) is a tty; stdout/stderr are not (for ls-style output)
    let ret = if fd == 0 { 1u64 } else { 0u64 };
    log::info!(
        "{}** {} macOS API isatty({}) -> {} {}",
        emu.colors.light_red,
        emu.pos,
        fd,
        ret,
        emu.colors.nc
    );
    call.set_return(emu, ret);
}

fn find_global_addr(emu: &Emu, name: &str) -> Option<u64> {
    emu.macho_symbols()
        .iter()
        .find_map(|(&addr, symbol)| (symbol == name).then_some(addr))
}

fn api_getopt_long(emu: &mut Emu) {
    let call = UnixApi;
    let argc = api_try!(emu, call.arg_i32(emu, 0));
    let argv_ptr = api_try!(emu, call.arg(emu, 1));
    let optstring_ptr = api_try!(emu, call.arg(emu, 2));

    let optstring = emu.maps.read_string(optstring_ptr);

    let optind_addr = find_global_addr(emu, "_optind").unwrap_or(0);
    let optarg_addr = find_global_addr(emu, "_optarg").unwrap_or(0);

    let optind = if optind_addr != 0 {
        api_try!(emu, memory::read_u32(emu, optind_addr, 0)) as i32
    } else {
        1
    };

    // If we're mid-way through a grouped flag string (e.g. "-la"),
    // continue from where we left off.
    let char_idx = emu.getopt_char_index;

    if optind < 0 || optind >= argc {
        emu.getopt_char_index = 0;
        log::info!(
            "{}** {} macOS API getopt_long() -> -1 (done) {}",
            emu.colors.light_red,
            emu.pos,
            emu.colors.nc
        );
        call.set_return(emu, -1i64 as u64);
        return;
    }

    let arg_addr = api_try!(
        emu,
        memory::read_u64(emu, argv_ptr, optind as u64 * size_of::<u64>() as u64)
    );
    let arg_str = emu.maps.read_string(arg_addr);

    if !arg_str.starts_with('-') || arg_str == "-" {
        emu.getopt_char_index = 0;
        log::info!(
            "{}** {} macOS API getopt_long() -> -1 (non-option: {}) {}",
            emu.colors.light_red,
            emu.pos,
            arg_str,
            emu.colors.nc
        );
        call.set_return(emu, -1i64 as u64);
        return;
    }

    if arg_str == "--" {
        emu.getopt_char_index = 0;
        if optind_addr != 0 {
            api_try!(
                emu,
                memory::write(emu, optind_addr, &(optind + 1).to_le_bytes())
            );
        }
        call.set_return(emu, -1i64 as u64);
        return;
    }

    let flags = &arg_str[1..];
    let flags_chars: Vec<char> = flags.chars().collect();
    let pos = if char_idx > 0 && char_idx < flags_chars.len() {
        char_idx
    } else {
        0
    };
    let ch = flags_chars[pos];
    let is_last = pos + 1 >= flags_chars.len();

    let ch_pos = optstring.find(ch);
    match ch_pos {
        Some(opos) => {
            let needs_arg = optstring.as_bytes().get(opos + 1) == Some(&b':');
            if needs_arg || is_last {
                let mut next = optind + 1;
                let argument = if needs_arg && next < argc {
                    let slot = next as u64 * size_of::<u64>() as u64;
                    next += 1;
                    api_try!(emu, memory::read_u64(emu, argv_ptr, slot))
                } else {
                    0
                };
                if optarg_addr != 0 {
                    api_try!(
                        emu,
                        memory::write(emu, optarg_addr, &argument.to_le_bytes())
                    );
                }
                if optind_addr != 0 {
                    api_try!(emu, memory::write(emu, optind_addr, &next.to_le_bytes()));
                }
                emu.getopt_char_index = 0;
            } else {
                // More flags remain in this argv element
                emu.getopt_char_index = pos + 1;
                if optarg_addr != 0 {
                    api_try!(emu, memory::write(emu, optarg_addr, &0u64.to_le_bytes()));
                }
            }
            log::info!(
                "{}** {} macOS API getopt_long() -> '{}' {}",
                emu.colors.light_red,
                emu.pos,
                ch,
                emu.colors.nc
            );
            call.set_return(emu, ch as u64);
        }
        None => {
            if is_last {
                let new_optind = optind + 1;
                if optind_addr != 0 {
                    api_try!(
                        emu,
                        memory::write(emu, optind_addr, &new_optind.to_le_bytes())
                    );
                }
                emu.getopt_char_index = 0;
            } else {
                emu.getopt_char_index = pos + 1;
            }
            log::info!(
                "{}** {} macOS API getopt_long() -> '?' (unknown '{}') {}",
                emu.colors.light_red,
                emu.pos,
                ch,
                emu.colors.nc
            );
            call.set_return(emu, b'?' as u64);
        }
    }
}

fn api_signal(emu: &mut Emu) {
    let call = UnixApi;
    let sig = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API signal({}) -> SIG_DFL {}",
        emu.colors.light_red,
        emu.pos,
        sig,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_kill(emu: &mut Emu) {
    let call = UnixApi;
    let pid = api_try!(emu, call.arg(emu, 0));
    let sig = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API kill({}, {}) -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        pid,
        sig,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_getpwuid(emu: &mut Emu) {
    let call = UnixApi;
    let uid = api_try!(emu, call.arg_u32(emu, 0));

    // struct passwd layout (macOS):
    //   0x00: pw_name   (char *)
    //   0x08: pw_passwd (char *)
    //   0x10: pw_uid    (uid_t, 4 bytes + 4 padding)
    //   0x18: pw_gid    (gid_t, 4 bytes + 4 padding)
    //   0x20: pw_change (time_t, 8 bytes)
    //   0x28: pw_class  (char *)
    //   0x30: pw_gecos  (char *)
    //   0x38: pw_dir    (char *)
    //   0x40: pw_shell  (char *)
    //   0x48: pw_expire (time_t, 8 bytes)
    let Some(pw_struct) = allocate_memory(emu, 0x50) else {
        log::error!("getpwuid: out of memory");
        call.set_return(emu, 0);
        return;
    };
    let pw_name = alloc_string(emu, "user");
    let pw_passwd = alloc_string(emu, "*");
    let pw_class = alloc_string(emu, "");
    let pw_gecos = alloc_string(emu, "Emulated User");
    let pw_dir = alloc_string(emu, "/Users/user");
    let pw_shell = alloc_string(emu, "/bin/zsh");

    emu.maps.write_qword(pw_struct, pw_name);
    emu.maps.write_qword(pw_struct + 0x08, pw_passwd);
    emu.maps.write_dword(pw_struct + 0x10, uid);
    emu.maps.write_dword(pw_struct + 0x14, 20); // gid = staff
    emu.maps.write_qword(pw_struct + 0x20, 0);
    emu.maps.write_qword(pw_struct + 0x28, pw_class);
    emu.maps.write_qword(pw_struct + 0x30, pw_gecos);
    emu.maps.write_qword(pw_struct + 0x38, pw_dir);
    emu.maps.write_qword(pw_struct + 0x40, pw_shell);
    emu.maps.write_qword(pw_struct + 0x48, 0);

    log::info!(
        "{}** {} macOS API getpwuid({}) -> 0x{:x} {}",
        emu.colors.light_red,
        emu.pos,
        uid,
        pw_struct,
        emu.colors.nc
    );
    call.set_return(emu, pw_struct);
}

fn api_getpwnam(emu: &mut Emu) {
    let call = UnixApi;
    let name_ptr = api_try!(emu, call.arg(emu, 0));
    let name = emu.maps.read_string(name_ptr);

    let Some(pw_struct) = allocate_memory(emu, 0x50) else {
        log::error!("getpwnam: out of memory");
        call.set_return(emu, 0);
        return;
    };
    let pw_name = alloc_string(emu, &name);
    let pw_passwd = alloc_string(emu, "*");
    let pw_class = alloc_string(emu, "");
    let pw_gecos = alloc_string(emu, "Emulated User");
    let pw_dir = alloc_string(emu, "/Users/user");
    let pw_shell = alloc_string(emu, "/bin/zsh");

    emu.maps.write_qword(pw_struct, pw_name);
    emu.maps.write_qword(pw_struct + 0x08, pw_passwd);
    emu.maps.write_dword(pw_struct + 0x10, 501);
    emu.maps.write_dword(pw_struct + 0x14, 20);
    emu.maps.write_qword(pw_struct + 0x20, 0);
    emu.maps.write_qword(pw_struct + 0x28, pw_class);
    emu.maps.write_qword(pw_struct + 0x30, pw_gecos);
    emu.maps.write_qword(pw_struct + 0x38, pw_dir);
    emu.maps.write_qword(pw_struct + 0x40, pw_shell);
    emu.maps.write_qword(pw_struct + 0x48, 0);

    log::info!(
        "{}** {} macOS API getpwnam(\"{}\") -> 0x{:x} {}",
        emu.colors.light_red,
        emu.pos,
        name,
        pw_struct,
        emu.colors.nc
    );
    call.set_return(emu, pw_struct);
}

fn api_getgrgid(emu: &mut Emu) {
    let call = UnixApi;
    let gid = api_try!(emu, call.arg_u32(emu, 0));

    // struct group: gr_name, gr_passwd, gr_gid, gr_mem
    let Some(gr_struct) = allocate_memory(emu, 0x20) else {
        log::error!("getgrgid: out of memory");
        call.set_return(emu, 0);
        return;
    };
    let gr_name = alloc_string(emu, "staff");
    let gr_passwd = alloc_string(emu, "*");
    let Some(gr_mem) = allocate_memory(emu, 8) else {
        log::error!("getgrgid: out of memory for gr_mem");
        call.set_return(emu, 0);
        return;
    };
    emu.maps.write_qword(gr_mem, 0); // NULL-terminated member list

    emu.maps.write_qword(gr_struct, gr_name);
    emu.maps.write_qword(gr_struct + 0x08, gr_passwd);
    emu.maps.write_dword(gr_struct + 0x10, gid);
    emu.maps.write_qword(gr_struct + 0x18, gr_mem);

    log::info!(
        "{}** {} macOS API getgrgid({}) -> 0x{:x} {}",
        emu.colors.light_red,
        emu.pos,
        gid,
        gr_struct,
        emu.colors.nc
    );
    call.set_return(emu, gr_struct);
}

fn api_getgrouplist_2(emu: &mut Emu) {
    let call = UnixApi;
    let _name_ptr = api_try!(emu, call.arg(emu, 0));
    let _basegid = api_try!(emu, call.arg_u32(emu, 1));
    let groups_ptr_ptr = api_try!(emu, call.arg(emu, 2));

    // Allocate a gid_t array with 1 group (staff=20)
    let Some(groups) = allocate_memory(emu, 8) else {
        log::error!("getgrouplist_2: out of memory");
        call.set_return(emu, 0);
        return;
    };
    emu.maps.write_dword(groups, 20);

    if groups_ptr_ptr != 0 {
        emu.maps.write_qword(groups_ptr_ptr, groups);
    }

    log::info!(
        "{}** {} macOS API getgrouplist_2() -> 1 {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, 1);
}

fn api_getlogin(emu: &mut Emu) {
    let call = UnixApi;
    let s = alloc_string(emu, "user");
    log::info!(
        "{}** {} macOS API getlogin() -> \"user\" {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, s);
}

fn api_getaudit_addr(emu: &mut Emu) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API getaudit_addr() -> -1 {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, -1i64 as u64);
}

fn api___stack_chk_fail(emu: &mut Emu) {
    log::error!(
        "{}** {} macOS API __stack_chk_fail() — stack smash detected {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    emu.stop();
}

fn api___maskrune(emu: &mut Emu) {
    let call = UnixApi;
    let _c = api_try!(emu, call.arg(emu, 0));
    let _mask = api_try!(emu, call.arg(emu, 1));
    call.set_return(emu, 0);
}

fn api___assert_rtn(emu: &mut Emu) {
    let call = UnixApi;
    let func_addr = api_try!(emu, call.arg(emu, 0));
    let file_addr = api_try!(emu, call.arg(emu, 1));
    let line = api_try!(emu, call.arg(emu, 2));
    let expr_addr = api_try!(emu, call.arg(emu, 3));
    let func = emu.maps.read_string(func_addr);
    let file = emu.maps.read_string(file_addr);
    let expr = emu.maps.read_string(expr_addr);
    log::error!(
        "{}** {} macOS API __assert_rtn(\"{}\", \"{}\", {}, \"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        func,
        file,
        line,
        expr,
        emu.colors.nc
    );
    emu.stop();
}

fn api_err(emu: &mut Emu) {
    let call = UnixApi;
    let eval = api_try!(emu, call.arg(emu, 0));
    let fmt_addr = api_try!(emu, call.arg(emu, 1));
    let fmt = emu.maps.read_string(fmt_addr);
    log::error!(
        "{}** {} macOS API err({}, \"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        eval,
        fmt,
        emu.colors.nc
    );
    emu.stop();
}

fn api_errx(emu: &mut Emu) {
    let call = UnixApi;
    let eval = api_try!(emu, call.arg(emu, 0));
    let fmt_addr = api_try!(emu, call.arg(emu, 1));
    let fmt = emu.maps.read_string(fmt_addr);
    log::error!(
        "{}** {} macOS API errx({}, \"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        eval,
        fmt,
        emu.colors.nc
    );
    emu.stop();
}

fn api_warn(emu: &mut Emu) {
    let call = UnixApi;
    let fmt_addr = api_try!(emu, call.arg(emu, 0));
    let fmt = emu.maps.read_string(fmt_addr);
    log::warn!(
        "{}** {} macOS API warn(\"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        fmt,
        emu.colors.nc
    );
}

fn api_warnx(emu: &mut Emu) {
    let call = UnixApi;
    let fmt_addr = api_try!(emu, call.arg(emu, 0));
    let fmt = emu.maps.read_string(fmt_addr);
    log::warn!(
        "{}** {} macOS API warnx(\"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        fmt,
        emu.colors.nc
    );
}

fn api_strerror(emu: &mut Emu) {
    let call = UnixApi;
    let errnum = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API strerror({}) {}",
        emu.colors.light_red,
        emu.pos,
        errnum,
        emu.colors.nc
    );
    let ret = alloc_string(emu, "Unknown error");
    call.set_return(emu, ret);
}

fn api_fflush(emu: &mut Emu) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API fflush() -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    // Drain any data that the inline putc macro wrote into the FILE buffer
    api_try!(emu, flush_file_buffer_to_stdout(emu));
    call.set_return(emu, 0);
}

fn flush_file_buffer_to_stdout(emu: &mut Emu) -> Result<(), MemoryError> {
    let Some(pointer) = find_global_addr(emu, "___stdoutp") else {
        return Ok(());
    };
    let file = memory::read_u64(emu, pointer, 0)?;
    if file == 0 {
        return Ok(());
    }
    let base = memory::read_u64(emu, file, FILE_BUFFER)?;
    let current = memory::read_u64(emu, file, FILE_CURRENT)?;
    if base == 0 || current <= base {
        return Ok(());
    }
    let size = current - base;
    let capacity = memory::read_u32(emu, file, FILE_CAPACITY)?;
    if size > capacity as u64 {
        return Err(MemoryError {
            address: base,
            size,
            access: MemoryAccess::ObjectBounds,
        });
    }
    let data = emu
        .maps
        .try_read_bytes(base, size as usize)
        .ok_or(MemoryError {
            address: base,
            size,
            access: MemoryAccess::Read,
        })?
        .into_owned();
    memory::range(
        emu,
        file,
        FILE_WRITE_SPACE + size_of::<u32>() as u64,
        MemoryAccess::Write,
    )?;
    memory::write_field(emu, file, FILE_CURRENT, &base.to_le_bytes())?;
    memory::write_field(emu, file, FILE_WRITE_SPACE, &capacity.to_le_bytes())?;
    emu.emulated_stdout.extend(data);
    Ok(())
}

fn api___swbuf(emu: &mut Emu) {
    let call = UnixApi;
    let byte = api_try!(emu, call.arg_u8(emu, 0));
    let file = api_try!(emu, call.arg(emu, 1));
    let base = api_try!(emu, memory::read_u64(emu, file, FILE_BUFFER));
    let capacity = api_try!(emu, memory::read_u32(emu, file, FILE_CAPACITY));
    api_try!(emu, flush_file_buffer_to_stdout(emu));
    if base != 0 && capacity != 0 {
        api_try!(
            emu,
            memory::range(
                emu,
                file,
                FILE_WRITE_SPACE + size_of::<u32>() as u64,
                MemoryAccess::Write
            )
        );
        api_try!(emu, memory::write(emu, base, &[byte]));
        api_try!(
            emu,
            memory::write_field(emu, file, FILE_CURRENT, &(base + 1).to_le_bytes())
        );
        api_try!(
            emu,
            memory::write_field(emu, file, FILE_WRITE_SPACE, &(capacity - 1).to_le_bytes())
        );
    } else {
        emu.emulated_stdout.push(byte);
    }
    call.set_return(emu, byte as u64);
}

fn api_fputc(emu: &mut Emu) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg_u8(emu, 0));
    log::info!(
        "{}** {} macOS API fputc('{}') {}",
        emu.colors.light_red,
        emu.pos,
        c as char,
        emu.colors.nc
    );
    emu.emulated_stdout.push(c);
    call.set_return(emu, c as u64);
}

fn api_fputs(emu: &mut Emu) {
    let call = UnixApi;
    let s_addr = api_try!(emu, call.arg(emu, 0));
    let s = emu.maps.read_string(s_addr);
    log::info!(
        "{}** {} macOS API fputs(\"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        s,
        emu.colors.nc
    );
    emu.emulated_stdout.extend_from_slice(s.as_bytes());
    call.set_return(emu, 0);
}

fn api_fwrite(emu: &mut Emu) {
    let call = UnixApi;
    let buf = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    let nmemb = api_try!(emu, call.arg(emu, 2));
    let total = size.saturating_mul(nmemb);
    let mut data = Vec::with_capacity(total as usize);
    for i in 0..total {
        match emu.maps.read_byte(buf + i) {
            Some(b) => data.push(b),
            None => break,
        }
    }
    let s = String::from_utf8_lossy(&data);
    log::info!(
        "{}** {} macOS API fwrite(\"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        s,
        emu.colors.nc
    );
    emu.emulated_stdout.extend_from_slice(&data);
    call.set_return(emu, nmemb);
}

fn api_ferror(emu: &mut Emu) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API ferror() -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_strcoll(emu: &mut Emu) {
    let call = UnixApi;
    let s1_addr = api_try!(emu, call.arg(emu, 0));
    let s2_addr = api_try!(emu, call.arg(emu, 1));
    let s1 = emu.maps.read_string(s1_addr);
    let s2 = emu.maps.read_string(s2_addr);
    let result = match s1.cmp(&s2) {
        cmp::Ordering::Less => -1i64 as u64,
        cmp::Ordering::Equal => 0u64,
        cmp::Ordering::Greater => 1u64,
    };
    call.set_return(emu, result);
}

fn api_time(emu: &mut Emu) {
    let call = UnixApi;
    let tloc = api_try!(emu, call.arg(emu, 0));
    let now = emu.guest_unix_time().as_secs();
    log::info!(
        "{}** {} macOS API time() -> {} {}",
        emu.colors.light_red,
        emu.pos,
        now,
        emu.colors.nc
    );
    if tloc != 0 {
        emu.maps.write_qword(tloc, now);
    }
    call.set_return(emu, now);
}

fn api_localtime(emu: &mut Emu) {
    let call = UnixApi;
    let _timep = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API localtime() {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    // Allocate a fake struct tm (at least 56 bytes on macOS)
    let Some(tm) = allocate_memory(emu, 64) else {
        log::error!("localtime: out of memory");
        call.set_return(emu, 0);
        return;
    };
    // tm_sec=0, tm_min=0, tm_hour=12, tm_mday=1, tm_mon=0, tm_year=125 (2025),
    // tm_wday=3, tm_yday=0, tm_isdst=0
    emu.maps.write_dword(tm, 0); // tm_sec
    emu.maps.write_dword(tm + 4, 0); // tm_min
    emu.maps.write_dword(tm + 8, 12); // tm_hour
    emu.maps.write_dword(tm + 12, 1); // tm_mday
    emu.maps.write_dword(tm + 16, 0); // tm_mon
    emu.maps.write_dword(tm + 20, 125); // tm_year (2025-1900)
    emu.maps.write_dword(tm + 24, 3); // tm_wday
    emu.maps.write_dword(tm + 28, 0); // tm_yday
    emu.maps.write_dword(tm + 32, 0); // tm_isdst
    call.set_return(emu, tm);
}

fn api_strftime(emu: &mut Emu) {
    let call = UnixApi;
    let dst = api_try!(emu, call.arg(emu, 0));
    let maxsize = api_try!(emu, call.arg(emu, 1));
    let fmt_addr = api_try!(emu, call.arg(emu, 2));
    let fmt = emu.maps.read_string(fmt_addr);
    log::info!(
        "{}** {} macOS API strftime(_, {}, \"{}\") {}",
        emu.colors.light_red,
        emu.pos,
        maxsize,
        fmt,
        emu.colors.nc
    );
    let result = "Jan  1 12:00";
    let bytes = result.as_bytes();
    let write_len = cmp::min(bytes.len(), (maxsize.saturating_sub(1)) as usize);
    emu.maps.write_bytes(dst, &bytes[..write_len]);
    emu.maps.write_byte(dst + write_len as u64, 0);
    call.set_return(emu, write_len as u64);
}

fn api_readlink(emu: &mut Emu) {
    let call = UnixApi;
    let path_addr = api_try!(emu, call.arg(emu, 0));
    let path = emu.maps.read_string(path_addr);
    log::info!(
        "{}** {} macOS API readlink(\"{}\") -> -1 {}",
        emu.colors.light_red,
        emu.pos,
        path,
        emu.colors.nc
    );
    call.set_return(emu, -1i64 as u64);
}

fn api_strmode(emu: &mut Emu) {
    let call = UnixApi;
    let mode = api_try!(emu, call.arg_u32(emu, 0));
    let buf = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API strmode(0o{:o}, 0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        mode,
        buf,
        emu.colors.nc
    );
    let mut s = [b'-'; 12];
    // File type
    s[0] = match mode & 0o170000 {
        0o040000 => b'd',
        0o120000 => b'l',
        0o010000 => b'p',
        0o060000 => b'b',
        0o020000 => b'c',
        0o140000 => b's',
        _ => b'-',
    };
    // Owner
    if mode & 0o400 != 0 {
        s[1] = b'r';
    }
    if mode & 0o200 != 0 {
        s[2] = b'w';
    }
    if mode & 0o100 != 0 {
        s[3] = if mode & 0o4000 != 0 { b's' } else { b'x' };
    } else if mode & 0o4000 != 0 {
        s[3] = b'S';
    }
    // Group
    if mode & 0o040 != 0 {
        s[4] = b'r';
    }
    if mode & 0o020 != 0 {
        s[5] = b'w';
    }
    if mode & 0o010 != 0 {
        s[6] = if mode & 0o2000 != 0 { b's' } else { b'x' };
    } else if mode & 0o2000 != 0 {
        s[6] = b'S';
    }
    // Other
    if mode & 0o004 != 0 {
        s[7] = b'r';
    }
    if mode & 0o002 != 0 {
        s[8] = b'w';
    }
    if mode & 0o001 != 0 {
        s[9] = if mode & 0o1000 != 0 { b't' } else { b'x' };
    } else if mode & 0o1000 != 0 {
        s[9] = b'T';
    }
    s[10] = b' ';
    s[11] = 0;
    emu.maps.write_bytes(buf, &s);
}

fn api_user_from_uid(emu: &mut Emu) {
    let call = UnixApi;
    let uid = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API user_from_uid({}) {}",
        emu.colors.light_red,
        emu.pos,
        uid,
        emu.colors.nc
    );
    let ret = alloc_string(emu, "user");
    call.set_return(emu, ret);
}

fn api_group_from_gid(emu: &mut Emu) {
    let call = UnixApi;
    let gid = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API group_from_gid({}) {}",
        emu.colors.light_red,
        emu.pos,
        gid,
        emu.colors.nc
    );
    let ret = alloc_string(emu, "staff");
    call.set_return(emu, ret);
}

fn api_nl_langinfo(emu: &mut Emu) {
    let call = UnixApi;
    let item = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API nl_langinfo({}) {}",
        emu.colors.light_red,
        emu.pos,
        item,
        emu.colors.nc
    );
    let ret = alloc_string(emu, "UTF-8");
    call.set_return(emu, ret);
}

fn api_mbrtowc(emu: &mut Emu) {
    const INCOMPLETE: u64 = (-2i64) as u64;
    let call = UnixApi;
    let output = api_try!(emu, call.arg(emu, 0));
    let input = api_try!(emu, call.arg(emu, 1));
    let count = api_try!(emu, call.arg(emu, 2));
    if input == 0 {
        call.set_return(emu, 0);
        return;
    }
    if count == 0 {
        call.set_return(emu, INCOMPLETE);
        return;
    }
    let byte = api_try!(emu, memory::byte_at(emu, input, 0));
    if output != 0 {
        api_try!(
            emu,
            memory::write(emu, output, &(byte as u32).to_le_bytes())
        );
    }
    call.set_return(emu, if byte == 0 { 0 } else { 1 });
}

fn api_wcwidth(emu: &mut Emu) {
    let call = UnixApi;
    let _wc = api_try!(emu, call.arg(emu, 0));
    call.set_return(emu, 1);
}

fn api_getbsize(emu: &mut Emu) {
    let call = UnixApi;
    let headerlenp = api_try!(emu, call.arg(emu, 0));
    let blocksizep = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API getbsize() {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    if headerlenp != 0 {
        emu.maps.write_dword(headerlenp, 0);
    }
    if blocksizep != 0 {
        emu.maps.write_qword(blocksizep, 512);
    }
    let ret = alloc_string(emu, "512");
    call.set_return(emu, ret);
}

fn api_fflagstostr(emu: &mut Emu) {
    let call = UnixApi;
    let _flags = api_try!(emu, call.arg(emu, 0));
    let ret = alloc_string(emu, "");
    call.set_return(emu, ret);
}

fn api_compat_mode(emu: &mut Emu) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API compat_mode() -> NULL {}",
        emu.colors.light_red,
        emu.pos,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn api_sysctl(emu: &mut Emu) {
    const CTL_KERN: u32 = 1;
    const KERN_PROC: u32 = 14;
    const PROCESSES: [(u32, u32, &str); 3] =
        [(1, 0, "launchd"), (1234, 1, "zsh"), (5678, 1234, "ps")];
    const TOTAL_SIZE: usize = KINFO_PROC_SIZE * PROCESSES.len();

    let call = UnixApi;
    let name = api_try!(emu, call.arg(emu, 0));
    let count = api_try!(emu, call.arg_u32(emu, 1));
    let output = api_try!(emu, call.arg(emu, 2));
    let length = api_try!(emu, call.arg(emu, 3));

    let field_size = size_of::<u32>() as u64;
    api_try!(
        emu,
        memory::range(emu, name, count as u64 * field_size, MemoryAccess::Read)
    );
    if count < 2
        || api_try!(emu, memory::read_u32(emu, name, 0)) != CTL_KERN
        || api_try!(emu, memory::read_u32(emu, name, field_size)) != KERN_PROC
    {
        call.set_return(emu, u64::MAX);
        return;
    }
    if output == 0 {
        if length != 0 {
            api_try!(
                emu,
                memory::write(emu, length, &(TOTAL_SIZE as u64).to_le_bytes())
            );
        }
        log::info!("macOS API sysctl(KERN_PROC) size={TOTAL_SIZE}");
        call.set_return(emu, 0);
        return;
    }

    let capacity = api_try!(emu, memory::read_u64(emu, length, 0));
    api_try!(
        emu,
        memory::range(emu, length, size_of::<u64>() as u64, MemoryAccess::Write)
    );
    let mut data = [0; TOTAL_SIZE];
    for (record, (pid, parent, name)) in data
        .as_chunks_mut::<KINFO_PROC_SIZE>()
        .0
        .iter_mut()
        .zip(PROCESSES)
    {
        write_process_info(record, pid, parent, name);
    }
    let size = capacity.min(TOTAL_SIZE as u64);
    api_try!(emu, memory::write(emu, output, &data[..size as usize]));
    api_try!(emu, memory::write(emu, length, &size.to_le_bytes()));
    log::info!("macOS API sysctl(KERN_PROC) bytes={size} capacity={capacity}");
    if size < TOTAL_SIZE as u64 {
        unix::set_libc_result(emu, Err(bsd::ENOMEM));
    } else {
        call.set_return(emu, 0);
    }
}

const KINFO_PROC_SIZE: usize = 648;

fn write_process_info(record: &mut [u8], pid: u32, parent: u32, name: &str) {
    const P_FLAG: usize = 32;
    const P_STAT: usize = 36;
    const P_PID: usize = 40;
    const P_COMM: usize = 243;
    const P_RUID: usize = 392;
    const CR_UID: usize = 420;
    const E_PPID: usize = 560;
    const E_TDEV: usize = 572;

    const P_CONTROLT: u32 = 2;
    const SRUN: u8 = 2;
    const TTY_DEVICE: u32 = 0x1000_0000;

    for (field, value) in [
        (P_FLAG, P_CONTROLT),
        (P_PID, pid),
        (P_RUID, bsd::DARWIN_UID),
        (CR_UID, bsd::DARWIN_UID),
        (E_PPID, parent),
        (E_TDEV, TTY_DEVICE),
    ] {
        record[field..field + size_of::<u32>()].copy_from_slice(&value.to_le_bytes());
    }
    record[P_STAT] = SRUN;
    record[P_COMM..P_COMM + name.len()].copy_from_slice(name.as_bytes());
}

fn api_sysctlbyname(emu: &mut Emu) {
    let call = UnixApi;
    let name_addr = api_try!(emu, call.arg(emu, 0));
    let name = emu.maps.read_string(name_addr);
    log::info!(
        "{}** {} macOS API sysctlbyname(\"{}\") -> -1 {}",
        emu.colors.light_red,
        emu.pos,
        name,
        emu.colors.nc
    );
    call.set_return(emu, -1i64 as u64);
}

fn api_getxattr(emu: &mut Emu) {
    let call = UnixApi;
    call.set_return(emu, -1i64 as u64);
}

fn api_listxattr(emu: &mut Emu) {
    let call = UnixApi;
    call.set_return(emu, -1i64 as u64);
}

fn api_humanize_number(emu: &mut Emu) {
    let call = UnixApi;
    call.set_return(emu, -1i64 as u64);
}

fn api_strtonum(emu: &mut Emu) {
    let call = UnixApi;
    let s_addr = api_try!(emu, call.arg(emu, 0));
    let s = emu.maps.read_string(s_addr);
    let val: i64 = s.trim().parse().unwrap_or(0);
    call.set_return(emu, val as u64);
}

fn api_uuid_unparse_upper(emu: &mut Emu) {
    let call = UnixApi;
    let _uu = api_try!(emu, call.arg(emu, 0));
    let out = api_try!(emu, call.arg(emu, 1));
    let fake = "00000000-0000-0000-0000-000000000000";
    let bytes = fake.as_bytes();
    emu.maps.write_bytes(out, bytes);
    emu.maps.write_byte(out + bytes.len() as u64, 0);
}

fn api_mbr_identifier_translate(emu: &mut Emu) {
    let call = UnixApi;
    call.set_return(emu, -1i64 as u64);
}

// ==================== FTS (filesystem traversal) ====================

fn api_fts_open(emu: &mut Emu) {
    let call = UnixApi;
    let argv_addr = api_try!(emu, call.arg(emu, 0));
    let options = api_try!(emu, call.arg(emu, 1));

    // Read the path list from argv (array of char* pointers, NULL-terminated)
    let mut paths: Vec<String> = Vec::new();
    let mut ptr_addr = argv_addr;
    loop {
        let p = api_try!(emu, memory::read_u64(emu, ptr_addr, 0));
        if p == 0 {
            break;
        }
        paths.push(emu.maps.read_string(p));
        ptr_addr = ptr_addr.saturating_add(size_of::<u64>() as u64);
    }
    if paths.is_empty() {
        paths.push(".".to_string());
    }

    log::info!(
        "{}** {} macOS API fts_open({:?}, options=0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        paths,
        options,
        emu.colors.nc
    );

    let mut entries: Vec<FtsEntry> = Vec::new();
    for path in &paths {
        let host = match translate_unix(&emu.cfg.rootfs, path) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if let Ok(meta) = host.symlink_metadata() {
            entries.push(FtsEntry::from_metadata(path.clone(), &meta, true));
        }
        if host.is_dir()
            && let Ok(rd) = fs::read_dir(&host)
        {
            for de in rd.flatten() {
                let name = de.file_name().to_string_lossy().to_string();
                let full = format!("{}/{}", path.trim_end_matches('/'), name);
                if let Ok(meta) = de.metadata() {
                    entries.push(FtsEntry::from_metadata(full, &meta, false));
                }
            }
        }
    }

    // Allocate a fake FTS handle (just a small block to serve as an opaque pointer)
    let Some(handle) = allocate_memory(emu, 64) else {
        log::error!("fts_open: out of memory");
        call.set_return(emu, 0);
        return;
    };

    // Create the root FTSENT upfront so children can reference it as fts_parent
    let root_entry = entries.iter().find(|e| e.is_root).cloned();
    let root_ftsent = match root_entry {
        Some(ref e) => write_ftsent(emu, e),
        None => 0,
    };

    // Store state in the emulator's auxiliary map
    let state = FtsState {
        entries,
        index: 0,
        last_ftsent: 0,
        root_ftsent,
        children_head: 0,
        root_returned: false,
        options,
    };
    emu.fts_handles.insert(handle, state);

    log::info!("  -> handle 0x{:x}", handle);
    call.set_return(emu, handle);
}

fn api_fts_read(emu: &mut Emu) {
    let call = UnixApi;
    let handle = api_try!(emu, call.arg(emu, 0));

    let state = match emu.fts_handles.get_mut(&handle) {
        Some(s) => s,
        None => {
            log::warn!("fts_read: invalid handle 0x{:x}", handle);
            call.set_return(emu, 0);
            return;
        }
    };

    if state.root_returned {
        log::info!(
            "{}** {} macOS API fts_read(0x{:x}) -> NULL (end) {}",
            emu.colors.light_red,
            emu.pos,
            handle,
            emu.colors.nc
        );
        call.set_return(emu, 0);
        return;
    }

    state.root_returned = true;

    // If children were already returned via fts_children, skip fts_read
    // to avoid ls displaying the same entries twice.
    if state.children_head != 0 {
        log::info!(
            "{}** {} macOS API fts_read(0x{:x}) -> NULL (children already displayed) {}",
            emu.colors.light_red,
            emu.pos,
            handle,
            emu.colors.nc
        );
        call.set_return(emu, 0);
        return;
    }

    // Find the root entry
    let entry = match state.entries.iter().find(|e| e.is_root) {
        Some(e) => e.clone(),
        None => {
            call.set_return(emu, 0);
            return;
        }
    };

    log::info!(
        "{}** {} macOS API fts_read(0x{:x}) -> \"{}\" {}",
        emu.colors.light_red,
        emu.pos,
        handle,
        entry.path,
        emu.colors.nc
    );

    let root_addr = match emu.fts_handles.get(&handle) {
        Some(h) => h.root_ftsent,
        None => {
            log::warn!("fts_read: invalid handle 0x{:x}", handle);
            call.set_return(emu, 0);
            return;
        }
    };
    let ftsent_addr = if root_addr != 0 {
        root_addr
    } else {
        write_ftsent(emu, &entry)
    };
    if let Some(h) = emu.fts_handles.get_mut(&handle) {
        h.last_ftsent = ftsent_addr;
    }
    call.set_return(emu, ftsent_addr);
}

fn api_fts_close(emu: &mut Emu) {
    let call = UnixApi;
    let handle = api_try!(emu, call.arg(emu, 0));
    log::info!(
        "{}** {} macOS API fts_close(0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        handle,
        emu.colors.nc
    );
    emu.fts_handles.remove(&handle);
    call.set_return(emu, 0);
}

fn api_fts_set(emu: &mut Emu) {
    let call = UnixApi;
    call.set_return(emu, 0);
}

fn api_fts_children(emu: &mut Emu) {
    let call = UnixApi;
    let handle = api_try!(emu, call.arg(emu, 0));
    let instr = api_try!(emu, call.arg(emu, 1));

    let state = match emu.fts_handles.get_mut(&handle) {
        Some(s) => s,
        None => {
            call.set_return(emu, 0);
            return;
        }
    };

    // Already returned children once; subsequent calls return NULL
    if state.children_head != 0 {
        log::info!(
            "{}** {} macOS API fts_children(0x{:x}, instr=0x{:x}) -> NULL (already returned) {}",
            emu.colors.light_red,
            emu.pos,
            handle,
            instr,
            emu.colors.nc
        );
        call.set_return(emu, 0);
        return;
    }

    let mut children: Vec<FtsEntry> = state
        .entries
        .iter()
        .filter(|e| !e.is_root)
        .cloned()
        .collect();

    // Mark all children as FTS_F so ls displays them all inline.
    // The stat struct (fts_statp) carries the real mode, so strmode()
    // will still show drwxr-xr-x for directories.
    for child in &mut children {
        child.fts_info = FTS_F;
    }

    if children.is_empty() {
        call.set_return(emu, 0);
        return;
    }

    let root_ftsent = state.root_ftsent;

    // Build linked list of FTSENT structs via fts_link field
    let mut addrs: Vec<u64> = Vec::with_capacity(children.len());
    for child in &children {
        addrs.push(write_ftsent(emu, child));
    }
    for i in 0..addrs.len() {
        if root_ftsent != 0 {
            emu.maps
                .write_qword(addrs[i] + FTSENT_FTS_PARENT, root_ftsent);
        }
        if i + 1 < addrs.len() {
            emu.maps
                .write_qword(addrs[i] + FTSENT_FTS_LINK, addrs[i + 1]);
        }
    }

    let head = addrs[0];
    if let Some(h) = emu.fts_handles.get_mut(&handle) {
        h.children_head = head;
    }

    log::info!(
        "{}** {} macOS API fts_children(0x{:x}, instr=0x{:x}) -> {} entries {}",
        emu.colors.light_red,
        emu.pos,
        handle,
        instr,
        children.len(),
        emu.colors.nc
    );
    call.set_return(emu, head);
}

// macOS FTSENT offsets (arm64, from <fts.h>):
const FTSENT_FTS_CYCLE: u64 = 0x00; // *fts_cycle
const FTSENT_FTS_PARENT: u64 = 0x08; // *fts_parent
const FTSENT_FTS_LINK: u64 = 0x10; // *fts_link
const FTSENT_FTS_NUMBER: u64 = 0x18; // fts_number (int64)
const FTSENT_FTS_POINTER: u64 = 0x20; // *fts_pointer
const FTSENT_FTS_ACCPATH: u64 = 0x28; // *fts_accpath
const FTSENT_FTS_PATH: u64 = 0x30; // *fts_path
const FTSENT_FTS_ERRNO: u64 = 0x38; // fts_errno (int)
const FTSENT_FTS_SYMFD: u64 = 0x3c; // fts_symfd (int)
const FTSENT_FTS_PATHLEN: u64 = 0x40; // fts_pathlen (u_short)
const FTSENT_FTS_NAMELEN: u64 = 0x42; // fts_namelen (u_short)
const FTSENT_FTS_INO: u64 = 0x48; // fts_ino (ino_t, u64)
const FTSENT_FTS_DEV: u64 = 0x50; // fts_dev (dev_t, i32)
const FTSENT_FTS_NLINK: u64 = 0x54; // fts_nlink (nlink_t, u16)
const FTSENT_FTS_LEVEL: u64 = 0x56; // fts_level (short)
const FTSENT_FTS_INFO: u64 = 0x58; // fts_info (u_short)
const FTSENT_FTS_FLAGS: u64 = 0x5a; // fts_flags (u_short)
const FTSENT_FTS_STATP: u64 = 0x60; // *fts_statp
const FTSENT_FTS_NAME: u64 = 0x68; // fts_name[1] (flexible array)

const FTS_D: u16 = 1; // directory (pre-order)
const FTS_F: u16 = 8; // regular file
const FTS_SL: u16 = 12; // symbolic link
const FTS_DP: u16 = 6; // directory (post-order) — we skip these
const FTS_NSOK: u16 = 11; // no stat requested (FTS_NOSTAT)
const FTS_NOSTAT: u64 = 0x08; // fts_open option: don't stat entries
const FTS_NAMEONLY: u64 = 0x100; // fts_children option: names only

fn write_ftsent(emu: &mut Emu, entry: &FtsEntry) -> u64 {
    let name_bytes = entry.name.as_bytes();
    let path_bytes = entry.path.as_bytes();
    let ftsent_size = FTSENT_FTS_NAME + (name_bytes.len() as u64) + 1;
    let ftsent = match allocate_memory(emu, ftsent_size + 256) {
        Some(addr) => addr,
        None => {
            log::error!("write_ftsent: out of memory");
            return 0;
        }
    };

    // Zero-fill
    for i in 0..ftsent_size {
        emu.maps.write_byte(ftsent + i, 0);
    }

    // Write name at the end (fts_name field)
    emu.maps.write_bytes(ftsent + FTSENT_FTS_NAME, name_bytes);
    emu.maps
        .write_byte(ftsent + FTSENT_FTS_NAME + name_bytes.len() as u64, 0);

    // Allocate and write path string
    let path_addr = match allocate_memory(emu, (path_bytes.len() + 1) as u64) {
        Some(addr) => addr,
        None => {
            log::error!("write_ftsent: out of memory for path");
            return 0;
        }
    };
    emu.maps.write_bytes(path_addr, path_bytes);
    emu.maps.write_byte(path_addr + path_bytes.len() as u64, 0);

    // fts_accpath and fts_path both point to the path
    emu.maps.write_qword(ftsent + FTSENT_FTS_ACCPATH, path_addr);
    emu.maps.write_qword(ftsent + FTSENT_FTS_PATH, path_addr);

    // Lengths
    emu.maps
        .write_word(ftsent + FTSENT_FTS_PATHLEN, path_bytes.len() as u16);
    emu.maps
        .write_word(ftsent + FTSENT_FTS_NAMELEN, name_bytes.len() as u16);

    // File info
    emu.maps
        .write_word(ftsent + FTSENT_FTS_INFO, entry.fts_info);
    emu.maps.write_qword(ftsent + FTSENT_FTS_INO, entry.ino);
    emu.maps
        .write_dword(ftsent + FTSENT_FTS_DEV, entry.dev as u32);
    emu.maps
        .write_word(ftsent + FTSENT_FTS_NLINK, entry.nlink as u16);
    emu.maps
        .write_word(ftsent + FTSENT_FTS_LEVEL, if entry.is_root { 0 } else { 1 });

    // Write stat struct and set fts_statp
    let stat_addr = write_stat_struct(emu, &entry.stat);
    emu.maps.write_qword(ftsent + FTSENT_FTS_STATP, stat_addr);

    ftsent
}

// ==================== stat ====================

fn api_stat(emu: &mut Emu) {
    let call = UnixApi;
    let path_addr = api_try!(emu, call.arg(emu, 0));
    let buf = api_try!(emu, call.arg(emu, 1));
    let path = emu.maps.read_string(path_addr);
    log::info!(
        "{}** {} macOS API stat(\"{}\", 0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        path,
        buf,
        emu.colors.nc
    );
    match translate_unix(&emu.cfg.rootfs, &path).and_then(fs::metadata) {
        Ok(meta) => {
            let st = StatData::from_metadata(&meta);
            write_stat_at(emu, buf, &st);
            call.set_return(emu, 0);
        }
        Err(_) => call.set_return(emu, -1i64 as u64),
    }
}

fn api_lstat(emu: &mut Emu) {
    let call = UnixApi;
    let path_addr = api_try!(emu, call.arg(emu, 0));
    let buf = api_try!(emu, call.arg(emu, 1));
    let path = emu.maps.read_string(path_addr);
    log::info!(
        "{}** {} macOS API lstat(\"{}\", 0x{:x}) {}",
        emu.colors.light_red,
        emu.pos,
        path,
        buf,
        emu.colors.nc
    );
    match translate_unix(&emu.cfg.rootfs, &path).and_then(fs::symlink_metadata) {
        Ok(meta) => {
            let st = StatData::from_metadata(&meta);
            write_stat_at(emu, buf, &st);
            call.set_return(emu, 0);
        }
        Err(_) => call.set_return(emu, -1i64 as u64),
    }
}

fn api_fstat(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg(emu, 0));
    let buf = api_try!(emu, call.arg(emu, 1));
    log::info!(
        "{}** {} macOS API fstat({}, 0x{:x}) -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        fd,
        buf,
        emu.colors.nc
    );
    let st = StatData::default();
    write_stat_at(emu, buf, &st);
    call.set_return(emu, 0);
}

// ==================== Helpers ====================

fn alloc_string(emu: &mut Emu, s: &str) -> u64 {
    let len = s.len() as u64 + 1;
    let addr = match allocate_memory(emu, len) {
        Some(a) => a,
        None => {
            log::error!("alloc_string: out of memory (len={})", len);
            return 0;
        }
    };
    emu.maps.write_bytes(addr, s.as_bytes());
    emu.maps.write_byte(addr + s.len() as u64, 0);
    addr
}

#[derive(Clone)]
struct FtsEntry {
    name: String,
    path: String,
    fts_info: u16,
    ino: u64,
    dev: u64,
    nlink: u64,
    is_root: bool,
    stat: StatData,
}

impl FtsEntry {
    fn from_metadata(path: String, meta: &fs::Metadata, is_root: bool) -> Self {
        let name = Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let fts_info = if meta.is_dir() {
            FTS_D
        } else if meta.file_type().is_symlink() {
            FTS_SL
        } else {
            FTS_F
        };
        #[cfg(unix)]
        let (ino, dev, nlink) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ino(), meta.dev(), meta.nlink())
        };
        #[cfg(not(unix))]
        let (ino, dev, nlink) = (0u64, 0u64, 1u64);
        FtsEntry {
            name,
            path,
            fts_info,
            ino,
            dev,
            nlink,
            is_root,
            stat: StatData::from_metadata(meta),
        }
    }
}

pub struct FtsState {
    entries: Vec<FtsEntry>,
    index: usize,
    last_ftsent: u64,
    root_ftsent: u64,
    children_head: u64,
    root_returned: bool,
    options: u64,
}

#[derive(Clone, Default)]
struct StatData {
    dev: u32,
    mode: u16,
    nlink: u16,
    ino: u64,
    uid: u32,
    gid: u32,
    rdev: u32,
    size: u64,
    blocks: u64,
    blksize: u32,
    atime: u64,
    mtime: u64,
    ctime: u64,
}

impl StatData {
    #[cfg(unix)]
    fn from_metadata(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        StatData {
            dev: meta.dev() as u32,
            mode: meta.mode() as u16,
            nlink: meta.nlink() as u16,
            ino: meta.ino(),
            uid: meta.uid(),
            gid: meta.gid(),
            rdev: meta.rdev() as u32,
            size: meta.size(),
            blocks: meta.blocks(),
            blksize: meta.blksize() as u32,
            atime: meta.atime() as u64,
            mtime: meta.mtime() as u64,
            ctime: meta.ctime() as u64,
        }
    }

    #[cfg(not(unix))]
    fn from_metadata(meta: &fs::Metadata) -> Self {
        StatData {
            dev: 0,
            mode: if meta.is_dir() { 0o40755 } else { 0o100644 },
            nlink: 1,
            ino: 0,
            uid: 501,
            gid: 20,
            rdev: 0,
            size: meta.len(),
            blocks: (meta.len() + 511) / 512,
            blksize: 4096,
            atime: 0,
            mtime: 0,
            ctime: 0,
        }
    }
}

// macOS arm64 struct stat layout (from <sys/stat.h>):
// off 0x00: st_dev (dev_t = i32)
// off 0x04: st_mode (mode_t = u16)
// off 0x06: st_nlink (nlink_t = u16)
// off 0x08: st_ino (ino_t = u64)
// off 0x10: st_uid (uid_t = u32)
// off 0x14: st_gid (gid_t = u32)
// off 0x18: st_rdev (dev_t = i32)
// off 0x20: st_atimespec (16 bytes: tv_sec i64 + tv_nsec i64)
// off 0x30: st_mtimespec (16 bytes)
// off 0x40: st_ctimespec (16 bytes)
// off 0x50: st_birthtimespec (16 bytes)
// off 0x60: st_size (off_t = i64)
// off 0x68: st_blocks (blkcnt_t = i64)
// off 0x70: st_blksize (blksize_t = i32)
// off 0x74: st_flags (u32)
// off 0x78: st_gen (u32)
// total ~0x90 bytes
const STAT_SIZE: u64 = 0x90;

fn write_stat_struct(emu: &mut Emu, st: &StatData) -> u64 {
    let addr = match allocate_memory(emu, STAT_SIZE) {
        Some(a) => a,
        None => {
            log::error!("write_stat_struct: out of memory");
            return 0;
        }
    };
    write_stat_at(emu, addr, st);
    addr
}

fn write_stat_at(emu: &mut Emu, addr: u64, st: &StatData) {
    // Zero-fill first
    for i in 0..STAT_SIZE {
        emu.maps.write_byte(addr + i, 0);
    }
    emu.maps.write_dword(addr, st.dev);
    emu.maps.write_word(addr + 0x04, st.mode);
    emu.maps.write_word(addr + 0x06, st.nlink);
    emu.maps.write_qword(addr + 0x08, st.ino);
    emu.maps.write_dword(addr + 0x10, st.uid);
    emu.maps.write_dword(addr + 0x14, st.gid);
    emu.maps.write_dword(addr + 0x18, st.rdev);
    emu.maps.write_qword(addr + 0x20, st.atime); // st_atimespec.tv_sec
    emu.maps.write_qword(addr + 0x30, st.mtime); // st_mtimespec.tv_sec
    emu.maps.write_qword(addr + 0x40, st.ctime); // st_ctimespec.tv_sec
    emu.maps.write_qword(addr + 0x60, st.size);
    emu.maps.write_qword(addr + 0x68, st.blocks);
    emu.maps.write_dword(addr + 0x70, st.blksize);
}

fn zero_stub(emu: &mut Emu, symbol: &str) {
    let call = UnixApi;
    log::info!(
        "{}** {} macOS API {}() -> 0 {}",
        emu.colors.light_red,
        emu.pos,
        symbol,
        emu.colors.nc
    );
    call.set_return(emu, 0);
}

fn unsupported(emu: &mut Emu, symbol: &str) {
    let call = UnixApi;
    log::warn!("libsystem: unimplemented API {} -- returning 0", symbol);
    call.set_return(emu, 0);
}
