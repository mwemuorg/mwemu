use goblin::elf::{
    Elf,
    header::{EM_386, EM_AARCH64, EM_X86_64, ET_DYN, ET_EXEC},
    program_header::PT_LOAD,
};

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::*;
use crate::syscall::linux::constants::io::{O_CLOEXEC, O_WRONLY};
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::{io, process, thread};

use super::host;
use super::proc_maps::proc_maps;
use super::process::PendingExec;
use super::stat::Metadata;
use super::{
    AT_FDCWD, FileTable, LinuxFiles, MAX_IO, MAX_PATH, MAX_STORAGE, Node, O_ACCMODE, O_CREAT,
    O_TRUNC, Resource, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK,
};

pub(super) const AT_EMPTY_PATH: u64 = 0x1000;
pub(super) const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;

#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    Open,
    OpenAt,
    Creat,
    Chdir,
    Getcwd,
    Symlink,
    SymlinkAt,
    Lstat,
    Lstat64,
    Read,
    Readv,
    Pread,
    Write,
    Writev,
    Dup,
    Dup2,
    Dup3,
    Close,
    Seek,
    LongSeek,
    Memfd,
    Truncate,
    Truncate64,
    Mkdir,
    MkdirAt,
    Unlink,
    UnlinkAt,
    Rmdir,
    Readlink,
    ReadlinkAt,
    Stat,
    Stat64,
    Fstat,
    Fstat64,
    FstatAt,
    Statx,
    Chmod,
    Fchmod,
    FchmodAt,
    FchmodAt2,
    Access,
    AccessAt,
    Exec,
    ExecAt,
    Fcntl,
    GetDents,
}

