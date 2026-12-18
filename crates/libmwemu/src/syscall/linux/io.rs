use std::borrow::Cow;
use std::io::Write;

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{
    EAGAIN, EBADF, EFAULT, EINVAL, ENOSYS, ENOTTY, EPIPE, ESPIPE,
};
use crate::syscall::linux::constants::io::*;
use crate::syscall::linux::files::{self, Resource};

// Bound host work and buffering per call; callers can retry a short write.
const WRITE_CHUNK_BYTES: usize = 64 * 1024;
const IOVEC_FIELDS: usize = 2;
const PIPE_CAPACITY: usize = 64 * 1024;
const EVENT_BYTES: usize = size_of::<u64>();
const EVENT_MAX: u64 = u64::MAX - 1;

fn would_block(flags: u32) -> u64 {
    // Blocking scheduler integration is not modeled; never fabricate EOF or success.
    if flags & O_NONBLOCK != 0 {
        EAGAIN
    } else {
        ENOSYS
    }
}

pub(super) fn eventfd(emu: &mut Emu, call: LinuxSyscall, has_flags: bool) {
    let [initial, flags, ..] = call.args(emu);
    let flags = if has_flags { flags as u32 } else { 0 };
    let result = if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC) != 0 {
        EINVAL
    } else {
        let event = Resource::Event {
            value: initial as u32 as u64,
            semaphore: flags & EFD_SEMAPHORE != 0,
        };
        emu.linux_fds_mut()
            .allocate(event, flags & !EFD_SEMAPHORE | O_RDWR as u32)
    };
    log_red!(
        emu,
        "syscall eventfd(initial:{initial} flags:{flags:#x}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn pipe(emu: &mut Emu, call: LinuxSyscall, has_flags: bool) {
    let [output, flags, ..] = call.args(emu);
    let flags = if has_flags { flags as u32 } else { 0 };
    let result = if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        EINVAL
    } else if !writable(emu, call.arch, output, 2 * size_of::<u32>()) {
        EFAULT
    } else {
        let [reader, writer] = match emu.linux_fds_mut().pipe(flags) {
            Ok(pair) => pair,
            Err(error) => {
                call.set_return(emu, error);
                return;
            }
        };
        let pair = reader as u64 | (writer as u64) << u32::BITS;
        if emu.maps.write_qword(output, pair) {
            0
        } else {
            close_fd(emu, reader);
            close_fd(emu, writer);
            EFAULT
        }
    };
    log_red!(
        emu,
        "syscall pipe(output:{output:#x} flags:{flags:#x}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn close(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, ..] = call.args(emu);
    let result = close_fd(emu, fd as u32);
    log_red!(emu, "syscall close(fd:{fd}) ={}", result as i64);
    call.set_return(emu, result);
}

pub(crate) fn close_fd(emu: &mut Emu, fd: u32) -> u64 {
    emu.linux_fds_mut()
        .close(fd)
        .map_or_else(|error| error, |_| 0)
}

fn read_object(emu: &mut Emu, arch: Arch, fd: u32, address: u64, count: u64) -> Result<u64, u64> {
    let table = emu.linux_fds();
    let flags = table.status(fd)?;
    match table.resource(fd).ok_or(EBADF)? {
        Resource::Host { .. } => {
            files::read_host(emu, LinuxSyscall::new(arch), fd, address, count, None)
        }
        Resource::Stream(STDIN_FILENO) => Ok(0),
        Resource::Stream(_) | Resource::PipeWriter { .. } => Err(EBADF),
        Resource::Event { value, semaphore } => {
            if count < EVENT_BYTES as u64 {
                return Err(EINVAL);
            }
            if *value == 0 {
                return Err(would_block(flags));
            }
            let result = if *semaphore { 1 } else { *value };
            // Linux consumes the counter before copying the result to user memory.
            if let Some(Resource::Event { value, .. }) = emu.linux_fds_mut().resource_mut(fd) {
                *value -= result;
            }
            if !writable(emu, arch, address, EVENT_BYTES) || !emu.maps.write_qword(address, result)
            {
                return Err(EFAULT);
            }
            Ok(EVENT_BYTES as u64)
        }
        Resource::PipeReader { bytes } => {
            if count == 0 {
                return Ok(0);
            }
            if bytes.is_empty() {
                return if table.has_writer(fd) {
                    Err(would_block(flags))
                } else {
                    Ok(0)
                };
            }
            let size = count.min(bytes.len() as u64) as usize;
            if !writable(emu, arch, address, size) {
                return Err(EFAULT);
            }
            let data = bytes[..size].to_vec();
            if !emu.maps.write_bytes(address, &data) {
                return Err(EFAULT);
            }
            if let Some(Resource::PipeReader { bytes }) = emu.linux_fds_mut().resource_mut(fd) {
                bytes.drain(..size);
            }
            Ok(size as u64)
        }
        _ => Err(ENOSYS),
    }
}

