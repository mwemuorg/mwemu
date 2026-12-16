use std::fs;
use std::path::Path;

use super::linux_syscall::*;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::{errors::*, io::*};
use crate::tests::helpers;

const AT_EMPTY_PATH: u64 = 0x1000;
const CREATE_RDWR: u64 = 0o102;

#[test]
fn getdents64_resumes_after_unlink_and_shares_the_cursor_with_dup() {
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;
    const DT_LNK: u8 = 10;
    const SHORT_RECORD: u64 = 24;

    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        let fs = emu.linux_files.as_mut().unwrap();
        fs.mount_executable("/tmp/sub/nested", b"\x7fELF").unwrap();
        emu.maps.write_string(DATA, "/tmp/file");
        let regular = invoke(
            &mut emu,
            Operation::OpenAt,
            [AT_FDCWD, DATA, CREATE_RDWR, 0o600],
        );
        assert!(regular >= 3);
        assert_eq!(
            invoke(
                &mut emu,
                Operation::GetDents64,
                [regular as u64, IOVEC, 256]
            ),
            ENOTDIR as i64
        );
        emu.maps.write_string(DATA, "sub");
        emu.maps.write_string(DATA + 64, "/tmp/link");
        assert_eq!(
            invoke(&mut emu, Operation::SymlinkAt, [DATA, AT_FDCWD, DATA + 64]),
            0
        );
        emu.maps.write_string(DATA, "/tmp");
        let dir = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]) as u64;
        let dup = invoke(&mut emu, Operation::DupTo, [dir, 77, 0]) as u64;
        assert_eq!(dup, 77);
        let scan =
            |emu: &mut Emu, fd, addr, bytes| invoke(emu, Operation::GetDents64, [fd, addr, bytes]);
        assert_eq!(scan(&mut emu, dir, IOVEC, 1), EINVAL as i64);
        assert_eq!(scan(&mut emu, dir, 0, SHORT_RECORD), EFAULT as i64);
        let mut last = 0;
        for (name, kind) in [
            (".", DT_DIR),
            ("..", DT_DIR),
            ("sub", DT_DIR),
            ("file", DT_REG),
            ("link", DT_LNK),
        ] {
            assert_eq!(
                scan(&mut emu, dup, IOVEC, SHORT_RECORD),
                SHORT_RECORD as i64
            );
            assert_ne!(emu.maps.read_qword(IOVEC), Some(0));
            let cookie = emu.maps.read_qword(IOVEC + 8).unwrap();
            assert!(cookie > last);
            assert_eq!(
                invoke(&mut emu, Operation::Seek, [dir, 0, 1]),
                cookie as i64
            );
            assert_eq!(emu.maps.read_word(IOVEC + 16), Some(SHORT_RECORD as u16));
            assert_eq!(emu.maps.read_byte(IOVEC + 18), Some(kind));
            assert_eq!(emu.maps.read_string(IOVEC + 19), name);
            if name == "file" {
                emu.maps.write_string(DATA, name);
                assert_eq!(invoke(&mut emu, Operation::UnlinkAt, [dir, DATA, 0]), 0);
            }
            last = cookie;
        }
        assert_eq!(scan(&mut emu, dir, IOVEC, 256), 0);
        assert_eq!(
            invoke(&mut emu, Operation::Seek, [dup, 0, 2]),
            EINVAL as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Seek, [dir, 0, 1]), last as i64);
        assert_eq!(invoke(&mut emu, Operation::Seek, [dup, 0, 0]), 0);
        assert_eq!(
            scan(&mut emu, dir, IOVEC + 4096 - SHORT_RECORD, 256),
            SHORT_RECORD as i64
        );
        assert_eq!(scan(&mut emu, dir, IOVEC, 256), 3 * SHORT_RECORD as i64);
        assert_eq!(emu.maps.read_string(IOVEC + 19), "..");
    }
}