fn operation(arch: Arch, nr: u64) -> Option<Op> {
    use Arch::{Aarch64, X86, X86_64};
    Some(match (arch, nr) {
        (X86, NR32_READ) | (X86_64, NR64_READ) | (Aarch64, NRA64_READ) => Op::Read,
        (X86, NR32_WRITE) | (X86_64, NR64_WRITE) | (Aarch64, NRA64_WRITE) => Op::Write,
        (X86, NR32_CREAT) | (X86_64, NR64_CREAT) => Op::Creat,
        (X86, NR32_OPEN) | (X86_64, NR64_OPEN) => Op::Open,
        (X86, NR32_DUP) | (X86_64, NR64_DUP) | (Aarch64, NRA64_DUP) => Op::Dup,
        (X86, NR32_DUP2) | (X86_64, NR64_DUP2) => Op::Dup2,
        (X86, NR32_DUP3) | (X86_64, NR64_DUP3) | (Aarch64, NRA64_DUP3) => Op::Dup3,
        (X86, NR32_CLOSE) | (X86_64, NR64_CLOSE) | (Aarch64, NRA64_CLOSE) => Op::Close,
        (X86, NR32_UNLINK) | (X86_64, NR64_UNLINK) => Op::Unlink,
        (X86, NR32_EXECVE) | (X86_64, NR64_EXECVE) | (Aarch64, NRA64_EXECVE) => Op::Exec,
        (X86, NR32_CHMOD) | (X86_64, NR64_CHMOD) => Op::Chmod,
        (X86, NR32_LSEEK) | (X86_64, NR64_LSEEK) | (Aarch64, NRA64_LSEEK) => Op::Seek,
        (X86, NR32_ACCESS) | (X86_64, NR64_ACCESS) => Op::Access,
        (X86, NR32_MKDIR) | (X86_64, NR64_MKDIR) => Op::Mkdir,
        (X86, NR32_RMDIR) | (X86_64, NR64_RMDIR) => Op::Rmdir,
        (X86, NR32_FCNTL) | (X86, NR32_FCNTL64) | (X86_64, NR64_FCNTL) | (Aarch64, NRA64_FCNTL) => {
            Op::Fcntl
        }
        (X86, NR32_READLINK) | (X86_64, NR64_READLINK) => Op::Readlink,
        (X86, NR32_FTRUNCATE) | (X86_64, NR64_FTRUNCATE) | (Aarch64, NRA64_FTRUNCATE) => {
            Op::Truncate
        }
        (X86, NR32_FCHMOD) | (X86_64, NR64_FCHMOD) | (Aarch64, NRA64_FCHMOD) => Op::Fchmod,
        (X86, NR32_FCHMODAT) | (X86_64, NR64_FCHMODAT) | (Aarch64, NRA64_FCHMODAT) => Op::FchmodAt,
        (X86, NR32_FCHMODAT2) | (X86_64, NR64_FCHMODAT2) | (Aarch64, NRA64_FCHMODAT2) => {
            Op::FchmodAt2
        }
        (X86, NR32_STAT) | (X86_64, NR64_STAT) => Op::Stat,
        (X86, NR32_FSTAT) | (X86_64, NR64_FSTAT) | (Aarch64, NRA64_FSTAT) => Op::Fstat,
        (X86, NR32_LLSEEK) => Op::LongSeek,
        (X86, NR32_READV) | (X86_64, NR64_READV) | (Aarch64, NRA64_READV) => Op::Readv,
        (X86, NR32_WRITEV) | (X86_64, NR64_WRITEV) | (Aarch64, NRA64_WRITEV) => Op::Writev,
        (X86, NR32_PREAD64) | (X86_64, NR64_PREAD64) | (Aarch64, NRA64_PREAD64) => Op::Pread,
        (X86, NR32_FTRUNCATE64) => Op::Truncate64,
        (X86, NR32_STAT64) => Op::Stat64,
        (X86, NR32_FSTAT64) => Op::Fstat64,
        (X86, NR32_GETDENTS64) | (X86_64, NR64_GETDENTS64) | (Aarch64, NRA64_GETDENTS64) => {
            Op::GetDents
        }
        (X86, NR32_CHDIR) | (X86_64, NR64_CHDIR) | (Aarch64, NRA64_CHDIR) => Op::Chdir,
        (X86, NR32_GETCWD) | (X86_64, NR64_GETCWD) | (Aarch64, NRA64_GETCWD) => Op::Getcwd,
        (X86, NR32_SYMLINK) | (X86_64, NR64_SYMLINK) => Op::Symlink,
        (X86, NR32_SYMLINKAT) | (X86_64, NR64_SYMLINKAT) | (Aarch64, NRA64_SYMLINKAT) => {
            Op::SymlinkAt
        }
        (X86, NR32_LSTAT) | (X86_64, NR64_LSTAT) => Op::Lstat,
        (X86, NR32_LSTAT64) => Op::Lstat64,
        (X86, NR32_OPENAT) | (X86_64, NR64_OPENAT) | (Aarch64, NRA64_OPENAT) => Op::OpenAt,
        (X86, NR32_MKDIRAT) | (X86_64, NR64_MKDIRAT) | (Aarch64, NRA64_MKDIRAT) => Op::MkdirAt,
        (X86, NR32_NEWFSTATAT) | (X86_64, NR64_NEWFSTATAT) | (Aarch64, NRA64_NEWFSTATAT) => {
            Op::FstatAt
        }
        (X86, NR32_UNLINKAT) | (X86_64, NR64_UNLINKAT) | (Aarch64, NRA64_UNLINKAT) => Op::UnlinkAt,
        (X86, NR32_READLINKAT) | (X86_64, NR64_READLINKAT) | (Aarch64, NRA64_READLINKAT) => {
            Op::ReadlinkAt
        }
        (X86, NR32_FACCESSAT) | (X86_64, NR64_FACCESSAT) | (Aarch64, NRA64_FACCESSAT) => {
            Op::AccessAt
        }
        (X86, NR32_MEMFD_CREATE) | (X86_64, NR64_MEMFD_CREATE) | (Aarch64, NRA64_MEMFD_CREATE) => {
            Op::Memfd
        }
        (X86, NR32_EXECVEAT) | (X86_64, NR64_EXECVEAT) | (Aarch64, NRA64_EXECVEAT) => Op::ExecAt,
        (X86, NR32_STATX) | (X86_64, NR64_STATX) | (Aarch64, NRA64_STATX) => Op::Statx,
        _ => return None,
    })
}

pub(super) fn text(emu: &Emu, ptr: u64) -> Result<String, u64> {
    if ptr == 0 {
        return Err(EFAULT);
    }
    let mut bytes = Vec::new();
    for i in 0..MAX_PATH {
        let at = ptr.checked_add(i as u64).ok_or(EFAULT)?;
        let b = emu.maps.read_byte(at).ok_or(EFAULT)?;
        if b == 0 {
            return String::from_utf8(bytes).map_err(|_| EINVAL);
        }
        bytes.push(b);
    }
    Err(ENAMETOOLONG)
}

pub(super) fn put(emu: &mut Emu, address: u64, bytes: &[u8]) -> Result<u64, u64> {
    if !bytes.is_empty()
        && (!emu
            .maps
            .can_access_range(address, bytes.len(), Permission::WRITE)
            || !emu.maps.write_bytes(address, bytes))
    {
        return Err(EFAULT);
    }
    Ok(bytes.len() as u64)
}