pub(super) fn read(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, buffer, count, ..] = call.args(emu);
    let result = read_fd(emu, call.arch, fd as u32, buffer, count);
    log_red!(
        emu,
        "syscall read(fd:{fd} buf:{buffer:#x} count:{count}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(crate) fn read_fd(emu: &mut Emu, arch: Arch, fd: u32, buffer: u64, count: u64) -> u64 {
    read_object(emu, arch, fd, buffer, count).unwrap_or_else(|error| error)
}

fn writable_descriptor(emu: &Emu, fd: u32) -> Result<(), u64> {
    match emu.linux_fds().resource(fd).ok_or(EBADF)? {
        Resource::Stream(STDOUT_FILENO | STDERR_FILENO)
        | Resource::PipeWriter { .. }
        | Resource::Event { .. } => Ok(()),
        Resource::Stream(_) | Resource::PipeReader { .. } => Err(EBADF),
        _ => Err(ENOSYS),
    }
}

fn accessible(emu: &Emu, arch: Arch, address: u64, size: usize, permission: Permission) -> bool {
    LinuxSyscall::new(arch).accessible(emu, address, size, permission)
}

fn writable(emu: &Emu, arch: Arch, address: u64, size: usize) -> bool {
    accessible(emu, arch, address, size, Permission::WRITE)
}

pub(super) fn emit(emu: &mut Emu, fd: u32, bytes: &[u8]) {
    if cfg!(test) && fd == STDOUT_FILENO {
        // Capture the sink in tests without writing to the host terminal.
        emu.emulated_stdout.extend_from_slice(bytes);
    }
    if !cfg!(test) {
        if fd == STDOUT_FILENO {
            let _ = std::io::stdout().write_all(bytes);
            let _ = std::io::stdout().flush();
        } else {
            let _ = std::io::stderr().write_all(bytes);
            let _ = std::io::stderr().flush();
        }
    }
}

pub(super) fn read_bytes(
    emu: &Emu,
    arch: Arch,
    address: u64,
    size: usize,
) -> Result<Cow<'_, [u8]>, u64> {
    if size == 0 {
        return Ok(Cow::Borrowed(&[]));
    }
    if !accessible(emu, arch, address, size, Permission::READ) {
        return Err(EFAULT);
    }
    if let Some(map) = emu.maps.get_mem_by_addr(address)
        && map.inside(address + size as u64 - 1)
    {
        return emu.maps.read_bytes_option(address, size).ok_or(EFAULT);
    }
    // Maps' borrowed fast path requires a single map. Adjacent readable maps are valid too.
    (0..size)
        .map(|offset| emu.maps.read_byte(address + offset as u64).ok_or(EFAULT))
        .collect::<Result<Vec<_>, _>>()
        .map(Cow::Owned)
}