#[test]
fn proc_self_auxv_preserves_the_initial_stack_across_word_sizes() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.set_sp(IOVEC + 0x1000);
        emu.write_linux_stack_layout(0x401123, 0x400040, 32, 4);
        let word_size = if arch.is_64bits() { 8 } else { 4 };
        // argc=1, argv[0], argv terminator, envp terminator, then the auxiliary vector.
        let address = emu.sp() + 4 * word_size;
        let mut expected = Vec::new();
        for index in 0..64 {
            let pair = emu
                .maps
                .read_bytes(address + 2 * word_size * index, 2 * word_size as usize);
            expected.extend_from_slice(&pair);
            if pair.iter().all(|&byte| byte == 0) {
                break;
            }
        }
        const AT_BASE: u64 = 7;
        let word = word_size as usize;
        let mut entries = expected
            .chunks_exact(2 * word)
            .filter(|pair| pair[..word] == AT_BASE.to_le_bytes()[..word]);
        let base = entries.next().expect("initial stack must contain AT_BASE");
        assert_eq!(&base[word..], &0u64.to_le_bytes()[..word]);
        assert!(entries.next().is_none());
        assert!(emu.maps.write_bytes(address, &vec![0; expected.len()]));
        emu.maps.write_string(DATA, "/proc/self/auxv");
        let fd = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]);
        assert!(fd >= 0, "{arch:?} open: {fd}");
        assert_eq!(
            invoke(&mut emu, Operation::Read, [fd as u64, DATA, 1024]),
            expected.len() as i64
        );
        assert_eq!(&*emu.maps.read_bytes(DATA, expected.len()), expected);
    }
}

#[test]
fn guest_files_preserve_offsets_stdin_and_memfd_contents_on_all_linux_abis() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(b"mapped input".to_vec(), b"line".to_vec());
        assert_eq!(invoke(&mut emu, Operation::Read, [0, DATA, 2]), 2);
        assert_eq!(emu.maps.read_word(DATA), Some(u16::from_le_bytes(*b"li")));
        assert_eq!(invoke(&mut emu, Operation::Read, [0, DATA, 8]), 2);
        assert_eq!(invoke(&mut emu, Operation::Read, [0, DATA, 8]), 0);
        for (path, prefix) in [
            ("/proc/self/exe", &b"mapped"[..]),
            ("/proc/self/maps", b"00080000"),
        ] {
            emu.maps.write_string(DATA, path);
            let fd = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]);
            assert!(fd >= 3);
            let fd = fd as u64;
            let n = invoke(&mut emu, Operation::Read, [fd, IOVEC, 64]);
            assert!(n >= prefix.len() as i64);
            if path == "/proc/self/exe" {
                assert_eq!(emu.maps.read_buffer(IOVEC, prefix.len()), prefix);
            } else {
                let content = emu.maps.read_buffer(IOVEC, n as usize);
                assert!(content.contains(&b'-'));
            }
            assert_eq!(invoke(&mut emu, Operation::Close, [fd, 0, 0]), 0);
        }
        emu.maps.write_string(DATA, "fixture");
        let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]);
        assert!(fd >= 3);
        let fd = fd as u64;
        assert_eq!(invoke(&mut emu, Operation::Write, [fd, DATA, 7]), 7);
        assert_eq!(invoke(&mut emu, Operation::Seek, [fd, 0, 0]), 0);
        assert_eq!(invoke(&mut emu, Operation::Read, [fd, IOVEC, 9]), 7);
        assert_eq!(emu.maps.read_buffer(IOVEC, 7), b"fixture");
        emu.maps.write_string(DATA, "/etc/passwd");
        assert_eq!(
            invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]),
            ENOENT as i64
        );
    }
}