fn validate_exec_image(arch: Arch, elf: &Elf<'_>, file_len: usize) -> Result<(), u64> {
    let compatible = match (elf.is_64, elf.header.e_machine) {
        (false, EM_386) | (true, EM_X86_64) => arch.is_x86(),
        (true, EM_AARCH64) => arch == Arch::Aarch64,
        _ => false,
    };
    if !compatible || !elf.little_endian || !matches!(elf.header.e_type, ET_EXEC | ET_DYN) {
        return Err(ENOEXEC);
    }
    let mut executable_entry = false;
    for segment in elf.program_headers.iter().filter(|p| p.p_type == PT_LOAD) {
        let end = segment
            .p_vaddr
            .checked_add(segment.p_memsz)
            .ok_or(ENOEXEC)?;
        if segment.p_filesz > segment.p_memsz
            || segment
                .p_offset
                .checked_add(segment.p_filesz)
                .is_none_or(|n| n > file_len as u64)
        {
            return Err(ENOEXEC);
        }
        executable_entry |= segment.is_executable() && (segment.p_vaddr..end).contains(&elf.entry);
    }
    if executable_entry {
        Ok(())
    } else {
        Err(ENOEXEC)
    }
}

struct ExecRequest {
    dir: i32,
    path: String,
    argv: u64,
    envp: u64,
    flags: u64,
}

impl ExecRequest {
    fn read(emu: &Emu, op: Op, args: [u64; 6]) -> Result<Self, u64> {
        let (dir, ptr, argv, envp, flags) = if matches!(op, Op::ExecAt) {
            let [dir, path, argv, envp, flags, _] = args;
            (dir as i32, path, argv, envp, u64::from(flags as u32))
        } else {
            let [path, argv, envp, ..] = args;
            (AT_FDCWD, path, argv, envp, 0)
        };
        if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
            return Err(EINVAL);
        }
        let path = text(emu, ptr)?;
        if path.is_empty() && flags & AT_EMPTY_PATH == 0 {
            return Err(ENOENT);
        }
        Ok(Self {
            dir,
            path,
            argv,
            envp,
            flags,
        })
    }
}

fn exec_args(emu: &Emu, arch: Arch, address: u64) -> Result<Vec<String>, u64> {
    const MAX_ARGS: usize = 256;
    const MAX_ARG_BYTES: usize = 128 * 1024;
    let mut args = Vec::new();
    if address == 0 {
        return Ok(args);
    }
    let width = if arch == Arch::X86 { 4 } else { 8 };
    let mut size = 0;
    for index in 0..=MAX_ARGS {
        let slot = address.checked_add(index as u64 * width).ok_or(EFAULT)?;
        let pointer = if width == 4 {
            emu.maps.read_dword(slot).map(u64::from)
        } else {
            emu.maps.read_qword(slot)
        }
        .ok_or(EFAULT)?;
        if pointer == 0 {
            return Ok(args);
        }
        let arg = text(emu, pointer)?;
        size += arg.len() + 1;
        if index == MAX_ARGS || size > MAX_ARG_BYTES {
            return Err(E2BIG);
        }
        args.push(arg);
    }
    Err(E2BIG)
}

pub(super) fn split_offset(low: u64, high: u64) -> u64 {
    ((high as u32 as u64) << 32) | (low as u32 as u64)
}

fn transfer(
    fs: &mut LinuxFiles,
    emu: &mut Emu,
    arch: Arch,
    fd: u32,
    buffers: &[(u64, u64)],
    read: bool,
    offset: Option<u64>,
) -> Result<u64, u64> {
    let flags = fs.open.get(&fd).ok_or(EBADF)?.flags & O_ACCMODE;
    if (read && flags == O_WRONLY as u32) || (!read && flags == 0) {
        return Err(EBADF);
    }
    let mut total = 0u64;
    for &(address, size) in buffers {
        let mut done = 0;
        let available = size.min(MAX_STORAGE as u64 - total);
        while done < available {
            let count = (available - done).min(MAX_IO as u64) as usize;
            let result = (|| {
                let addr = address.checked_add(done).ok_or(EFAULT)?;
                if read {
                    let pos = match offset {
                        Some(offset) => offset.checked_add(total).ok_or(EOVERFLOW)?,
                        None => fs.open.get(&fd).ok_or(EBADF)?.offset,
                    };
                    if fs.node(fd)?.name == "/dev/urandom" {
                        if offset.is_some() {
                            return Err(ESPIPE);
                        }
                        return emu
                            .fill_random(addr, count as u64)
                            .then_some(count as u64)
                            .ok_or(EFAULT);
                    }
                    let bytes = fs.read_at(fd, pos, count)?;
                    let n = put(emu, addr, bytes)?;
                    if offset.is_none() {
                        fs.open.get_mut(&fd).ok_or(EBADF)?.offset = pos + n;
                    }
                    Ok(n)
                } else {
                    let bytes = io::read_bytes(emu, arch, addr, count)?;
                    match fs.node(fd)?.name.as_str() {
                        "/dev/null" => Ok(bytes.len() as u64),
                        stream @ ("stdout" | "stderr") => {
                            let bytes = bytes.into_owned();
                            let output = if stream == "stdout" { 1 } else { 2 };
                            io::emit(emu, output, &bytes);
                            Ok(bytes.len() as u64)
                        }
                        _ => fs.write(fd, &bytes),
                    }
                }
            })();
            match result {
                Ok(n) => {
                    total += n;
                    done += n;
                    if n < count as u64 {
                        return Ok(total);
                    }
                }
                Err(_) if total > 0 => return Ok(total),
                Err(error) => return Err(error),
            }
        }
        if available < size {
            break;
        }
    }
    Ok(total)
}

