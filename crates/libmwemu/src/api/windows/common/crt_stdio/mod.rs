//! Unbuffered binary streams over the existing file-root jail. Text translation and interprocess sharing are not modeled.

use std::io::{self, ErrorKind};

use clearerr::clearerr;
use fclose::fclose;
use fflush::fflush;
use fgetc::{fgetc, read_stdin};
use fgets::fgets;
use filelength::filelength;
use fileno::fileno;
use fopen::fopen;
use fopen_s::fopen_s;
use formatted::CommonBuffer;
use fread::fread;
use fseek::fseek;
use ftell::ftell;
use fwrite::fwrite;
use get_osfhandle::get_osfhandle;
use rewind::rewind;
use stream_flag::stream_flag;

use crate::emu;
use crate::emu::object_handle::FileHandle;
use crate::exception::types::ExceptionType;
use crate::maps::buffers::BufferKind;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt::{self, Runtime};
use crate::winapi::common::{buffers, file_names, strings};
use crate::windows::constants::crt::*;
use crate::windows::constants::files::*;
use crate::windows::constants::security::*;

mod descriptors;
mod formatted;
pub(crate) mod scan;

mod stream_objects;

mod clearerr;

mod fclose;

mod fflush;

mod fgetc;

mod fgets;

mod filelength;

mod fileno;

mod fopen;

mod fopen_s;

mod fread;

mod fseek;

mod ftell;

mod fwrite;

mod get_osfhandle;

mod rewind;

mod stream_flag;

// Guest stream layouts: MSVCRT FILE and UCRT __crt_stdio_stream_data.
const MSVCRT_STREAM_SIZE_32: u64 = 32;
const MSVCRT_STREAM_SIZE_64: u64 = 48;
const UCRT_STREAM_SIZE_32: u64 = 56;
const UCRT_STREAM_SIZE_64: u64 = 88;
const STREAM_FILE_OFFSET_32: u64 = 16;
const MSVCRT_STREAM_FILE_OFFSET_64: u64 = 28;
const UCRT_STREAM_FILE_OFFSET_64: u64 = 24;
const IO_CHUNK_BYTES: usize = 64 * 1024;

/// 0-2 are the standard streams.
const FIRST_FD: i32 = 3;

struct Stream {
    file: u64,
    fd: i32,
    eof: bool,
    error: bool,
}

#[derive(Clone, Copy)]
struct Descriptor {
    fd: i32,
    handle: u32,
    append: bool,
    readable: bool,
    writable: bool,
}

#[derive(Default)]
struct RuntimeIo {
    standard_base: Option<u64>,
    streams: Vec<Stream>,
    descriptors: Vec<Descriptor>,
    closed_standard: [bool; 3],
}

/// Host-backed files are not restored by native snapshots; their stream registry starts empty.
#[derive(Default)]
pub(crate) struct CrtIoState {
    msvcrt: RuntimeIo,
    ucrt: RuntimeIo,
}

impl Runtime {
    fn io(self, emu: &mut emu::Emu) -> &mut RuntimeIo {
        match self {
            Self::Msvcrt => &mut emu.crt_io.msvcrt,
            Self::Ucrt => &mut emu.crt_io.ucrt,
        }
    }

    fn stream_layout(self, emu: &emu::Emu) -> (u64, u64) {
        match (self, emu.cfg.arch.is_64bits()) {
            (Self::Msvcrt, false) => (MSVCRT_STREAM_SIZE_32, STREAM_FILE_OFFSET_32),
            (Self::Msvcrt, true) => (MSVCRT_STREAM_SIZE_64, MSVCRT_STREAM_FILE_OFFSET_64),
            (Self::Ucrt, false) => (UCRT_STREAM_SIZE_32, STREAM_FILE_OFFSET_32),
            (Self::Ucrt, true) => (UCRT_STREAM_SIZE_64, UCRT_STREAM_FILE_OFFSET_64),
        }
    }
}

fn set_errno(emu: &mut emu::Emu, runtime: Runtime, value: i32) {
    let Some(cell) = crt::errno_address(emu, runtime) else {
        emu.exception(ExceptionType::BadAddressDereferencing);
        return;
    };
    if !emu.maps.write_bytes(cell, &value.to_le_bytes()) {
        emu.exception(ExceptionType::BadAddressDereferencing);
    }
}

// --- streams ---

/// kernel32 handle behind a stream.
fn stream_handle(emu: &mut emu::Emu, runtime: Runtime, file: u64) -> Option<u32> {
    let state = runtime.io(emu);
    let fd = state.streams.iter().find(|s| s.file == file)?.fd;
    state
        .descriptors
        .iter()
        .find(|d| d.fd == fd)
        .map(|d| d.handle)
}

fn with_stream<T>(
    emu: &mut emu::Emu,
    runtime: Runtime,
    file: u64,
    f: impl FnOnce(&mut Stream) -> T,
) -> Option<T> {
    let state = runtime.io(emu);
    state.streams.iter_mut().find(|s| s.file == file).map(f)
}