#[test]
fn guest_proc_fd_follows_the_open_inode_after_unlink() {
    const PATH: &str = "/tmp/guest-image";
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.maps.write_string(DATA, PATH);
        let fd = invoke(
            &mut emu,
            Operation::OpenAt,
            [AT_FDCWD, DATA, CREATE_RDWR, 0o700],
        );
        assert!(fd >= 3);
        emu.maps.write_bytes(IOVEC, b"old");
        assert_eq!(invoke(&mut emu, Operation::Write, [fd as u64, IOVEC, 3]), 3);
        assert_eq!(
            invoke(&mut emu, Operation::UnlinkAt, [AT_FDCWD, DATA, 0]),
            0
        );
        assert_eq!(
            invoke(&mut emu, Operation::AccessAt, [AT_FDCWD, DATA, 0]),
            ENOENT as i64
        );
        let replacement = invoke(
            &mut emu,
            Operation::OpenAt,
            [AT_FDCWD, DATA, CREATE_RDWR, 0o600],
        );
        assert!(replacement >= 3, "open replacement: {replacement}");
        assert_ne!(replacement, fd);

        let pid = emu.processes.pid;
        for process in ["self".to_owned(), pid.to_string()] {
            emu.maps
                .write_string(DATA, &format!("/proc/{process}/fd/{fd}"));
            assert_eq!(
                invoke(&mut emu, Operation::AccessAt, [AT_FDCWD, DATA, 1]),
                0
            );
            let path = format!("{PATH} (deleted)");
            assert_eq!(
                invoke(
                    &mut emu,
                    Operation::ReadlinkAt,
                    [AT_FDCWD, DATA, IOVEC, 128]
                ),
                path.len() as i64
            );
            assert_eq!(emu.maps.read_buffer(IOVEC, path.len()), path.as_bytes());
            let reopened = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]);
            assert!(
                reopened >= 3,
                "{arch:?} reopening /proc/{process}/fd/{fd}: {reopened}"
            );
            assert_ne!(reopened, replacement);
            assert_ne!(reopened, fd);
            assert_eq!(
                invoke(&mut emu, Operation::Read, [reopened as u64, IOVEC, 3]),
                3
            );
            assert_eq!(emu.maps.read_buffer(IOVEC, 3), b"old");
            assert_eq!(
                invoke(&mut emu, Operation::Close, [reopened as u64, 0, 0]),
                0
            );
        }
        emu.maps
            .write_string(DATA, &format!("/proc/{}/fd/{fd}", pid + 1));
        assert_eq!(
            invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]),
            ENOENT as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [fd as u64, 0, 0]), 0);
        emu.maps.write_string(DATA, &format!("/proc/{pid}/fd/{fd}"));
        assert_eq!(
            invoke(&mut emu, Operation::AccessAt, [AT_FDCWD, DATA, 0]),
            ENOENT as i64
        );
    }
}

