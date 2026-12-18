use crate::api::abi::unix::{UnixApi, VariadicConvention::SystemV};
use crate::api::printf;
use crate::api::strconv::integer;
use crate::api::unix::{self, HOOK_STRIDE, MemoryAccess, MemoryError, api_try, memory};
use crate::api::{HandlerRegistry, api_handlers, dispatch_api};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::kernel::heap::Region;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::syscall::linux::constants::errors::{
    EFAULT, EINVAL, ENAMETOOLONG, ENOENT, ENOMEM, ENOSYS, ENOTTY, EOVERFLOW,
};
use crate::syscall::linux::{self, GUEST_ID, current_tid, files, io, mappings};
use crate::threading::process::exit_status;

pub(crate) const HOOK_MAP: &str = "libc.so.6.mwemu";

pub(crate) fn models_library(name: &str) -> bool {
    name == "libc.so.6"
        || (name.starts_with("libc.musl-")
            && name.ends_with(".so.1")
            && !name.contains(['/', '\\', ':']))
}

pub(crate) fn exports() -> impl Iterator<Item = &'static str> + Clone {
    HANDLERS.names.iter().chain(memory::HANDLERS.names).copied()
}

pub(crate) fn symbol_at(offset: u64) -> Option<&'static str> {
    if !offset.is_multiple_of(HOOK_STRIDE) {
        return None;
    }
    exports().nth((offset / HOOK_STRIDE) as usize)
}

const HANDLERS: HandlerRegistry = api_handlers!(|emu, _symbol| {
    "__libc_start_main" => api_libc_start_main(emu),
    "__cxa_finalize" => api_cxa_finalize(emu),
    "__cxa_atexit" | "atexit" => api_cxa_atexit(emu),
    "__gmon_start__" => api_gmon_start(emu),
    "__stack_chk_fail" => api_stack_chk_fail(emu),
    "sysconf" => unix::sysconf(emu),
    "getpagesize" => unix::getpagesize(emu),
    "__errno_location" => unix::errno_location(emu, _symbol),
    "printf" => api_printf(emu),
    "fprintf" => api_fprintf(emu),
    "sprintf" => api_sprintf(emu),
    "snprintf" => api_snprintf(emu),
    "puts" => put_string(emu, true),
    "putchar" => api_putchar(emu),
    "fputs" => put_string(emu, false),
    "fputc" | "putc" => api_fputc(emu),
    "fwrite" => api_fwrite(emu),
    "fflush" => api_fflush(emu),
    "exit" | "_exit" => api_exit(emu),
    "abort" => api_abort(emu),
    "malloc" => api_malloc(emu),
    "calloc" => api_calloc(emu),
    "realloc" => api_realloc(emu),
    "free" => api_free(emu),
    "write" | "__write" => api_write(emu),
    "read" | "__read" => api_read(emu),
    "open" | "open64" | "__open" | "__open64" => api_open(emu),
    "close" | "__close" => api_close(emu),
    "atoi" | "atol" | "atoll" | "strtol" | "strtoll" | "strtoimax" | "strtoul" | "strtoull" | "strtoumax" => integer(emu, _symbol),
    "strdup" => api_strdup(emu),
    "strerror" => api_strerror(emu),
    "getenv" | "secure_getenv" => api_getenv(emu),
    "setlocale" => api_setlocale(emu),
    "getpid" => unix::getpid(emu),
    "getppid" => unix::getppid(emu),
    "gettid" => api_gettid(emu),
    "getuid" | "geteuid" | "getgid" | "getegid" => api_getuid(emu),
    "isatty" => api_isatty(emu),
    "ioctl" => api_ioctl(emu),
    "signal" => api_signal(emu),
    "time" => api_time(emu),
    "getopt" | "getopt_long" => api_getopt(emu),
    "syscall" => api_syscall(emu),
    "perror" => api_perror(emu),
    "mprotect" => api_mprotect(emu),
    "mmap" => api_mmap(emu, false),
    "mmap64" => api_mmap(emu, true),
    "munmap" => api_munmap(emu),
});

pub fn gateway(symbol: &str, emu: &mut Emu) {
    emu.select_linux_descriptors(emu.current_thread().linux.files);
    dispatch_api!(symbol, emu, registry HANDLERS,
        handled(()) => (),
        fallback => {
            if !memory::dispatch(emu, symbol) {
                unsupported(emu, symbol);
            }
        },
    )
}

