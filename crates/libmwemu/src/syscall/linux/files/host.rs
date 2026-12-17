//! Read-only host files. Guest paths never reach this adapter when a virtual filesystem is set.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::stat::Metadata;
use super::syscalls::{AT_EMPTY_PATH, AT_SYMLINK_NOFOLLOW, Op, dirent, put, split_offset, text};
use super::{AT_FDCWD, O_ACCMODE, Resource, directory_flag};
#[cfg(not(unix))]
use super::{S_IFDIR, S_IFLNK, S_IFREG};
use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::sandbox;
use crate::syscall::linux::constants::errors::{
    EBADF, EFAULT, EINVAL, EISDIR, ENOENT, ENOTDIR, EOVERFLOW, EROFS, ESPIPE,
};
use crate::syscall::linux::io;

#[cfg(unix)]
fn metadata(m: &fs::Metadata) -> Metadata {
    use std::os::unix::fs::MetadataExt;
    Metadata {
        dev: m.dev(),
        ino: m.ino(),
        nlink: m.nlink(),
        mode: m.mode(),
        size: m.size(),
        blksize: m.blksize(),
        blocks: m.blocks(),
        atime: m.atime(),
        ctime: m.ctime(),
        mtime: m.mtime(),
        rdev: m.rdev(),
    }
}

#[cfg(not(unix))]
fn metadata(m: &fs::Metadata) -> Metadata {
    let mode = if m.is_dir() {
        S_IFDIR | 0o755
    } else if m.is_symlink() {
        S_IFLNK | 0o777
    } else {
        S_IFREG | 0o644
    };
    Metadata {
        dev: 0,
        ..Metadata::descriptor(0, mode, m.len())
    }
}

pub(super) fn handle(emu: &mut Emu, call: LinuxSyscall, op: Op, args: [u64; 6]) -> Option<u64> {
    let [a, b, c, d, e, _] = args;
    let fd = a as u32;
    let result = match op {
        Op::Open => open(emu, call, AT_FDCWD, a, b as u32),
        Op::OpenAt => open(emu, call, a as i32, b, c as u32),
        Op::Pread => {
            let offset = if call.arch == Arch::X86 {
                split_offset(d, e)
            } else {
                d
            };
            read(emu, call, fd, b, c, Some(offset))
        }
        Op::GetDents => getdents(emu, fd, b, c as u32),
        Op::Fstat
        | Op::Fstat64
        | Op::Stat
        | Op::Stat64
        | Op::Lstat
        | Op::Lstat64
        | Op::FstatAt
        | Op::Statx => stat(emu, call, op, args),
        Op::Readlink => readlink(emu, AT_FDCWD, a, b, c),
        Op::ReadlinkAt => readlink(emu, a as i32, b, c, d),
        Op::Access => access(emu, AT_FDCWD, a, b),
        Op::AccessAt => access(emu, a as i32, b, c),
        Op::LongSeek => {
            if !call.accessible(emu, d, size_of::<u64>(), Permission::WRITE) {
                return Some(EFAULT);
            }
            seek(emu, fd, split_offset(c, b) as i64, e)
                .and_then(|offset| put(emu, d, &offset.to_le_bytes()).map(|_| 0))
        }
        _ => return None,
    };
    Some(result.unwrap_or_else(|errno| errno))
}

fn resolve(emu: &Emu, dir: i32, ptr: u64, allow_empty: bool) -> Result<PathBuf, u64> {
    let name = text(emu, ptr)?;
    if name.is_empty() {
        if !allow_empty {
            return Err(ENOENT);
        }
        return emu
            .linux_fds()
            .host_path(dir as u32)
            .map(PathBuf::from)
            .ok_or(EBADF);
    }
    let path = Path::new(&name);
    let path = if path.is_absolute() || name.starts_with('/') || dir == AT_FDCWD {
        // When a rootfs jail is configured, translate absolute guest paths
        // into the jail; without rootfs this falls back to the raw path.
        if emu.cfg.rootfs.is_some() {
            sandbox::translate_unix(&emu.cfg.rootfs, &name).map_err(|_| ENOENT)?
        } else {
            PathBuf::from(path)
        }
    } else {
        let parent = Path::new(emu.linux_fds().host_path(dir as u32).ok_or(EBADF)?);
        if !parent.is_dir() {
            return Err(ENOTDIR);
        }
        parent.join(path)
    };
    // Avoid host NSS services during guest startup.
    if [
        "/run/systemd",
        "/run/dbus",
        "/var/run/systemd",
        "/run/nscd",
        "/etc/ld.so.preload",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
    {
        return Err(ENOENT);
    }
    Ok(path)
}

fn open(emu: &mut Emu, call: LinuxSyscall, dir: i32, ptr: u64, flags: u32) -> Result<u64, u64> {
    let path = resolve(emu, dir, ptr, false)?;
    let info = fs::metadata(&path).map_err(|_| ENOENT)?;
    if flags & directory_flag(call.arch) != 0 && !info.is_dir() {
        return Err(ENOTDIR);
    }
    if flags & O_ACCMODE != 0 {
        return Err(EROFS);
    }
    if !info.is_file() && !info.is_dir() {
        return Err(ENOENT);
    }
    Ok(emu
        .linux_fds_mut()
        .open_host(path.to_str().ok_or(EINVAL)?, flags))
}

fn access(emu: &Emu, dir: i32, ptr: u64, mode: u64) -> Result<u64, u64> {
    const W_OK: u64 = 2;
    if mode & !7 != 0 {
        return Err(EINVAL);
    }
    let path = resolve(emu, dir, ptr, false)?;
    if !path.exists() {
        return Err(ENOENT);
    }
    if mode & W_OK != 0 {
        return Err(EROFS);
    }
    Ok(0)
}

pub(crate) fn read(
    emu: &mut Emu,
    call: LinuxSyscall,
    fd: u32,
    address: u64,
    size: u64,
    position: Option<u64>,
) -> Result<u64, u64> {
    const MAX_READ: u64 = 1024 * 1024;
    let Some(Resource::Host { path, offset }) = emu.linux_fds().resource(fd) else {
        return Err(if emu.linux_fds().resource(fd).is_some() {
            ESPIPE
        } else {
            EBADF
        });
    };
    if !emu.uses_linux_host_files() {
        return Err(EBADF);
    }
    let offset = position.unwrap_or(*offset);
    if offset > i64::MAX as u64 {
        return Err(EINVAL);
    }
    if Path::new(path).is_dir() {
        return Err(EISDIR);
    }
    let mut file = File::open(path).map_err(|_| ENOENT)?;
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(offset)).map_err(|_| EINVAL)?;
    file.take(size.min(MAX_READ))
        .read_to_end(&mut bytes)
        .map_err(|_| EINVAL)?;
    if !call.accessible(emu, address, bytes.len(), Permission::WRITE) {
        return Err(EFAULT);
    }
    let n = put(emu, address, &bytes)?;
    if position.is_none()
        && let Some(Resource::Host { offset, .. }) = emu.linux_fds_mut().resource_mut(fd)
    {
        *offset += n;
    }
    Ok(n)
}