#[test]
fn child_redirection_shares_open_offsets_without_replacing_parent_descriptors() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        let files = emu.linux_files.as_mut().unwrap();
        files
            .mount_executable("/bin/example", b"\x7fELFtest")
            .unwrap();
        assert_eq!(
            files.mount_executable("/bin/example", b"\x7fELFtest"),
            Err(crate::syscall::linux::constants::errors::EEXIST)
        );
        emu.maps.write_bytes(DATA, b"result\0");
        let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]) as u64;
        emu.maps.write_bytes(IOVEC, b"parent");
        emu.save_linux_auxv(IOVEC, 6);
        let saved = emu.linux_files.as_mut().unwrap().begin_child();
        emu.maps.write_bytes(IOVEC, b"child");
        emu.save_linux_auxv(IOVEC, 5);
        assert_eq!(invoke(&mut emu, Operation::DupTo, [fd, 1, 0]), 1);
        assert_eq!(invoke(&mut emu, Operation::Close, [fd, 0, 0]), 0);
        assert_eq!(invoke(&mut emu, Operation::Write, [1, DATA, 6]), 6);
        assert!(emu.emulated_stdout.is_empty());
        emu.maps.write_bytes(IOVEC, b"/dev/stdout\0");
        let alias = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, IOVEC, 0]) as u64;
        assert_eq!(invoke(&mut emu, Operation::Read, [alias, IOVEC, 6]), 6);
        assert_eq!(emu.maps.read_buffer(IOVEC, 6), b"result");
        emu.linux_files.as_mut().unwrap().restore_parent(saved);
        assert_eq!(invoke(&mut emu, Operation::Seek, [fd, 0, 1]), 6);
        assert_eq!(
            emu.linux_files.as_ref().unwrap().read_at(fd as u32, 0, 6),
            Ok(&b"result"[..])
        );
        assert_eq!(invoke(&mut emu, Operation::Write, [1, DATA, 6]), 6);
        assert_eq!(emu.emulated_stdout, b"result");
        emu.maps.write_bytes(DATA, b"/proc/self/auxv\0");
        let auxv = invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]) as u64;
        assert_eq!(
            emu.linux_files.as_ref().unwrap().read_at(auxv as u32, 0, 6),
            Ok(&b"parent"[..])
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [1, 0, 0]), 0);
        assert_eq!(
            invoke(&mut emu, Operation::Write, [1, DATA, 6]),
            EBADF as i64
        );
    }
}

#[test]
fn guest_file_write_larger_than_one_chunk_preserves_the_tail() {
    const ADDRESS: u64 = 0x200000;
    const LENGTH: u64 = 1024 * 1024 + 9;
    let mut emu = environment(Arch::X86_64);
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps
        .create_map("large write", ADDRESS, LENGTH, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_bytes(ADDRESS + LENGTH - 4, b"tail");
    emu.maps.write_bytes(DATA, b"test\0");
    let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]) as u64;
    assert_eq!(
        invoke(&mut emu, Operation::Write, [fd, ADDRESS, LENGTH]),
        LENGTH as i64
    );
    assert_eq!(
        emu.linux_files
            .as_ref()
            .unwrap()
            .read_at(fd as u32, LENGTH - 4, 4),
        Ok(&b"tail"[..])
    );
}

#[test]
fn last_close_retains_anonymous_elf_only_for_the_observer() {
    let mut emu = environment(Arch::X86_64);
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps.write_bytes(DATA, b"guest\0");
    let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]) as u64;
    let payload = b"\x7fELFguest";
    let len = payload.len() as u64;
    emu.maps.write_bytes(DATA, payload);
    assert_eq!(
        invoke(&mut emu, Operation::Write, [fd, DATA, len]),
        len as i64
    );
    assert_eq!(invoke(&mut emu, Operation::Close, [fd, 0, 0]), 0);
    let files = emu.linux_files.as_ref().unwrap();
    assert_eq!(files.read_at(fd as u32, 0, payload.len()), Err(EBADF));
    assert!(files.produced_files().any(|(_, data)| data == payload));
}