fn trace(emu: &Emu, call: &str) {
    log::info!(
        "{}** {} Linux API {} {}",
        emu.colors.light_red,
        emu.pos,
        call,
        emu.colors.nc
    );
}

fn write_cstring(emu: &mut Emu, address: u64, bytes: &[u8]) -> Result<(), MemoryError> {
    let len = bytes.len() as u64;
    memory::range(emu, address, len + 1, MemoryAccess::Write)?;
    memory::write(emu, address, bytes)?;
    memory::write_field(emu, address, len, &[0])
}

fn return_string(emu: &mut Emu, text: &str) {
    let call = UnixApi;
    let address = linux_allocate(emu, text.len() as u64 + 1);
    if address == 0 {
        allocation_failure(emu);
        return;
    }
    api_try!(emu, write_cstring(emu, address, text.as_bytes()));
    call.set_return(emu, address);
}

fn api_libc_start_main(emu: &mut Emu) {
    let call = UnixApi;
    let main_fn = api_try!(emu, call.arg(emu, 0));
    let argc = api_try!(emu, call.arg(emu, 1));
    let argv = api_try!(emu, call.arg(emu, 2));
    let pointer_size = call.word_size(emu);
    let envp = argv.wrapping_add(argc.wrapping_add(1).wrapping_mul(pointer_size as u64));

    trace(
        emu,
        &format!(
            "__libc_start_main(main=0x{:x}, argc={}, argv=0x{:x})",
            main_fn, argc, argv
        ),
    );

    let args = [argc, argv, envp];
    let call_result = match emu.cfg.arch {
        Arch::X86 => emu
            .call32(main_fn, &args.map(|arg| arg as u32))
            .map(u64::from),
        Arch::X86_64 => emu.linux_call64(main_fn, &args),
        Arch::Aarch64 => emu.aarch64_call64(main_fn, &args),
    };

    match call_result {
        Ok(status) => exit(emu, status),
        Err(err) => {
            log::warn!(
                "linuxapi libc: __libc_start_main failed to run main: {}",
                err
            );
            emu.stop();
        }
    }
}

fn api_printf(emu: &mut Emu) {
    let call = UnixApi;
    let format = api_try!(emu, call.arg(emu, 0));
    let out = api_try!(emu, printf::format(emu, format, 1, SystemV));
    trace(emu, &format!("printf -> \"{}\"", out));
    emu.emulated_stdout.extend_from_slice(out.as_bytes());
    call.set_return(emu, out.len() as u64);
}

fn api_fprintf(emu: &mut Emu) {
    let call = UnixApi;
    let format = api_try!(emu, call.arg(emu, 1));
    let out = api_try!(emu, printf::format(emu, format, 2, SystemV));
    trace(emu, &format!("fprintf -> \"{}\"", out));
    emu.emulated_stdout.extend_from_slice(out.as_bytes());
    call.set_return(emu, out.len() as u64);
}

fn api_sprintf(emu: &mut Emu) {
    let call = UnixApi;
    let dst = api_try!(emu, call.arg(emu, 0));
    let format = api_try!(emu, call.arg(emu, 1));
    let out = api_try!(emu, printf::format(emu, format, 2, SystemV));
    trace(emu, &format!("sprintf(0x{:x}) -> \"{}\"", dst, out));
    api_try!(emu, write_cstring(emu, dst, out.as_bytes()));
    call.set_return(emu, out.len() as u64);
}

fn api_snprintf(emu: &mut Emu) {
    let call = UnixApi;
    let dst = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg_size(emu, 1));
    let format = api_try!(emu, call.arg(emu, 2));
    let out = api_try!(emu, printf::format(emu, format, 3, SystemV));
    trace(
        emu,
        &format!("snprintf(0x{:x}, {}) -> \"{}\"", dst, size, out),
    );
    if size > 0 {
        let n = out.len().min(size - 1);
        api_try!(emu, write_cstring(emu, dst, &out.as_bytes()[..n]));
    }
    call.set_return(emu, out.len() as u64);
}