fn gather(emu: &Emu, arch: Arch, buffers: &[(u64, u64)]) -> Result<Vec<u8>, u64> {
    let mut bytes = Vec::new();
    for &(address, count) in buffers {
        let size = count.min((WRITE_CHUNK_BYTES - bytes.len()) as u64) as usize;
        if size == 0 {
            continue;
        }
        let data = match read_bytes(emu, arch, address, size) {
            Ok(data) => data,
            Err(error) => {
                return if bytes.is_empty() {
                    Err(error)
                } else {
                    Ok(bytes)
                };
            }
        };
        bytes.extend_from_slice(&data);
        if bytes.len() == WRITE_CHUNK_BYTES {
            break;
        }
    }
    Ok(bytes)
}

fn write_event(
    emu: &mut Emu,
    arch: Arch,
    fd: u32,
    flags: u32,
    address: u64,
    count: u64,
) -> Result<u64, u64> {
    if count != EVENT_BYTES as u64 {
        return Err(EINVAL);
    }
    let bytes = read_bytes(emu, arch, address, EVENT_BYTES)?;
    let mut word = [0; EVENT_BYTES];
    word.copy_from_slice(&bytes);
    let value = u64::from_le_bytes(word);
    if value == u64::MAX {
        return Err(EINVAL);
    }
    let Some(Resource::Event { value: current, .. }) = emu.linux_fds_mut().resource_mut(fd) else {
        return Err(EBADF);
    };
    *current = current
        .checked_add(value)
        .filter(|value| *value <= EVENT_MAX)
        .ok_or_else(|| would_block(flags))?;
    Ok(EVENT_BYTES as u64)
}

fn write_events(
    emu: &mut Emu,
    arch: Arch,
    fd: u32,
    flags: u32,
    buffers: &[(u64, u64)],
) -> Result<u64, u64> {
    // eventfd has a scalar write callback: writev invokes it once per vector.
    let mut written = 0;
    for &(address, count) in buffers {
        match write_event(emu, arch, fd, flags, address, count) {
            Ok(size) => written += size,
            Err(error) => {
                return if written == 0 {
                    Err(error)
                } else {
                    Ok(written)
                };
            }
        }
    }
    Ok(written)
}

pub(crate) fn write_buffers(
    emu: &mut Emu,
    arch: Arch,
    fd: u32,
    buffers: &[(u64, u64)],
    output: fn(&mut Emu, u32, &[u8]),
) -> Result<u64, u64> {
    writable_descriptor(emu, fd)?;
    let flags = emu.linux_fds().status(fd)?;
    match emu.linux_fds().resource(fd) {
        Some(Resource::Event { .. }) => write_events(emu, arch, fd, flags, buffers),
        Some(Resource::PipeWriter { reader }) => {
            let reader = *reader;
            let bytes = gather(emu, arch, buffers)?;
            if bytes.is_empty() {
                return Ok(0);
            }
            let Some(Resource::PipeReader { bytes: queue }) = emu.linux_fds_mut().by_id_mut(reader)
            else {
                return Err(EPIPE);
            };
            let capacity = PIPE_CAPACITY.saturating_sub(queue.len());
            if capacity == 0 || (bytes.len() <= PIPE_BUF && bytes.len() > capacity) {
                return Err(would_block(flags));
            }
            let size = bytes.len().min(capacity);
            queue.extend_from_slice(&bytes[..size]);
            Ok(size as u64)
        }
        Some(Resource::Stream(stream)) => {
            let stream = *stream;
            let bytes = gather(emu, arch, buffers)?;
            let count = bytes.len() as u64;
            output(emu, stream, &bytes);
            Ok(count)
        }
        _ => Err(EBADF),
    }
}