fn read_text(emu: &emu::Emu, ptr: u64, wide: bool) -> Option<String> {
    (ptr != 0)
        .then(|| strings::read_text_checked(emu, ptr, wide))
        .flatten()
}

/// Open `path` with an fopen mode string; the new FILE* or an errno value.
fn open(emu: &mut emu::Emu, runtime: Runtime, path: &str, mode: &str) -> Result<u64, i32> {
    let (stream_size, file_offset) = runtime.stream_layout(emu);
    let stream = buffers::allocate(emu, stream_size, 16, 0, BufferKind::Crt).ok_or(ENOMEM)?;
    if !emu.maps.fill_range(stream, 0, stream_size as usize) {
        buffers::free(emu, stream, BufferKind::Crt);
        return Err(ENOMEM);
    }
    let fd = match mode_descriptor(emu, runtime, path, mode) {
        Ok(fd) => fd,
        Err(error) => {
            buffers::free(emu, stream, BufferKind::Crt);
            return Err(error);
        }
    };
    if !emu.maps.write_dword(stream + file_offset, fd as u32) {
        close_descriptor(emu, runtime, fd);
        buffers::free(emu, stream, BufferKind::Crt);
        return Err(ENOMEM);
    }
    runtime.io(emu).streams.push(Stream {
        file: stream,
        fd,
        eof: false,
        error: false,
    });
    Ok(stream)
}

fn mode_descriptor(
    emu: &mut emu::Emu,
    runtime: Runtime,
    path: &str,
    mode: &str,
) -> Result<i32, i32> {
    let update = mode.contains('+');
    let (disposition, mut access, append) = match mode.chars().next() {
        Some('r') => (OPEN_EXISTING as u32, GENERIC_READ, false),
        Some('w') if mode.contains('x') => (CREATE_NEW as u32, GENERIC_WRITE, false),
        Some('w') => (CREATE_ALWAYS as u32, GENERIC_WRITE, false),
        Some('a') => (OPEN_ALWAYS as u32, GENERIC_WRITE, true),
        _ => return Err(EINVAL),
    };
    if update {
        access |= GENERIC_READ | GENERIC_WRITE;
    }
    open_descriptor(emu, runtime, path, access, disposition, append)
}

fn open_descriptor(
    emu: &mut emu::Emu,
    runtime: Runtime,
    path: &str,
    access: u32,
    disposition: u32,
    append: bool,
) -> Result<i32, i32> {
    let state = runtime.io(emu);
    let fd = (0..i32::MAX)
        .find(|fd| {
            (*fd >= FIRST_FD || state.closed_standard[*fd as usize])
                && state.descriptors.iter().all(|entry| entry.fd != *fd)
        })
        .ok_or(EMFILE)?;
    let path = file_names::absolute_text(emu, path).map_err(|_| EINVAL)?;
    let file =
        FileHandle::new(emu, path, access, disposition, 0, 0).map_err(|error| {
            match error.downcast_ref::<io::Error>().map(|error| error.kind()) {
                Some(ErrorKind::NotFound) => ENOENT,
                Some(ErrorKind::AlreadyExists) => EEXIST,
                Some(ErrorKind::PermissionDenied) => EACCES,
                _ => EINVAL,
            }
        })?;
    let handle = emu.handle_management.insert_file_handle(file);
    runtime.io(emu).descriptors.push(Descriptor {
        fd,
        handle,
        append,
        readable: access & GENERIC_READ != 0,
        writable: access & GENERIC_WRITE != 0,
    });
    Ok(fd)
}

pub(crate) fn close_streams(emu: &mut emu::Emu, runtime: Runtime) {
    while let Some(file) = runtime.io(emu).streams.last().map(|stream| stream.file) {
        fclose::close_stream(emu, runtime, file);
    }
    runtime.io(emu).closed_standard.fill(true);
}

fn close_descriptor(emu: &mut emu::Emu, runtime: Runtime, fd: i32) -> bool {
    let state = runtime.io(emu);
    let removed = state
        .descriptors
        .iter()
        .position(|entry| entry.fd == fd)
        .map(|index| state.descriptors.remove(index));
    if removed.is_some() || ((0..FIRST_FD).contains(&fd) && !state.closed_standard[fd as usize]) {
        for stream in &mut state.streams {
            if stream.fd == fd {
                stream.fd = -1;
            }
        }
    }
    if let Some(entry) = removed {
        emu.handle_management.close_file_handle(entry.handle)
    } else if (0..FIRST_FD).contains(&fd) && !state.closed_standard[fd as usize] {
        state.closed_standard[fd as usize] = true;
        true
    } else {
        false
    }
}

fn io_length(emu: &emu::Emu, size: u64, count: u64) -> Option<usize> {
    let length = size.checked_mul(count)?;
    if !emu.cfg.arch.is_64bits() && length > u32::MAX as u64 {
        return None;
    }
    usize::try_from(length).ok()
}