fn put_string(emu: &mut Emu, newline: bool) {
    let call = UnixApi;
    let address = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, memory::length(emu, address, call.size_max(emu)));
    let data = api_try!(emu, memory::bytes(&emu.maps, address, len));
    let name = if newline { "puts" } else { "fputs" };
    trace(
        emu,
        &format!("{name}({:?})", String::from_utf8_lossy(&data)),
    );
    emu.emulated_stdout.extend_from_slice(&data);
    if newline {
        emu.emulated_stdout.push(b'\n');
    }
    call.set_return(emu, len + u64::from(newline));
}

fn api_putchar(emu: &mut Emu) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg_u8(emu, 0));
    trace(emu, &format!("putchar('{}')", c as char));
    emu.emulated_stdout.push(c);
    call.set_return(emu, c as u64);
}

fn api_fputc(emu: &mut Emu) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg_u8(emu, 0));
    trace(emu, &format!("fputc('{}')", c as char));
    emu.emulated_stdout.push(c);
    call.set_return(emu, c as u64);
}

fn api_fwrite(emu: &mut Emu) {
    let call = UnixApi;
    let buf = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    let nmemb = api_try!(emu, call.arg(emu, 2));
    let Some(total) = size.checked_mul(nmemb).filter(|&n| n <= call.size_max(emu)) else {
        api_try!(emu, unix::set_errno(emu, EOVERFLOW.wrapping_neg() as u32));
        call.set_return(emu, 0);
        return;
    };
    if total == 0 {
        call.set_return(emu, 0);
        return;
    }
    trace(emu, &format!("fwrite(0x{buf:x}, {size}, {nmemb})"));
    let data = api_try!(emu, memory::bytes(&emu.maps, buf, total));
    emu.emulated_stdout.extend_from_slice(&data);
    call.set_return(emu, nmemb);
}

fn api_fflush(emu: &mut Emu) {
    let call = UnixApi;
    trace(emu, "fflush()");
    call.set_return(emu, 0);
}

fn api_exit(emu: &mut Emu) {
    let call = UnixApi;
    let status = api_try!(emu, call.arg_i32(emu, 0));
    exit(emu, status as u64);
}

fn exit(emu: &mut Emu, status: u64) {
    trace(emu, &format!("exit({})", status as i32));
    unix::print_stdout(emu);
    if emu.process_exit(exit_status(status)).is_some() {
        emu.force_reload = true;
    }
}

fn api_abort(emu: &mut Emu) {
    unix::print_stdout(emu);
    trace(emu, "abort()");
    emu.stop();
}

fn api_stack_chk_fail(emu: &mut Emu) {
    unix::print_stdout(emu);
    trace(emu, "__stack_chk_fail() -- stack smashing detected");
    emu.stop();
}

fn api_cxa_finalize(emu: &mut Emu) {
    let call = UnixApi;
    let dso_handle = api_try!(emu, call.arg(emu, 0));
    trace(emu, &format!("__cxa_finalize(0x{:x})", dso_handle));
    call.set_return(emu, 0);
}

fn api_cxa_atexit(emu: &mut Emu) {
    let call = UnixApi;
    let func = api_try!(emu, call.arg(emu, 0));
    trace(emu, &format!("atexit(func=0x{:x})", func));
    call.set_return(emu, 0);
}

fn api_gmon_start(emu: &mut Emu) {
    let call = UnixApi;
    trace(emu, "__gmon_start__()");
    call.set_return(emu, 0);
}

fn linux_allocate(emu: &mut Emu, size: u64) -> u64 {
    let alloc = match emu.maps.alloc(size) {
        Some(a) => a,
        None => {
            log::error!("Linux malloc: out of memory (size={})", size);
            return 0;
        }
    };
    if emu
        .maps
        .create_map(
            &format!("alloc_{:x}", alloc),
            alloc,
            size,
            Permission::READ_WRITE,
        )
        .is_err()
    {
        log::error!("Linux malloc: cannot create map at 0x{:x}", alloc);
        return 0;
    }
    alloc
}

fn allocation_failure(emu: &mut Emu) {
    let call = UnixApi;
    api_try!(emu, unix::set_errno(emu, ENOMEM.wrapping_neg() as u32));
    call.set_return(emu, 0);
}