pub(super) fn dirent(record: &mut Vec<u8>, inode: u64, cookie: u64, kind: u8, name: &[u8]) {
    const RECORD_ALIGNMENT: usize = 8;
    record.clear();
    record.extend_from_slice(&inode.to_le_bytes());
    record.extend_from_slice(&cookie.to_le_bytes());
    let length_offset = record.len();
    record.extend_from_slice(&0u16.to_le_bytes());
    record.push(kind);
    record.extend_from_slice(name);
    let len = (record.len() + 1).next_multiple_of(RECORD_ALIGNMENT);
    record.resize(len, 0);
    record[length_offset..length_offset + size_of::<u16>()]
        .copy_from_slice(&(len as u16).to_le_bytes());
}

fn getdents64(
    fs: &mut LinuxFiles,
    emu: &mut Emu,
    fd: u32,
    address: u64,
    count: u32,
) -> Result<u64, u64> {
    const S_DT_SHIFT: u32 = 12;

    let file = *fs.open.get(&fd).ok_or(EBADF)?;
    let directory = fs.node(fd)?;
    if !directory.directory() {
        return Err(ENOTDIR);
    }
    if fs.paths.get(&directory.name) != Some(&file.inode) {
        return Err(ENOENT);
    }
    let parent = directory
        .name
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let parent_inode = fs.lookup_raw(if parent.is_empty() { "/" } else { parent })?;
    let dir = directory.name.trim_end_matches('/');
    let dots = [
        (0, file.inode, S_IFDIR, "."),
        (1, parent_inode, S_IFDIR, ".."),
    ];
    // Inode numbers are monotonic. Removing an entry between reads must not
    // shift the cookies for the entries that follow it.
    let children = fs
        .nodes
        .range(file.offset.saturating_sub(2)..)
        .filter_map(|(&inode, node)| {
            let (parent, name) = node.name.rsplit_once('/')?;
            (parent == dir && !name.is_empty() && fs.paths.get(&node.name) == Some(&inode))
                .then_some((inode + 2, inode, node.mode, name))
        });
    let mut written = 0;
    let mut cursor = file.offset;
    let mut record = Vec::new();
    for (cookie, inode, mode, name) in dots
        .into_iter()
        .chain(children)
        .filter(|entry| entry.0 >= file.offset)
    {
        let kind = ((mode & S_IFMT) >> S_DT_SHIFT) as u8;
        dirent(&mut record, inode, cookie + 1, kind, name.as_bytes());
        let length = record.len();
        if length as u64 > count as u64 - written {
            if written == 0 {
                return Err(EINVAL);
            }
            break;
        }
        let copied = address
            .checked_add(written)
            .ok_or(EFAULT)
            .and_then(|at| put(emu, at, &record));
        if let Err(errno) = copied {
            if written == 0 {
                return Err(errno);
            }
            break;
        }
        written += length as u64;
        cursor = cookie + 1;
    }
    fs.open.get_mut(&fd).ok_or(EBADF)?.offset = cursor;
    Ok(written)
}