fn read_into(
    emu: &mut emu::Emu,
    runtime: Runtime,
    file: u64,
    destination: u64,
    length: usize,
) -> Option<usize> {
    let fd = with_stream(emu, runtime, file, |stream| stream.fd)?;
    match descriptors::read_bytes(emu, runtime, fd, destination, length) {
        Ok(count) => {
            if count < length {
                with_stream(emu, runtime, file, |stream| stream.eof = true);
            }
            Some(count)
        }
        Err(error) => {
            with_stream(emu, runtime, file, |stream| stream.error = true);
            set_errno(emu, runtime, error);
            Some(0)
        }
    }
}

fn fd_handle(emu: &mut emu::Emu, runtime: Runtime, fd: i32) -> Option<u32> {
    let state = runtime.io(emu);
    state
        .descriptors
        .iter()
        .find(|d| d.fd == fd)
        .map(|d| d.handle)
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        __acrt_iob_func => stream_objects::iob(Runtime::from(library), true),
        __iob_func => stream_objects::iob(Runtime::from(library), false),
        freopen => stream_objects::reopen(Runtime::from(library), false),
        _wfreopen => stream_objects::reopen(Runtime::from(library), true),
        sprintf => formatted::buffer(formatted::BufferLimit::Unbounded, false),
        vsprintf => formatted::buffer(formatted::BufferLimit::Unbounded, true),
        snprintf => formatted::buffer(formatted::BufferLimit::Bounded, false),
        _snprintf => formatted::buffer(formatted::BufferLimit::Legacy, false),
        vsnprintf => formatted::buffer(formatted::BufferLimit::Bounded, true),
        _vsnprintf => formatted::buffer(formatted::BufferLimit::Legacy, true),
        fprintf => formatted::print(Runtime::from(library), formatted::PrintTarget::Stream, false),
        vfprintf => formatted::print(Runtime::from(library), formatted::PrintTarget::Stream, true),
        __stdio_common_vsprintf => formatted::narrow_buffer(Runtime::from(library), CommonBuffer::Plain),
        __stdio_common_vsprintf_s => formatted::narrow_buffer(Runtime::from(library), CommonBuffer::Secure),
        __stdio_common_vsnprintf_s => formatted::narrow_buffer(Runtime::from(library), CommonBuffer::CountedSecure),
        __stdio_common_vswprintf => formatted::wide_buffer(Runtime::from(library), CommonBuffer::Plain),
        __stdio_common_vsnwprintf_s => formatted::wide_buffer(Runtime::from(library), CommonBuffer::CountedSecure),
        __stdio_common_vfprintf => formatted::print(Runtime::from(library), formatted::PrintTarget::Common, true),
        printf => formatted::print(Runtime::from(library), formatted::PrintTarget::Stdout, false),
        vprintf => formatted::print(Runtime::from(library), formatted::PrintTarget::Stdout, true),
        puts => stream_objects::standard_output(Runtime::from(library), true),
        putchar => stream_objects::standard_output(Runtime::from(library), false),
        putc => stream_objects::put(Runtime::from(library), false),
        fputc => stream_objects::put(Runtime::from(library), false),
        fputs => stream_objects::put(Runtime::from(library), true),
        _open => descriptors::open(Runtime::from(library), false),
        _wopen => descriptors::open(Runtime::from(library), true),
        _read => descriptors::read(Runtime::from(library)),
        _write => descriptors::write(Runtime::from(library)),
        _close => descriptors::close(Runtime::from(library)),
        fopen => fopen(Runtime::from(library), false, false),
        _fsopen => fopen(Runtime::from(library), true, false),
        _wfopen => fopen(Runtime::from(library), false, true),
        _wfsopen => fopen(Runtime::from(library), true, true),
        fopen_s => fopen_s(Runtime::from(library), false),
        _wfopen_s => fopen_s(Runtime::from(library), true),
        fclose => fclose(Runtime::from(library)),
        fread => fread(Runtime::from(library)),
        fwrite => fwrite(Runtime::from(library)),
        fgetc => fgetc(Runtime::from(library)),
        getc => fgetc(Runtime::from(library)),
        getchar => read_stdin(),
        _fgetchar => read_stdin(),
        fgets => fgets(Runtime::from(library)),
        fseek => fseek(Runtime::from(library), false),
        _fseeki64 => fseek(Runtime::from(library), true),
        ftell => ftell(Runtime::from(library), true),
        _ftelli64 => ftell(Runtime::from(library), false),
        rewind => rewind(Runtime::from(library)),
        feof => stream_flag(Runtime::from(library), |s| s.eof),
        ferror => stream_flag(Runtime::from(library), |s| s.error),
        clearerr => clearerr(Runtime::from(library)),
        setvbuf => stream_objects::setvbuf(Runtime::from(library)),
        fflush => fflush(Runtime::from(library)),
        _fileno => fileno(Runtime::from(library)),
        _filelength => filelength(Runtime::from(library), true),
        _filelengthi64 => filelength(Runtime::from(library), false),
        _get_osfhandle => get_osfhandle(Runtime::from(library)),
    }
}