fn allocate(emu: &mut Emu, size: u64, api: &str, zeroed: bool) -> Option<u64> {
    let call = UnixApi;
    // Linux rejects allocations larger than PTRDIFF_MAX.
    if size > call.long_max(emu) {
        return None;
    }
    let size = size.max(1);
    let base = if emu.cfg.memory_guard {
        emu.kernel_alloc(Region::Slab, size, "malloc", api, zeroed)
    } else {
        // Fresh maps are already zero-filled.
        linux_allocate(emu, size)
    };
    (base != 0).then_some(base)
}

fn allocation_size(emu: &Emu, address: u64) -> Option<u64> {
    if emu.cfg.memory_guard {
        let chunk = emu.kernel.as_ref()?.heap.chunk_at(address)?;
        return (chunk.addr == address && !chunk.is_freed()).then_some(chunk.req_size);
    }
    let map = emu.maps.get_mem_by_addr(address)?;
    (map.get_base() == address && map.get_name().starts_with("alloc_")).then_some(map.size() as u64)
}

fn release(emu: &mut Emu, address: u64, api: &str) {
    if address == 0 {
        return;
    }
    if emu.cfg.memory_guard {
        emu.kernel_free(address, api);
    } else if allocation_size(emu, address).is_some() {
        emu.maps.dealloc(address);
    }
}

fn api_malloc(emu: &mut Emu) {
    let call = UnixApi;
    let size = api_try!(emu, call.arg(emu, 0));
    trace(emu, &format!("malloc({size})"));
    match allocate(emu, size, "malloc", false) {
        Some(base) => call.set_return(emu, base),
        None => allocation_failure(emu),
    }
}

fn api_calloc(emu: &mut Emu) {
    let call = UnixApi;
    let count = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    trace(emu, &format!("calloc({count}, {size})"));
    match count
        .checked_mul(size)
        .and_then(|total| allocate(emu, total, "calloc", true))
    {
        Some(base) => call.set_return(emu, base),
        None => allocation_failure(emu),
    }
}

fn api_realloc(emu: &mut Emu) {
    let call = UnixApi;
    let ptr = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, call.arg(emu, 1));
    trace(emu, &format!("realloc({ptr:#x}, {size})"));
    if ptr != 0 && size == 0 {
        release(emu, ptr, "realloc");
        call.set_return(emu, 0);
        return;
    }
    let old_size = if ptr == 0 {
        0
    } else if let Some(length) = allocation_size(emu, ptr) {
        length
    } else {
        api_try!(emu, unix::set_errno(emu, EINVAL.wrapping_neg() as u32));
        call.set_return(emu, 0);
        return;
    };
    let Some(base) = allocate(emu, size, "realloc", false) else {
        allocation_failure(emu);
        return;
    };
    if ptr != 0 {
        if let Err(error) = memory::copy(emu, base, ptr, size.min(old_size)) {
            release(emu, base, "realloc");
            unix::fault(emu, error);
            return;
        }
        release(emu, ptr, "realloc");
    }
    call.set_return(emu, base);
}

fn api_free(emu: &mut Emu) {
    let call = UnixApi;
    let ptr = api_try!(emu, call.arg(emu, 0));
    trace(emu, &format!("free({ptr:#x})"));
    release(emu, ptr, "free");
}

fn set_io_result(emu: &mut Emu, result: u64) {
    const MAX_ERRNO: u64 = 4095;
    let result = if (1..=MAX_ERRNO).contains(&result.wrapping_neg()) {
        Err(result.wrapping_neg() as u32)
    } else {
        Ok(result)
    };
    unix::set_libc_result(emu, result);
}

fn api_write(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg_u32(emu, 0));
    let buffer = api_try!(emu, call.arg(emu, 1));
    let count = api_try!(emu, call.arg(emu, 2));
    let result = files::write(emu, fd, buffer, count).unwrap_or_else(|| {
        io::write_buffers(
            emu,
            emu.cfg.arch,
            fd,
            &[(buffer, count)],
            |emu, _, bytes| {
                emu.emulated_stdout.extend_from_slice(bytes);
            },
        )
        .unwrap_or_else(|error| error)
    });
    trace(
        emu,
        &format!(
            "write(fd={fd}, buffer={buffer:#x}, count={count}) = {}",
            result as i64
        ),
    );
    set_io_result(emu, result);
}