fn handle(
    op: Op,
    fs: &mut LinuxFiles,
    emu: &mut Emu,
    arch: Arch,
    args: [u64; 6],
) -> Result<u64, u64> {
    let [a, b, c, d, e, _] = args;
    let fd = a as u32;
    match op {
        Op::Getcwd => {
            let mut bytes = fs.cwd.as_bytes().to_vec();
            bytes.push(0);
            if b < bytes.len() as u64 {
                return Err(ERANGE);
            }
            put(emu, a, &bytes)
        }
        Op::Chdir => {
            let path = fs.path(AT_FDCWD, &text(emu, a)?)?;
            let inode = fs.lookup(&path)?;
            if !fs.nodes.get(&inode).is_some_and(Node::directory) {
                return Err(ENOTDIR);
            }
            fs.cwd = path;
            Ok(0)
        }
        Op::Symlink | Op::SymlinkAt => {
            let (dir, link) = if matches!(op, Op::SymlinkAt) {
                (b as i32, c)
            } else {
                (AT_FDCWD, b)
            };
            let link = fs.path(dir, &text(emu, link)?)?;
            let target = text(emu, a)?;
            if target.is_empty() {
                return Err(ENOENT);
            }
            if target.len() > MAX_STORAGE - fs.allocated {
                return Err(ENOSPC);
            }
            let id = fs.create(link, S_IFLNK | 0o777, true)?;
            let node = fs.nodes.get_mut(&id).ok_or(ENOENT)?;
            fs.allocated += target.len();
            node.bytes = target.into_bytes();
            Ok(0)
        }
        Op::Open | Op::OpenAt | Op::Creat => {
            let (dir, path, flags, mode) = if matches!(op, Op::Creat) {
                (AT_FDCWD, a, (O_CREAT | O_TRUNC) as u64 | O_WRONLY, b)
            } else if matches!(op, Op::Open) {
                (AT_FDCWD, a, b, c)
            } else {
                (a as i32, b, c, d)
            };
            let path = fs.path(dir, &text(emu, path)?)?;
            log_red!(emu, "guest open path={path:?} flags={flags:#x}");
            if path == "/proc/self/maps" {
                return fs.proc_snapshot(path, proc_maps(emu, fs), flags as u32);
            }
            fs.open_path(arch, path, flags as u32, mode as u32)
        }
        Op::Read | Op::Pread | Op::Write => {
            let offset = if matches!(op, Op::Pread) {
                Some(if arch == Arch::X86 {
                    split_offset(d, e)
                } else {
                    d
                })
            } else {
                None
            };
            if offset.is_some_and(|o| o > i64::MAX as u64) {
                return Err(EINVAL);
            }
            transfer(
                fs,
                emu,
                arch,
                fd,
                &[(b, c)],
                !matches!(op, Op::Write),
                offset,
            )
        }
        Op::Readv | Op::Writev => {
            let buffers = io::read_iovecs(emu, arch, b, c)?;
            transfer(fs, emu, arch, fd, &buffers, matches!(op, Op::Readv), None)
        }
        Op::Dup | Op::Dup2 | Op::Dup3 => {
            let (new_fd, replaced) = duplicate(&mut fs.open, op, fd, b as u32, c)?;
            if let Some(inode) = replaced {
                fs.release(inode);
            }
            Ok(new_fd as u64)
        }
        Op::Close => fs.close(fd),
        Op::Seek => fs.seek(
            fd,
            if arch == Arch::X86 {
                b as i32 as i64
            } else {
                b as i64
            },
            c,
        ),
        Op::LongSeek => {
            if !emu.maps.can_access_range(d, 8, Permission::WRITE) {
                return Err(EFAULT);
            }
            let value = fs.seek(fd, split_offset(c, b) as i64, e)?;
            put(emu, d, &value.to_le_bytes())?;
            Ok(0)
        }
        Op::Memfd => fs.create_memfd(text(emu, a)?, b as u32),
        Op::Truncate | Op::Truncate64 => {
            let size = if matches!(op, Op::Truncate64) {
                split_offset(b, c)
            } else {
                b
            };
            if size > i64::MAX as u64 {
                return Err(EINVAL);
            }
            fs.truncate(fd, size)
        }
        Op::Mkdir | Op::MkdirAt => {
            let (dir, path, mode) = if matches!(op, Op::Mkdir) {
                (AT_FDCWD, a, b)
            } else {
                (a as i32, b, c)
            };
            let path = fs.path(dir, &text(emu, path)?)?;
            fs.create(path, S_IFDIR | (mode as u32 & 0o777), true)?;
            Ok(0)
        }
        Op::Unlink | Op::UnlinkAt | Op::Rmdir => {
            let (dir, path, flags) = if matches!(op, Op::UnlinkAt) {
                (a as i32, b, c)
            } else {
                (AT_FDCWD, a, 0)
            };
            if flags & !AT_REMOVEDIR != 0 {
                return Err(EINVAL);
            }
            let path = text(emu, path)?;
            log_red!(
                emu,
                "linux guest {op:?} pid={} dirfd={dir} path={path:?}",
                fs.pid
            );
            fs.unlink(&fs.path(dir, &path)?, flags != 0 || matches!(op, Op::Rmdir))
        }
        Op::Readlink | Op::ReadlinkAt => {
            let (dir, path, buf, size) = if matches!(op, Op::Readlink) {
                (AT_FDCWD, a, b, c)
            } else {
                (a as i32, b, c, d)
            };
            let path = fs.path(dir, &text(emu, path)?)?;
            let target = fs.target(&path)?;
            let bytes = target.as_bytes();
            if size == 0 {
                return Err(EINVAL);
            }
            put(emu, buf, &bytes[..bytes.len().min(size as usize)])
        }
        Op::Fstat | Op::Fstat64 => {
            let f = fs.open.get(&fd).ok_or(EBADF)?;
            Metadata::node(f.inode, fs.node(fd)?).write(emu, arch, b, matches!(op, Op::Fstat64))
        }
        Op::Stat | Op::Stat64 | Op::Lstat | Op::Lstat64 | Op::FstatAt | Op::Statx => {
            let (dir, path, buf, flags) = if matches!(op, Op::Statx) {
                (a as i32, b, e, c)
            } else if matches!(op, Op::FstatAt) {
                (a as i32, b, c, d)
            } else {
                (AT_FDCWD, a, b, 0)
            };
            let path = text(emu, path)?;
            let inode = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
                fs.open.get(&fd).ok_or(EBADF)?.inode
            } else {
                let path = fs.path(dir, &path)?;
                if matches!(op, Op::Lstat | Op::Lstat64) || flags & AT_SYMLINK_NOFOLLOW != 0 {
                    fs.lookup_raw(&path)?
                } else {
                    fs.lookup(&path)?
                }
            };
            let info = Metadata::node(inode, fs.nodes.get(&inode).ok_or(ENOENT)?);
            if matches!(op, Op::Statx) {
                info.write_statx(emu, buf)
            } else {
                info.write(emu, arch, buf, !matches!(op, Op::Stat | Op::Lstat))
            }
        }
        Op::Chmod | Op::Fchmod | Op::FchmodAt | Op::FchmodAt2 => {
            let (inode, mode) = match op {
                Op::Fchmod => (fs.open.get(&fd).ok_or(EBADF)?.inode, b),
                Op::Chmod => (fs.lookup(&fs.path(AT_FDCWD, &text(emu, a)?)?)?, b),
                _ => {
                    let flags = if matches!(op, Op::FchmodAt2) { d } else { 0 };
                    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
                        return Err(EINVAL);
                    }
                    let name = text(emu, b)?;
                    let inode = if name.is_empty() && flags & AT_EMPTY_PATH != 0 {
                        fs.open.get(&fd).ok_or(EBADF)?.inode
                    } else {
                        let path = fs.path(a as i32, &name)?;
                        if flags & AT_SYMLINK_NOFOLLOW == 0 {
                            fs.lookup(&path)?
                        } else {
                            fs.lookup_raw(&path)?
                        }
                    };
                    (inode, c)
                }
            };
            let node = fs.nodes.get_mut(&inode).ok_or(ENOENT)?;
            if node.mode & S_IFMT == S_IFLNK {
                return Err(EOPNOTSUPP);
            }
            if !node.output {
                return Err(EROFS);
            }
            const MODE_BITS: u32 = 0o7777;
            node.mode = (node.mode & !MODE_BITS) | (mode as u32 & MODE_BITS);
            Ok(0)
        }
        Op::Access | Op::AccessAt => {
            let (dir, path, mode) = if matches!(op, Op::Access) {
                (AT_FDCWD, a, b)
            } else {
                (a as i32, b, c)
            };
            let path = text(emu, path)?;
            log_red!(
                emu,
                "linux guest {op:?} pid={} dirfd={dir} path={path:?} mode={mode:#o}",
                fs.pid
            );
            let inode = fs.lookup(&fs.path(dir, &path)?)?;
            let n = fs.nodes.get(&inode).ok_or(ENOENT)?;
            if mode & !7 != 0 {
                return Err(EINVAL);
            }
            if (n.mode >> 6) & mode as u32 != mode as u32 {
                return Err(EACCES);
            }
            Ok(0)
        }
        Op::Fcntl => fs.open.fcntl(fd, b as u32, c),
        Op::Exec | Op::ExecAt => {
            let ExecRequest {
                dir,
                path,
                argv,
                envp,
                flags,
            } = ExecRequest::read(emu, op, args)?;
            log_red!(
                emu,
                "linux guest {op:?} pid={} dirfd={dir} path={path:?} flags={flags:#x}",
                fs.pid
            );
            let inode = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
                fs.open.get(&fd).ok_or(EBADF)?.inode
            } else {
                let path = fs.path(dir, &path)?;
                if flags & AT_SYMLINK_NOFOLLOW != 0 && fs.target(&path).is_ok() {
                    return Err(ELOOP);
                }
                fs.lookup(&path)?
            };
            let node = fs.nodes.get(&inode).ok_or(ENOENT)?;
            if node.mode & S_IFMT != S_IFREG || node.mode & 0o111 == 0 {
                return Err(EACCES);
            }
            let argv = exec_args(emu, arch, argv)?;
            let envp = exec_args(emu, arch, envp)?;
            let elf = Elf::parse(&node.bytes).map_err(|_| ENOEXEC)?;
            validate_exec_image(arch, &elf, node.bytes.len())?;
            let filename = if !matches!(op, Op::ExecAt) || dir == AT_FDCWD || path.starts_with('/')
            {
                path
            } else if path.is_empty() {
                format!("/dev/fd/{dir}")
            } else {
                format!("/dev/fd/{dir}/{path}")
            };
            fs.pending_exec = Some(PendingExec {
                inode,
                filename,
                argv,
                envp,
            });
            Ok(0)
        }
        Op::GetDents => getdents64(fs, emu, fd, b, c as u32),
    }
}