#[test]
fn opt_in_host_files_and_directories_keep_offsets_per_open_description() {
    fn open(guest: &mut Emu, path: &Path) -> u64 {
        guest.maps.write_string(DATA, path.to_str().unwrap());
        let fd = invoke(guest, Operation::OpenAt, [AT_FDCWD, DATA, 0]);
        assert!(fd >= 3);
        fd as u64
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    fs::write(&path, b"abc").unwrap();
    for (arch, readv, pread) in [
        (Arch::X86, NR32_READV, NR32_PREAD64),
        (Arch::X86_64, NR64_READV, NR64_PREAD64),
        (Arch::Aarch64, NRA64_READV, NRA64_PREAD64),
    ] {
        let mut first = environment(arch);
        let mut second = environment(arch);
        first.set_linux_host_files(true);
        second.set_linux_host_files(true);
        let fd = open(&mut first, &path);
        assert_eq!(open(&mut second, &path), fd);
        let alias = invoke(&mut first, Operation::Dup, [fd, 0, 0]) as u64;
        assert_eq!(invoke(&mut first, Operation::Read, [fd, DATA, 1]), 1);
        assert_eq!(invoke(&mut first, Operation::Read, [alias, DATA, 1]), 1);
        assert_eq!(first.maps.read_byte(DATA), Some(b'b'));
        assert_eq!(invoke(&mut second, Operation::Read, [fd, DATA, 1]), 1);
        assert_eq!(second.maps.read_byte(DATA), Some(b'a'));

        assert_eq!(syscall(&mut first, pread, [fd, DATA, 1, 0, 0]), 1);
        assert_eq!(first.maps.read_byte(DATA), Some(b'a'));
        vectors(&mut first, &[(DATA, 1), (DATA + 4, 1)]);
        assert_eq!(syscall(&mut first, readv, [alias, IOVEC, 2]), 1);
        assert_eq!(first.maps.read_byte(DATA), Some(b'c'));
        assert_eq!(syscall(&mut first, readv, [fd, IOVEC, 2]), 0);
        assert_eq!(invoke(&mut first, Operation::Close, [fd, 0, 0]), 0);
        let folder = open(&mut first, dir.path());
        assert_eq!(invoke(&mut second, Operation::Close, [fd, 0, 0]), 0);
        // Offsets remain private even when the host reuses one OS thread for both guests.
        let other = open(&mut second, dir.path());
        assert_eq!(other, folder);
        for (guest, handle) in [(&mut first, folder), (&mut second, other)] {
            const S_IFMT: u16 = 0o170000;
            const S_IFDIR: u16 = 0o040000;
            let mode_offset = stat_mode_offset(arch);
            assert_eq!(invoke(guest, Operation::Fstat, [handle, DATA]), 0);
            assert_eq!(
                guest.maps.read_word(DATA + mode_offset).unwrap() & S_IFMT,
                S_IFDIR
            );
            guest.maps.write_string(DATA, "input");
            let child = invoke(guest, Operation::OpenAt, [handle, DATA, O_RDONLY]);
            assert!(child >= 3);
            assert_eq!(invoke(guest, Operation::Read, [child as u64, DATA, 3]), 3);
            assert_eq!(guest.maps.read_buffer(DATA, 3), b"abc");
            assert!(invoke(guest, Operation::GetDents64, [handle, DATA, 256]) > 0);
            assert_eq!(invoke(guest, Operation::GetDents64, [handle, DATA, 256]), 0);
        }
    }
}

#[test]
fn statx_uses_the_same_layout_and_checks_the_entire_output() {
    const PATH: u64 = 0x500000;
    const OUT: u64 = PATH + 64;
    const SIZE: u64 = 256;
    const STX_SIZE: u64 = 40;
    let image = b"guest";
    for (arch, number) in [
        (Arch::X86, NR32_STATX),
        (Arch::X86_64, NR64_STATX),
        (Arch::Aarch64, NRA64_STATX),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.set_linux_files(image.to_vec(), Vec::new());
        emu.maps
            .create_map("statx", PATH, OUT - PATH + SIZE, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_bytes(PATH, b"/proc/self/exe\0");
        emu.maps.write_bytes(OUT, &[0x55; SIZE as usize]);
        assert_eq!(
            syscall(&mut emu, number, [AT_FDCWD, PATH, 0, 0, OUT + 1, 0]),
            EFAULT
        );
        assert_eq!(emu.maps.read_byte(OUT + 1), Some(0x55));
        assert_eq!(syscall(&mut emu, number, [AT_FDCWD, PATH, 0, 0, OUT, 0]), 0);
        assert_eq!(
            emu.maps.read_qword(OUT + STX_SIZE),
            Some(image.len() as u64)
        );
        assert_eq!(emu.maps.read_byte(OUT + SIZE - 1), Some(0));
    }
}

#[test]
fn empty_path_stats_use_the_descriptor_and_guest_layout() {
    const DATA: u64 = 0x500000;
    const OUT: u64 = DATA + 8;
    for (arch, number, size) in [
        (Arch::X86, NR32_NEWFSTATAT, 96),
        (Arch::X86_64, NR64_NEWFSTATAT, 144),
        (Arch::Aarch64, NRA64_NEWFSTATAT, 128),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("empty path", DATA, 256, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_bytes(OUT, &[0x55; 160]);
        assert_eq!(
            syscall(&mut emu, number, [1, DATA, OUT, AT_EMPTY_PATH]),
            0,
            "{arch:?}"
        );
        assert_eq!(emu.maps.read_byte(OUT + size - 1), Some(0));
        assert_eq!(emu.maps.read_byte(OUT + size), Some(0x55));
    }
}

#[test]
fn open_flags_follow_the_guest_abi() {
    for arch in ARCHITECTURES {
        let open = Operation::OpenAt.number(arch);
        let (directory, tmpfile) = open_flags(arch);
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.maps.write_string(DATA, "/dev/null");
        assert_eq!(
            syscall(&mut emu, open, [AT_FDCWD, DATA, directory]),
            ENOTDIR,
            "{arch:?}"
        );
        emu.maps.write_string(DATA, "/tmp");
        let fd = syscall(&mut emu, open, [AT_FDCWD, DATA, tmpfile | O_RDWR, 0o600]);
        assert!((fd as i64) >= 3, "{arch:?} fd={}", fd as i64);
    }
}

#[test]
fn mode_changes_use_the_directory_descriptor() {
    const PERMISSIONS: u16 = 0o777;
    const AT_REMOVEDIR: u64 = 0x200;
    for arch in ARCHITECTURES {
        let open = Operation::OpenAt.number(arch);
        let chmod_at = Operation::ChmodAt.number(arch);
        let chmod_at2 = Operation::ChmodAt2.number(arch);
        let stat = Operation::Fstat.number(arch);
        let mode_offset = stat_mode_offset(arch);
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.maps.write_string(DATA, "/tmp");
        let dir = syscall(&mut emu, open, [AT_FDCWD, DATA, 0]);
        emu.maps.write_string(DATA, "child");
        let fd = syscall(&mut emu, open, [dir, DATA, CREATE_RDWR, 0o600]);
        assert_eq!(
            syscall(&mut emu, chmod_at, [dir, DATA, 0o640]),
            0,
            "{arch:?}"
        );
        assert_eq!(syscall(&mut emu, stat, [fd, DATA, 0]), 0);
        assert_eq!(
            emu.maps.read_word(DATA + mode_offset).unwrap() & PERMISSIONS,
            0o640
        );
        emu.maps.write_string(DATA, "");
        assert_eq!(
            syscall(&mut emu, chmod_at2, [fd, DATA, 0o660, AT_REMOVEDIR]),
            EINVAL
        );
        assert_eq!(
            syscall(&mut emu, chmod_at2, [fd, DATA, 0o660, AT_EMPTY_PATH]),
            0
        );
        assert_eq!(syscall(&mut emu, stat, [fd, DATA]), 0);
        assert_eq!(
            emu.maps.read_word(DATA + mode_offset).unwrap() & PERMISSIONS,
            0o660
        );
    }
}

#[test]
fn a_missing_path_never_yields_a_descriptor() {
    for arch in ARCHITECTURES {
        let nr = Operation::OpenAt.number(arch);
        let mut emu = environment(arch);
        emu.maps.write_string(DATA, "mwemu-no-such-input");
        assert_eq!(
            syscall(&mut emu, nr, [AT_FDCWD, DATA, 0]),
            ENOENT,
            "{arch:?}"
        );
    }
}

#[test]
fn file_access_needs_a_backend_and_never_escapes_the_guest_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    fs::write(&input, b"abc").unwrap();
    for (arch, chdir) in [
        (Arch::X86, NR32_CHDIR),
        (Arch::X86_64, NR64_CHDIR),
        (Arch::Aarch64, NRA64_CHDIR),
    ] {
        let mut emu = environment(arch);
        emu.maps.write_string(DATA, input.to_str().unwrap());
        let open = |emu: &mut Emu| invoke(emu, Operation::OpenAt, [AT_FDCWD, DATA, O_RDONLY]);
        assert_eq!(open(&mut emu), ENOENT as i64, "{arch:?} default");
        emu.set_linux_host_files(true);
        let fd = open(&mut emu);
        assert!(fd >= 3, "{arch:?} explicit access");
        let read = |emu: &mut Emu| invoke(emu, Operation::Read, [fd as u64, IOVEC, 1]);
        let mut restored = helpers::roundtrip_snapshot(&emu);
        assert_eq!(open(&mut restored), ENOENT as i64);
        assert_eq!(read(&mut restored), EBADF as i64);
        emu.set_linux_host_files(false);
        assert_eq!(open(&mut emu), ENOENT as i64);
        assert_eq!(read(&mut emu), EBADF as i64);
        emu.set_linux_host_files(true);
        assert_eq!(read(&mut emu), 1);
        assert_eq!(emu.maps.read_byte(IOVEC), Some(b'a'));
        emu.maps.write_string(DATA, "/tmp");
        assert_eq!(syscall(&mut emu, chdir, [DATA]), ENOSYS);
        emu.set_linux_files(Vec::new(), Vec::new());
        assert_eq!(syscall(&mut emu, chdir, [DATA]), 0);
        emu.maps.write_string(DATA, input.to_str().unwrap());
        assert_eq!(open(&mut emu), ENOENT as i64);
    }
}

#[test]
fn fcntl_updates_the_open_file_but_not_its_descriptor_flags() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(Vec::new(), Vec::new());
        emu.maps.write_string(DATA, "log");
        let fd = invoke(&mut emu, Operation::Memfd, [DATA, 0]);
        assert!(fd >= 3);
        let fd = fd as u64;
        let alias = invoke(&mut emu, Operation::Dup, [fd]) as u64;
        let fcntl = |emu: &mut Emu, file, cmd: u32, arg| {
            invoke(emu, Operation::Fcntl, [file, cmd as u64, arg])
        };
        assert_eq!(fcntl(&mut emu, fd, F_SETFD, FD_CLOEXEC), 0);
        let flags = (O_APPEND | O_NONBLOCK) as u64;
        assert_eq!(fcntl(&mut emu, alias, F_SETFL, flags), 0);
        assert_eq!(fcntl(&mut emu, fd, F_GETFL, 0), (O_RDWR | flags) as i64);
        assert_eq!(fcntl(&mut emu, alias, F_GETFD, 0), 0);
        assert_eq!(fcntl(&mut emu, fd, F_GETFD, 0), FD_CLOEXEC as i64);
        for (byte, append) in [(b'a', true), (b'b', true), (b'c', false)] {
            if !append {
                assert_eq!(fcntl(&mut emu, fd, F_SETFL, 0), 0);
                assert_eq!(fcntl(&mut emu, alias, F_GETFL, 0), O_RDWR as i64);
            }
            emu.maps.write_byte(DATA, byte);
            assert_eq!(invoke(&mut emu, Operation::Seek, [fd, 0, SEEK_SET]), 0);
            assert_eq!(invoke(&mut emu, Operation::Write, [alias, DATA, 1]), 1);
        }
        assert_eq!(invoke(&mut emu, Operation::Seek, [fd, 0, SEEK_SET]), 0);
        assert_eq!(invoke(&mut emu, Operation::Read, [fd, DATA, 4]), 2);
        assert_eq!(emu.maps.read_buffer(DATA, 2), b"cb");
    }
}