fn api_read(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg_u32(emu, 0));
    let buffer = api_try!(emu, call.arg(emu, 1));
    let count = api_try!(emu, call.arg(emu, 2));
    let result = files::read(emu, fd, buffer, count)
        .unwrap_or_else(|| io::read_fd(emu, emu.cfg.arch, fd, buffer, count));
    trace(
        emu,
        &format!(
            "read(fd={fd}, buffer={buffer:#x}, count={count}) = {}",
            result as i64
        ),
    );
    set_io_result(emu, result);
}

fn api_open(emu: &mut Emu) {
    const PATH_MAX: u64 = 4096;
    let call = UnixApi;
    let path = api_try!(emu, call.arg(emu, 0));
    let flags = api_try!(emu, call.arg_u32(emu, 1));
    if emu.linux_files.is_some() {
        let mode = if files::open_needs_mode(emu.cfg.arch, flags) {
            api_try!(emu, call.arg_u32(emu, 2))
        } else {
            0
        };
        if let Some(result) = files::open(emu, path, flags, mode) {
            set_io_result(emu, result);
            return;
        }
    }
    let error = match memory::length(emu, path, PATH_MAX) {
        Err(_) => EFAULT,
        Ok(0) => ENOENT,
        Ok(PATH_MAX) => ENAMETOOLONG,
        Ok(_) => ENOSYS,
    };
    trace(
        emu,
        &format!("open(path={path:#x}, flags={flags:#x}) = {}", error as i64),
    );
    set_io_result(emu, error);
}

fn api_close(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg_u32(emu, 0));
    let result = files::close(emu, fd).unwrap_or_else(|| io::close_fd(emu, fd));
    trace(emu, &format!("close(fd={fd}) = {}", result as i64));
    set_io_result(emu, result);
}

fn api_strdup(emu: &mut Emu) {
    let call = UnixApi;
    let source = api_try!(emu, call.arg(emu, 0));
    let size = api_try!(emu, memory::length(emu, source, u64::MAX)) + 1;
    let Some(destination) = allocate(emu, size, "strdup", false) else {
        allocation_failure(emu);
        return;
    };
    trace(emu, &format!("strdup({source:#x}) -> {destination:#x}"));
    api_try!(emu, memory::copy(emu, destination, source, size));
    call.set_return(emu, destination);
}

fn api_strerror(emu: &mut Emu) {
    let call = UnixApi;
    let errnum = api_try!(emu, call.arg_i32(emu, 0));
    let msg = errno_message(errnum);
    return_string(emu, msg);
}

fn errno_message(errnum: i32) -> &'static str {
    match errnum {
        0 => "Success",
        1 => "Operation not permitted",
        2 => "No such file or directory",
        9 => "Bad file descriptor",
        12 => "Cannot allocate memory",
        13 => "Permission denied",
        22 => "Invalid argument",
        38 => "Function not implemented",
        _ => "Unknown error",
    }
}

fn api_getenv(emu: &mut Emu) {
    let call = UnixApi;
    let name = emu.maps.read_string(api_try!(emu, call.arg(emu, 0)));
    trace(emu, &format!("getenv(\"{}\") -> NULL", name));
    call.set_return(emu, 0);
}

fn api_setlocale(emu: &mut Emu) {
    trace(emu, "setlocale() -> \"C\"");
    return_string(emu, "C");
}

fn api_gettid(emu: &mut Emu) {
    let call = UnixApi;
    let tid = current_tid(emu);
    trace(emu, &format!("gettid() -> {tid}"));
    call.set_return(emu, tid);
}

fn api_getuid(emu: &mut Emu) {
    let call = UnixApi;
    trace(emu, &format!("getuid() -> {}", GUEST_ID));
    call.set_return(emu, GUEST_ID.into());
}

fn api_isatty(emu: &mut Emu) {
    let call = UnixApi;
    let fd = api_try!(emu, call.arg(emu, 0));
    let r = u64::from(fd <= 2);
    trace(emu, &format!("isatty({}) -> {}", fd, r));
    call.set_return(emu, r);
}