fn duplicate(
    table: &mut FileTable,
    op: Op,
    source: u32,
    target: u32,
    flags: u64,
) -> Result<(u32, Option<u64>), u64> {
    let dup3 = matches!(op, Op::Dup3);
    if dup3 && (source == target || flags & !(O_CLOEXEC as u64) != 0) {
        return Err(EINVAL);
    }
    table.duplicate(
        source,
        (!matches!(op, Op::Dup)).then_some(target),
        dup3 && flags != 0,
    )
}

fn exec_without_image(
    emu: &mut Emu,
    call: LinuxSyscall,
    op: Op,
    args: [u64; 6],
) -> Result<(), u64> {
    let request = ExecRequest::read(emu, op, args)?;
    let argv = exec_args(emu, call.arch, request.argv)?;
    exec_args(emu, call.arch, request.envp)?;
    let name = if matches!(op, Op::ExecAt) {
        "execveat"
    } else {
        "execve"
    };
    log_red!(
        emu,
        "linux {name} dirfd={} path={:?} argc={}",
        request.dir,
        request.path,
        argv.len()
    );

    // Without a replacement image, only a successful exec ends the current guest path.
    if thread::vfork_parent(emu).is_some() {
        thread::retire_current_thread(emu, 0);
    } else {
        call.set_return(emu, 0);
        emu.stop();
    }
    Ok(())
}