pub(super) fn write(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, buffer, count, ..] = call.args(emu);
    let result = write_buffers(emu, call.arch, fd as u32, &[(buffer, count)], emit)
        .unwrap_or_else(|error| error);
    log_red!(
        emu,
        "syscall write(fd:{fd} buf:{buffer:#x} count:{count}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn read_iovecs(
    emu: &Emu,
    arch: Arch,
    address: u64,
    count: u64,
) -> Result<Vec<(u64, u64)>, u64> {
    if count > UIO_MAXIOV as u64 {
        return Err(EINVAL);
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let word_size = if arch.is_64bits() {
        size_of::<u64>()
    } else {
        size_of::<u32>()
    };
    let entry_size = IOVEC_FIELDS * word_size;
    let size = count as usize * entry_size;
    let data = read_bytes(emu, arch, address, size)?;
    let read_word = |bytes: &[u8]| {
        let mut word = [0; size_of::<u64>()];
        word[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(word)
    };
    let mut buffers = Vec::with_capacity(count as usize);
    let mut total = 0u64;
    let max_size = if arch.is_64bits() {
        i64::MAX as u64
    } else {
        i32::MAX as u64
    };
    for entry in data.chunks_exact(entry_size) {
        let buffer = read_word(&entry[..word_size]);
        let len = read_word(&entry[word_size..]);
        total = total
            .checked_add(len)
            .filter(|total| *total <= max_size)
            .ok_or(EINVAL)?;
        buffers.push((buffer, len));
    }
    Ok(buffers)
}

pub(super) fn readv(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, address, count, ..] = call.args(emu);
    let result = emu
        .linux_fds()
        .status(fd as u32)
        .and_then(|_| read_iovecs(emu, call.arch, address, count))
        .and_then(|buffers| {
            let mut total = 0;
            for (buffer, len) in buffers {
                if len == 0 {
                    continue;
                }
                match read_object(emu, call.arch, fd as u32, buffer, len) {
                    Ok(bytes) => {
                        total += bytes;
                        if bytes < len {
                            break;
                        }
                    }
                    Err(errno) if total == 0 => return Err(errno),
                    Err(_) => break,
                }
            }
            Ok(total)
        });
    call.set_result(emu, result);
}

pub(super) fn writev(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, address, count, ..] = call.args(emu);
    let result = writable_descriptor(emu, fd as u32)
        .and_then(|()| read_iovecs(emu, call.arch, address, count))
        .and_then(|buffers| {
            if buffers.iter().all(|(_, count)| *count == 0) {
                Ok(0)
            } else {
                write_buffers(emu, call.arch, fd as u32, &buffers, emit)
            }
        })
        .unwrap_or_else(|error| error);
    log_red!(
        emu,
        "syscall writev(fd:{fd} iov:{address:#x} count:{count}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn ioctl(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, request, ..] = call.args(emu);
    // No terminal is attached to the emulated streams.
    let result = if emu.linux_fds().resource(fd as u32).is_some() {
        ENOTTY
    } else {
        EBADF
    };
    log_red!(
        emu,
        "linux ioctl fd={fd} request={request:#x} result={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn seek_offset(
    cursor: &mut u64,
    offset: i64,
    whence: u64,
    end: Option<u64>,
) -> Result<u64, u64> {
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => *cursor,
        SEEK_END => end.ok_or(EINVAL)?,
        _ => return Err(EINVAL),
    };
    *cursor = base
        .checked_add_signed(offset)
        .filter(|off| *off <= i64::MAX as u64)
        .ok_or(EINVAL)?;
    Ok(*cursor)
}

pub(super) fn lseek(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, offset, whence, ..] = call.args(emu);
    let offset = if call.arch == Arch::X86 {
        offset as i32 as i64
    } else {
        offset as i64
    };
    let result = match emu.linux_fds().resource(fd as u32) {
        Some(Resource::Host { .. }) => {
            files::seek_host(emu, fd as u32, offset, whence).unwrap_or_else(|errno| errno)
        }
        Some(_) => ESPIPE,
        None => EBADF,
    };
    log_red!(
        emu,
        "linux lseek fd={fd} offset={offset} whence={whence} result={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn fcntl(emu: &mut Emu, call: LinuxSyscall) {
    let [fd, command, argument, ..] = call.args(emu);
    let fd = fd as u32;
    let result = emu
        .linux_fds_mut()
        .fcntl(fd, command as u32, argument)
        .unwrap_or_else(|e| e);
    log_red!(
        emu,
        "syscall fcntl(fd:{fd} cmd:{command}) ={}",
        result as i64
    );
    call.set_return(emu, result);
}