fn api_ioctl(emu: &mut Emu) {
    let call = UnixApi;
    const TIOCGWINSZ: u64 = 0x5413;
    const ROWS: u16 = 24;
    const COLUMNS: u16 = 80;
    let fd = api_try!(emu, call.arg_u32(emu, 0));
    let request = api_try!(emu, call.arg(emu, 1));
    trace(emu, &format!("ioctl({fd}, {request:#x})"));
    if request != TIOCGWINSZ || fd > 2 {
        set_io_result(emu, ENOTTY);
        return;
    }
    let buf = api_try!(emu, call.arg(emu, 2));
    let winsize = [ROWS, COLUMNS, 0, 0].map(u16::to_le_bytes);
    if memory::write(emu, buf, winsize.as_flattened()).is_err() {
        set_io_result(emu, EFAULT);
        return;
    }
    call.set_return(emu, 0);
}

fn api_signal(emu: &mut Emu) {
    let call = UnixApi;
    let sig = api_try!(emu, call.arg(emu, 0));
    trace(emu, &format!("signal({}) -> SIG_DFL", sig));
    call.set_return(emu, 0);
}

fn api_time(emu: &mut Emu) {
    let call = UnixApi;
    let tloc = api_try!(emu, call.arg(emu, 0));
    let now = emu.guest_unix_time().as_secs();
    if now > call.long_max(emu) {
        set_io_result(emu, EOVERFLOW);
        return;
    }
    if tloc != 0 {
        api_try!(emu, memory::write_word(emu, tloc, now));
    }
    trace(emu, &format!("time() -> {}", now));
    call.set_return(emu, now);
}

fn api_getopt(emu: &mut Emu) {
    let call = UnixApi;
    trace(emu, "getopt() -> -1");
    call.set_return(emu, -1i64 as u64);
}

fn api_mmap(emu: &mut Emu, wide_offset: bool) {
    let call = UnixApi;
    let address = api_try!(emu, call.arg(emu, 0));
    let length = api_try!(emu, call.arg(emu, 1));
    let prot = api_try!(emu, call.arg_u32(emu, 2));
    let flags = api_try!(emu, call.arg_u32(emu, 3));
    let fd = api_try!(emu, call.arg_i32(emu, 4));
    let offset = if wide_offset {
        api_try!(emu, call.arg_i64(emu, 5))
    } else {
        api_try!(emu, call.arg_long(emu, 5))
    };
    if offset < 0 || offset as u64 / PAGE_SIZE > call.size_max(emu) {
        set_io_result(emu, EINVAL);
        return;
    }
    let args = [
        address,
        length,
        prot as u64,
        flags as u64,
        fd as u64,
        offset as u64,
    ];
    let result = mappings::map(emu, emu.cfg.arch, args).unwrap_or_else(|errno| errno);
    set_io_result(emu, result);
}

fn api_mprotect(emu: &mut Emu) {
    let call = UnixApi;
    let addr = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    let prot = api_try!(emu, call.arg_u32(emu, 2));
    let value = mappings::protect(emu, addr, len, prot as u64).unwrap_or_else(|errno| errno);
    set_io_result(emu, value);
}

fn api_syscall(emu: &mut Emu) {
    let call = UnixApi;
    let number = api_try!(emu, call.arg(emu, 0));
    let mut args = [0; 6];
    for (i, arg) in args.iter_mut().enumerate() {
        *arg = api_try!(emu, call.arg(emu, i + 1));
    }
    if let Some(result) = call.invoke_syscall(emu, number, args, linux::gateway) {
        set_io_result(emu, result);
    }
}

fn api_perror(emu: &mut Emu) {
    let call = UnixApi;
    let ptr = api_try!(emu, call.arg(emu, 0));
    let label = if ptr == 0 {
        String::new()
    } else {
        emu.maps.read_string(ptr)
    };
    let address = api_try!(emu, unix::errno_address(emu));
    let errno = api_try!(emu, memory::read_u32(emu, address, 0));
    let message = errno_message(errno as i32);
    if label.is_empty() {
        eprintln!("{message}");
    } else {
        eprintln!("{label}: {message}");
    }
}

fn api_munmap(emu: &mut Emu) {
    let call = UnixApi;
    let addr = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    let value = mappings::unmap(emu, addr, len).unwrap_or_else(|errno| errno);
    set_io_result(emu, value);
}

fn unsupported(emu: &mut Emu, symbol: &str) {
    let call = UnixApi;
    log::warn!("linuxapi libc: unimplemented API {} -- returning 0", symbol);
    call.set_return(emu, 0);
}