pub(crate) fn seek(emu: &mut Emu, fd: u32, offset: i64, whence: u64) -> Result<u64, u64> {
    if !emu.uses_linux_host_files() {
        return Err(EBADF);
    }
    match emu.linux_fds_mut().resource_mut(fd) {
        Some(Resource::Host {
            path,
            offset: cursor,
        }) => {
            let end = fs::metadata(path).ok().map(|m| m.len());
            io::seek_offset(cursor, offset, whence, end)
        }
        Some(_) => Err(ESPIPE),
        None => Err(EBADF),
    }
}

fn getdents(emu: &mut Emu, fd: u32, buf: u64, count: u32) -> Result<u64, u64> {
    const DT_UNKNOWN: u8 = 0;
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;
    const DT_LNK: u8 = 10;
    let Some(Resource::Host { path, offset }) = emu.linux_fds().resource(fd) else {
        return Err(if emu.linux_fds().resource(fd).is_some() {
            ENOTDIR
        } else {
            EBADF
        });
    };
    let mut cursor = *offset;
    let entries = fs::read_dir(path).map_err(|_| ENOTDIR)?;
    let mut written = 0;
    let mut record = Vec::new();
    for entry in entries.flatten().skip(cursor as usize) {
        let kind = match entry.file_type() {
            Ok(ft) if ft.is_dir() => DT_DIR,
            Ok(ft) if ft.is_symlink() => DT_LNK,
            Ok(ft) if ft.is_file() => DT_REG,
            _ => DT_UNKNOWN,
        };
        let name = entry.file_name();
        dirent(
            &mut record,
            cursor + 1,
            cursor + 1,
            kind,
            name.as_encoded_bytes(),
        );
        if written + record.len() as u64 > count as u64 {
            if written == 0 {
                return Err(EINVAL);
            }
            break;
        }
        if let Err(errno) = buf
            .checked_add(written)
            .ok_or(EFAULT)
            .and_then(|at| put(emu, at, &record))
        {
            if written == 0 {
                return Err(errno);
            }
            break;
        }
        written += record.len() as u64;
        cursor += 1;
    }
    if let Some(Resource::Host { offset, .. }) = emu.linux_fds_mut().resource_mut(fd) {
        *offset = cursor;
    }
    Ok(written)
}

fn stat(emu: &mut Emu, call: LinuxSyscall, op: Op, args: [u64; 6]) -> Result<u64, u64> {
    let [a, b, c, d, e, _] = args;
    let (path, output, flags) = match op {
        Op::Fstat | Op::Fstat64 => (
            PathBuf::from(emu.linux_fds().host_path(a as u32).ok_or(EBADF)?),
            b,
            0,
        ),
        Op::Statx => (resolve(emu, a as i32, b, c & AT_EMPTY_PATH != 0)?, e, c),
        Op::FstatAt => (resolve(emu, a as i32, b, d & AT_EMPTY_PATH != 0)?, c, d),
        Op::Lstat | Op::Lstat64 => (resolve(emu, AT_FDCWD, a, false)?, b, AT_SYMLINK_NOFOLLOW),
        _ => (resolve(emu, AT_FDCWD, a, false)?, b, 0),
    };
    let info = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    }
    .map_err(|_| ENOENT)?;
    let info = metadata(&info);
    if matches!(op, Op::Statx) {
        return info.write_statx(emu, output);
    }
    let large = matches!(op, Op::Fstat64 | Op::Stat64 | Op::Lstat64 | Op::FstatAt);
    if call.arch == Arch::X86 && !large && info.size > i32::MAX as u64 {
        return Err(EOVERFLOW);
    }
    info.write(emu, call.arch, output, large)
}

fn readlink(emu: &mut Emu, dir: i32, ptr: u64, output: u64, size: u64) -> Result<u64, u64> {
    if size == 0 {
        return Err(EINVAL);
    }
    let path = resolve(emu, dir, ptr, false)?;
    let target = fs::read_link(path).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            ENOENT
        } else {
            EINVAL
        }
    })?;
    let bytes = target.as_os_str().as_encoded_bytes();
    put(emu, output, &bytes[..bytes.len().min(size as usize)])
}