fn fallback(emu: &mut Emu, call: LinuxSyscall, op: Op, args: [u64; 6]) -> bool {
    let [a, b, ..] = args;
    if emu.uses_linux_host_files()
        && let Some(result) = host::handle(emu, call, op, args)
    {
        call.set_return(emu, result);
        return true;
    }
    match op {
        Op::Read => io::read(emu, call),
        Op::Write => io::write(emu, call),
        Op::Readv => io::readv(emu, call),
        Op::Writev => io::writev(emu, call),
        Op::Seek => io::lseek(emu, call),
        Op::Close => io::close(emu, call),
        Op::Fcntl => io::fcntl(emu, call),
        Op::Open
        | Op::OpenAt
        | Op::Stat
        | Op::Stat64
        | Op::Lstat
        | Op::Lstat64
        | Op::FstatAt
        | Op::Statx
        | Op::Access
        | Op::AccessAt
        | Op::Readlink
        | Op::ReadlinkAt => {
            let path = if matches!(
                op,
                Op::OpenAt | Op::FstatAt | Op::Statx | Op::AccessAt | Op::ReadlinkAt
            ) {
                b
            } else {
                a
            };
            call.set_return(emu, text(emu, path).err().unwrap_or(ENOENT));
        }
        Op::Pread | Op::GetDents => {
            let errno = match emu.linux_fds().resource(a as u32) {
                None | Some(Resource::Host { .. }) => EBADF,
                Some(_) if matches!(op, Op::Pread) => ESPIPE,
                Some(_) => ENOTDIR,
            };
            call.set_return(emu, errno);
        }
        Op::Exec | Op::ExecAt => {
            if let Err(errno) = exec_without_image(emu, call, op, args) {
                call.set_return(emu, errno);
            }
        }
        _ => return false,
    }
    true
}

pub(crate) fn dispatch(emu: &mut Emu, call: LinuxSyscall, nr: u64) -> bool {
    let Some(op) = operation(call.arch, nr) else {
        return false;
    };
    let mut args = call.args(emu);
    // An empty fstatat path addresses the descriptor, including pipes and sockets.
    let op = if matches!(op, Op::FstatAt)
        && args[3] & AT_EMPTY_PATH != 0
        && args[0] as i32 != AT_FDCWD
        && (args[1] == 0 || emu.maps.read_byte(args[1]) == Some(0))
    {
        args[1] = args[2];
        if call.arch == Arch::X86 {
            Op::Fstat64
        } else {
            Op::Fstat
        }
    } else {
        op
    };
    let Some(result) = emulate(emu, call.arch, op, args) else {
        return fallback(emu, call, op, args);
    };
    if result == 0 && matches!(op, Op::Exec | Op::ExecAt) {
        if let Err(errno) = process::exec_image(emu) {
            if let Some(files) = &mut emu.linux_files {
                files.pending_exec = None;
            }
            call.set_return(emu, errno);
        }
    } else {
        call.set_return(emu, result);
    }
    true
}

pub(crate) fn open(emu: &mut Emu, path: u64, flags: u32, mode: u32) -> Option<u64> {
    emulate(
        emu,
        emu.cfg.arch,
        Op::Open,
        [path, flags as u64, mode as u64, 0, 0, 0],
    )
}

pub(crate) fn read(emu: &mut Emu, fd: u32, address: u64, size: u64) -> Option<u64> {
    emulate(
        emu,
        emu.cfg.arch,
        Op::Read,
        [fd as u64, address, size, 0, 0, 0],
    )
}

pub(crate) fn write(emu: &mut Emu, fd: u32, address: u64, size: u64) -> Option<u64> {
    emulate(
        emu,
        emu.cfg.arch,
        Op::Write,
        [fd as u64, address, size, 0, 0, 0],
    )
}

pub(crate) fn close(emu: &mut Emu, fd: u32) -> Option<u64> {
    emulate(emu, emu.cfg.arch, Op::Close, [fd as u64, 0, 0, 0, 0, 0])
}

fn emulate(emu: &mut Emu, arch: Arch, op: Op, args: [u64; 6]) -> Option<u64> {
    let fd = args[0] as u32;
    if matches!(op, Op::Fstat | Op::Fstat64) {
        let mode = match emu.linux_fds().resource(fd) {
            None => return Some(EBADF),
            Some(Resource::Node(_)) => None,
            // The host adapter reads metadata only when enabled.
            Some(Resource::Host { .. }) if emu.uses_linux_host_files() => {
                return None;
            }
            Some(Resource::Host { .. }) => return Some(EBADF),
            Some(Resource::Stream(_)) => Some(S_IFCHR),
            Some(Resource::PipeReader { .. } | Resource::PipeWriter { .. }) => Some(S_IFIFO),
            Some(Resource::Socket { .. }) => Some(S_IFSOCK),
            Some(Resource::Event { .. } | Resource::Epoll) => Some(0),
        };
        if let Some(mode) = mode {
            let Some(inode) = emu.linux_fds().description_id(fd) else {
                return Some(EBADF);
            };
            return Some(
                Metadata::descriptor(inode, mode, 0)
                    .write(emu, arch, args[1], matches!(op, Op::Fstat64))
                    .unwrap_or_else(|errno| errno),
            );
        }
    }
    if emu.linux_files.is_none() {
        return match op {
            Op::Dup | Op::Dup2 | Op::Dup3 => Some(
                duplicate(emu.linux_fds_mut(), op, fd, args[1] as u32, args[2])
                    .map_or_else(|e| e, |(fd, _)| fd as u64),
            ),
            _ => None,
        };
    }
    if let Some(resource) = emu.linux_fds().resource(fd)
        && !matches!(resource, Resource::Node(_))
    {
        match op {
            Op::GetDents => return Some(ENOTDIR),
            Op::Seek | Op::LongSeek => return Some(ESPIPE),
            Op::Read | Op::Write | Op::Readv | Op::Writev => return None,
            _ => {}
        }
    }
    let mut fs = emu.linux_files.take()?;
    fs.pid = emu.processes.pid;
    fs.sync_mappings(&emu.maps);
    let result = handle(op, &mut fs, emu, arch, args).unwrap_or_else(|errno| errno);
    fs.sync_mappings(&emu.maps);
    emu.linux_files = Some(fs);

    log_red!(emu, "linux guest files {op:?} => {}", result as i64);
    Some(result)
}
