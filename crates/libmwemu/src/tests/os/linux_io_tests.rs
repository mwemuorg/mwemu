use std::collections::BTreeSet;

use super::linux_syscall::*;
use crate::api::linux::libc;
use crate::api::unix;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::emu32;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::constants::{errors::*, io::*};
use crate::tests::helpers;

#[test]
fn standard_streams_preserve_bytes_and_reject_invalid_descriptors() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        assert!(emu.maps.write_bytes(DATA, b"A\0\xffB"));
        for operation in [Operation::Write, Operation::Writev] {
            emu.emulated_stdout.clear();
            vectors(&mut emu, &[(DATA, 2), (DATA + 2, 2)]);
            let (buffer, count) = match operation {
                Operation::Write => (DATA, 4),
                _ => (IOVEC, 2),
            };
            assert_eq!(
                invoke(&mut emu, operation, [STDOUT_FILENO as u64, buffer, count]),
                4,
                "{arch:?} {operation:?}"
            );
            assert_eq!(emu.emulated_stdout, b"A\0\xffB");
            assert_eq!(
                invoke(&mut emu, operation, [STDERR_FILENO as u64, buffer, count]),
                4
            );
            assert_eq!(emu.emulated_stdout, b"A\0\xffB", "stderr is separate");
            for fd in [STDIN_FILENO as u64, u32::MAX as u64] {
                assert_eq!(
                    invoke(&mut emu, operation, [fd, buffer, count]),
                    EBADF as i64
                );
                assert_eq!(emu.emulated_stdout, b"A\0\xffB");
            }
            assert_eq!(invoke(&mut emu, operation, [STDOUT_FILENO as u64, 0, 0]), 0);
        }
        assert_eq!(
            invoke(&mut emu, Operation::Read, [STDIN_FILENO as u64, DATA, 4]),
            0
        );
        for fd in [STDOUT_FILENO as u64, u32::MAX as u64] {
            assert_eq!(
                invoke(&mut emu, Operation::Read, [fd, DATA, 4]),
                EBADF as i64
            );
        }
        assert_eq!(
            emu.maps.read_bytes_option(DATA, 4).unwrap().as_ref(),
            b"A\0\xffB"
        );
        for (fd, mode) in [
            (STDIN_FILENO, O_RDONLY),
            (STDOUT_FILENO, O_WRONLY),
            (STDERR_FILENO, O_WRONLY),
        ] {
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd as u64, F_GETFD as u64, 0]),
                0
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd as u64, F_GETFL as u64, 0]),
                mode as i64
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd as u64, F_SETFD as u64, 0]),
                0
            );
            assert_eq!(
                invoke(
                    &mut emu,
                    Operation::Fcntl,
                    [fd as u64, F_SETFL as u64, O_NONBLOCK as u64]
                ),
                0
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd as u64, F_GETFL as u64, 0]),
                (mode | O_NONBLOCK as u64) as i64
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd as u64, u32::MAX as u64, 1]),
                ENOSYS as i64
            );
        }
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Fcntl,
                [u32::MAX as u64, F_GETFD as u64, 0]
            ),
            EBADF as i64
        );
    }
}

#[test]
fn output_reads_validate_iovecs_ranges_and_short_writes() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        for (operation, buffer, count, error) in [
            (Operation::Write, u64::MAX, 2, EFAULT),
            (Operation::Write, DATA + 0xfff, 2, EFAULT),
            (Operation::Writev, IOVEC + 0xfff, 1, EFAULT),
            (Operation::Writev, u64::MAX, 2, EFAULT),
            (Operation::Writev, IOVEC, UIO_MAXIOV as u64 + 1, EINVAL),
        ] {
            assert_eq!(
                invoke(&mut emu, operation, [STDOUT_FILENO as u64, buffer, count]),
                error as i64,
                "{arch:?} {operation:?}"
            );
            assert!(emu.emulated_stdout.is_empty());
        }
        if arch.is_64bits() {
            assert_eq!(
                invoke(
                    &mut emu,
                    Operation::Writev,
                    [STDOUT_FILENO as u64, IOVEC, 1 << 32]
                ),
                EINVAL as i64
            );
        }
        let too_large = if arch.is_64bits() {
            i64::MAX as u64
        } else {
            i32::MAX as u64
        };
        vectors(&mut emu, &[(DATA, too_large), (DATA, 1)]);
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Writev,
                [STDOUT_FILENO as u64, IOVEC, 2]
            ),
            EINVAL as i64
        );
        assert!(emu.emulated_stdout.is_empty());
        assert!(emu.maps.write_bytes(DATA, b"prefix"));
        vectors(&mut emu, &[(DATA, 6), (u32::MAX as u64, 2)]);
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Writev,
                [STDOUT_FILENO as u64, IOVEC, 2]
            ),
            6
        );
        assert_eq!(emu.emulated_stdout, b"prefix");
        emu.emulated_stdout.clear();
        emu.maps
            .create_map("adjacent io", DATA + 0x1000, 0x1000, Permission::READ_WRITE)
            .unwrap();
        assert!(emu.maps.write_bytes(DATA + 0xffe, b"edge"));
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Write,
                [STDOUT_FILENO as u64, DATA + 0xffe, 4]
            ),
            4
        );
        assert_eq!(emu.emulated_stdout, b"edge");
        emu.emulated_stdout.clear();
        let large = vec![0xa5; 128 * 1024];
        let address = 0x100000;
        emu.maps
            .create_map(
                "large io",
                address,
                large.len() as u64,
                Permission::READ_WRITE,
            )
            .unwrap();
        assert!(emu.maps.write_bytes(address, &large));
        let mut written = 0;
        while written < large.len() {
            let result = invoke(
                &mut emu,
                Operation::Write,
                [
                    STDOUT_FILENO as u64,
                    address + written as u64,
                    (large.len() - written) as u64,
                ],
            );
            assert!(result > 0 && result as usize <= large.len() - written);
            written += result as usize;
        }
        assert_eq!(emu.emulated_stdout, large);
    }
}

fn pipe(emu: &mut Emu) -> (u64, u64) {
    assert_eq!(
        invoke(
            emu,
            Operation::Pipe2,
            [IOVEC, (O_NONBLOCK | O_CLOEXEC) as u64, 0]
        ),
        0
    );
    (
        emu.maps.read_dword(IOVEC).unwrap() as u64,
        emu.maps.read_dword(IOVEC + 4).unwrap() as u64,
    )
}

#[test]
fn pipe_queues_preserve_data_and_report_peer_lifetime() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        for (output, flags, error) in [(0, O_NONBLOCK, EFAULT), (IOVEC, u32::MAX, EINVAL)] {
            assert_eq!(
                invoke(&mut emu, Operation::Pipe2, [output, flags as u64, 0]),
                error as i64
            );
        }
        let (reader, writer) = pipe(&mut emu);
        for (fd, mode) in [(reader, O_RDONLY), (writer, O_WRONLY)] {
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_SETFD as u64, FD_CLOEXEC]),
                0
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_SETFD as u64, 0]),
                0
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_GETFD as u64, 0]),
                0
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_GETFL as u64, 0]),
                (mode | O_NONBLOCK as u64) as i64
            );
        }
        assert_eq!(
            invoke(&mut emu, Operation::Read, [reader, DATA, 4]),
            EAGAIN as i64
        );
        assert_eq!(
            invoke(&mut emu, Operation::Read, [writer, DATA, 4]),
            EBADF as i64
        );
        assert_eq!(
            invoke(&mut emu, Operation::Write, [reader, DATA, 4]),
            EBADF as i64
        );
        assert!(emu.maps.write_bytes(DATA, b"A\0\xffB"));
        assert_eq!(invoke(&mut emu, Operation::Write, [writer, DATA, 4]), 4);
        assert_eq!(
            invoke(&mut emu, Operation::Read, [reader, 0, 4]),
            EFAULT as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Read, [reader, DATA + 16, 2]), 2);
        assert_eq!(
            emu.maps.read_bytes_option(DATA + 16, 2).unwrap().as_ref(),
            b"A\0"
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [writer, 0, 0]), 0);
        assert_eq!(invoke(&mut emu, Operation::Read, [reader, DATA + 16, 4]), 2);
        assert_eq!(
            emu.maps.read_bytes_option(DATA + 16, 2).unwrap().as_ref(),
            b"\xffB"
        );
        assert_eq!(invoke(&mut emu, Operation::Read, [reader, DATA, 1]), 0);
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);

        let (reader, writer) = pipe(&mut emu);
        let capacity = 64 * 1024;
        let bulk = 0x100000;
        emu.maps
            .create_map("pipe capacity", bulk, capacity, Permission::READ_WRITE)
            .unwrap();
        assert_eq!(
            invoke(&mut emu, Operation::Write, [writer, bulk, capacity - 1]),
            (capacity - 1) as i64
        );
        assert_eq!(
            invoke(&mut emu, Operation::Write, [writer, DATA, 2]),
            EAGAIN as i64,
            "atomic small write"
        );
        assert_eq!(
            invoke(
                &mut emu,
                Operation::Write,
                [writer, bulk, PIPE_BUF as u64 + 1]
            ),
            1,
            "large write may be partial"
        );
        assert_eq!(
            invoke(&mut emu, Operation::Write, [writer, DATA, 1]),
            EAGAIN as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);
        assert_eq!(
            invoke(&mut emu, Operation::Close, [reader, 0, 0]),
            EBADF as i64
        );
        assert_eq!(
            invoke(&mut emu, Operation::Write, [writer, DATA, 1]),
            EPIPE as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [writer, 0, 0]), 0);
    }
}

#[test]
fn event_counters_validate_width_overflow_and_semaphore_reads() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        assert_eq!(
            invoke(&mut emu, Operation::Eventfd2, [0, u32::MAX as u64, 0]),
            EINVAL as i64
        );
        for semaphore in [false, true] {
            let flags = EFD_NONBLOCK | EFD_CLOEXEC | if semaphore { EFD_SEMAPHORE } else { 0 };
            let result = invoke(&mut emu, Operation::Eventfd2, [2, flags as u64, 0]);
            assert!(result > 2, "{arch:?}");
            let fd = result as u64;
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_GETFL as u64, 0]),
                (O_RDWR | O_NONBLOCK as u64) as i64
            );
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_GETFD as u64, 0]),
                FD_CLOEXEC as i64
            );
            for count in [0, 7, 16] {
                assert_eq!(
                    invoke(&mut emu, Operation::Write, [fd, DATA, count]),
                    EINVAL as i64
                );
            }
            assert_eq!(
                invoke(&mut emu, Operation::Write, [fd, 0, 8]),
                EFAULT as i64
            );
            assert_eq!(
                invoke(&mut emu, Operation::Read, [fd, DATA, 7]),
                EINVAL as i64
            );
            for expected in if semaphore { vec![1, 1] } else { vec![2] } {
                assert_eq!(invoke(&mut emu, Operation::Read, [fd, DATA, 16]), 8);
                assert_eq!(emu.maps.read_qword(DATA), Some(expected));
            }
            assert_eq!(
                invoke(&mut emu, Operation::Read, [fd, DATA, 8]),
                EAGAIN as i64
            );
            assert!(emu.maps.write_qword(DATA, u64::MAX));
            assert_eq!(
                invoke(&mut emu, Operation::Write, [fd, DATA, 8]),
                EINVAL as i64
            );
            assert!(emu.maps.write_qword(DATA, u64::MAX - 1));
            assert_eq!(invoke(&mut emu, Operation::Write, [fd, DATA, 8]), 8);
            assert!(emu.maps.write_qword(DATA, 1));
            assert_eq!(
                invoke(&mut emu, Operation::Write, [fd, DATA, 8]),
                EAGAIN as i64
            );
            assert_eq!(invoke(&mut emu, Operation::Close, [fd, 0, 0]), 0);
        }
        let fd = invoke(&mut emu, Operation::Eventfd2, [0, EFD_NONBLOCK as u64, 0]) as u64;
        assert!(emu.maps.write_qword(DATA, 3));
        vectors(&mut emu, &[(DATA, 8), (DATA, 8)]);
        assert_eq!(invoke(&mut emu, Operation::Writev, [fd, IOVEC, 2]), 16);
        assert_eq!(invoke(&mut emu, Operation::Read, [fd, DATA + 16, 8]), 8);
        assert_eq!(emu.maps.read_qword(DATA + 16), Some(6));
        vectors(&mut emu, &[(DATA, 4), (DATA + 4, 4)]);
        assert_eq!(
            invoke(&mut emu, Operation::Writev, [fd, IOVEC, 2]),
            EINVAL as i64
        );
        vectors(&mut emu, &[(DATA, 8), (0, 8)]);
        assert_eq!(invoke(&mut emu, Operation::Writev, [fd, IOVEC, 2]), 8);
        assert_eq!(invoke(&mut emu, Operation::Read, [fd, 0, 8]), EFAULT as i64);
        assert_eq!(
            invoke(&mut emu, Operation::Read, [fd, DATA, 8]),
            EAGAIN as i64,
            "Linux consumes the counter even when the copy fails"
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [fd, 0, 0]), 0);
    }
}

#[test]
fn libc_and_raw_syscalls_share_descriptors_and_translate_errno() {
    fn library_call(emu: &mut Emu, name: &str, args: [u64; 3]) -> i64 {
        if emu.cfg.arch.is_aarch64() {
            emu.regs_aarch64_mut().x[..args.len()].copy_from_slice(&args);
            libc::gateway(name, emu);
            emu.regs_aarch64().x[0] as i64
        } else {
            let regs = emu.regs_mut();
            [regs.rdi, regs.rsi, regs.rdx] = args;
            libc::gateway(name, emu);
            emu.regs().rax as i64
        }
    }
    for arch in [Arch::X86_64, Arch::Aarch64] {
        let mut emu = environment(arch);
        let errno = unix::errno_address(&mut emu).unwrap();
        assert!(emu.maps.write_dword(errno, 123));
        assert_eq!(invoke(&mut emu, Operation::Pipe2, [IOVEC, 0, 0]), 0);
        let reader = emu.maps.read_dword(IOVEC).unwrap() as u64;
        let writer = emu.maps.read_dword(IOVEC + 4).unwrap() as u64;
        assert!(emu.maps.write_bytes(DATA, b"x\xff\0"));
        assert_eq!(library_call(&mut emu, "__write", [writer, DATA, 2]), 2);
        assert_eq!(library_call(&mut emu, "read", [reader, DATA + 4, 8]), 2);
        assert_eq!(emu.maps.read_word(DATA + 4), Some(0xff78));
        assert_eq!(library_call(&mut emu, "__close", [writer, 0, 0]), 0);
        assert_eq!(library_call(&mut emu, "__read", [reader, DATA, 1]), 0);
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);
        assert_eq!(emu.maps.read_dword(errno), Some(123));
        for (name, args, error) in [
            ("close", [u32::MAX as u64, 0, 0], EBADF),
            ("read", [u32::MAX as u64, DATA, 1], EBADF),
            ("write", [1, 0, 1], EFAULT),
            ("open", [0, 0, 0], EFAULT),
            ("__open64", [DATA + 2, 0, 0], ENOENT),
            ("__open", [DATA, 0, 0], ENOSYS),
            ("open64", [DATA, 0, 0], ENOSYS),
        ] {
            assert_eq!(library_call(&mut emu, name, args), -1, "{arch:?} {name}");
            assert_eq!(
                emu.maps.read_dword(errno),
                Some(error.wrapping_neg() as u32)
            );
        }
        assert_eq!(library_call(&mut emu, "write", [2, DATA, 2]), 2);
        assert_eq!(emu.emulated_stdout, b"x\xff");
        emu.set_linux_files(b"content".to_vec(), b"in".to_vec());
        emu.maps.write_string(DATA, "/proc/self/exe");
        let fd = library_call(&mut emu, "open", [DATA, 0, 0]);
        assert!(fd >= 3);
        assert_eq!(invoke(&mut emu, Operation::Read, [fd as u64, IOVEC, 3]), 3);
        assert_eq!(library_call(&mut emu, "read", [fd as u64, IOVEC, 4]), 4);
        assert_eq!(emu.maps.read_buffer(IOVEC, 4), b"tent");
        assert_eq!(library_call(&mut emu, "close", [fd as u64, 0, 0]), 0);

        // A temporary file needs the variadic mode argument even without O_CREAT.
        let (_, tmpfile) = open_flags(arch);
        emu.maps.write_string(DATA, "/tmp");
        let fd = library_call(&mut emu, "open", [DATA, tmpfile | O_RDWR, 0o640]);
        assert!(fd >= 3);
        assert_eq!(invoke(&mut emu, Operation::Fstat, [fd as u64, IOVEC]), 0);
        let mode = emu.maps.read_word(IOVEC + stat_mode_offset(arch)).unwrap();
        assert_eq!(mode & 0o777, 0o640, "{arch:?}");
        assert_eq!(library_call(&mut emu, "close", [fd as u64, 0, 0]), 0);
    }
}

#[test]
fn file_and_pipe_allocations_respect_each_others_descriptors() {
    let mut emu = environment(Arch::X86);
    emu.set_linux_files(Vec::new(), Vec::new());
    emu.maps.write_bytes(DATA, b"one\0");
    let first = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]) as u32;
    assert_eq!(invoke(&mut emu, Operation::Pipe2, [IOVEC, 0, 0]), 0);
    let reader = emu.maps.read_dword(IOVEC).unwrap();
    let writer = emu.maps.read_dword(IOVEC + 4).unwrap();
    let second = invoke(&mut emu, Operation::Memfd, [DATA, 0, 0]) as u32;
    let unique: BTreeSet<_> = [first, reader, writer, second].into_iter().collect();
    assert_eq!(unique.len(), 4);
    let mut other = environment(Arch::X86);
    other.set_linux_files(Vec::new(), Vec::new());
    assert_eq!(
        invoke(&mut other, Operation::Close, [writer as u64, 0, 0]),
        EBADF as i64
    );
    let saved = emu.linux_files.as_mut().unwrap().begin_child();
    assert_eq!(invoke(&mut emu, Operation::Close, [writer as u64, 0, 0]), 0);
    emu.linux_files.as_mut().unwrap().restore_parent(saved);
    assert_eq!(
        invoke(&mut emu, Operation::Write, [writer as u64, DATA, 3]),
        3
    );
    assert_eq!(
        invoke(&mut emu, Operation::Read, [reader as u64, IOVEC, 3]),
        3
    );
    assert_eq!(emu.maps.read_buffer(IOVEC, 3), b"one");
    for fd in unique {
        assert_eq!(invoke(&mut emu, Operation::Close, [fd as u64, 0, 0]), 0);
    }
    assert_eq!(invoke(&mut emu, Operation::Close, [0, 0, 0]), 0);
    assert_eq!(
        invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]),
        ENOENT as i64
    );
    emu.maps.write_bytes(DATA, b"/dev/null\0");
    assert_eq!(invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]), 0);
}

#[test]
fn independent_guests_can_reuse_a_closed_eventfd_number() {
    for arch in ARCHITECTURES {
        let mut first = environment(arch);
        let mut second = environment(arch);
        let fd = invoke(&mut first, Operation::Eventfd2, [1, 0, 0]);
        assert!(fd >= 3);
        let fd = fd as u64;
        assert_eq!(invoke(&mut first, Operation::Close, [fd, 0, 0]), 0);
        assert_eq!(
            invoke(&mut second, Operation::Eventfd2, [2, 0, 0]),
            fd as i64
        );
        assert_eq!(
            invoke(&mut first, Operation::Read, [fd, DATA, 1]),
            EBADF as i64
        );
        assert_eq!(
            invoke(&mut first, Operation::Close, [fd, 0, 0]),
            EBADF as i64
        );
        assert_eq!(invoke(&mut second, Operation::Read, [fd, DATA, 8]), 8);
        assert_eq!(second.maps.read_qword(DATA), Some(2));
    }
}

#[test]
fn pipe_writer_never_reconnects_to_a_recycled_reader_number() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        let (reader, writer) = pipe(&mut emu);
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);
        let (replacement, _) = pipe(&mut emu);
        assert_eq!(replacement, reader);
        assert_eq!(
            invoke(&mut emu, Operation::Write, [writer, DATA, 1]),
            EPIPE as i64
        );
        assert_eq!(
            invoke(&mut emu, Operation::Read, [replacement, DATA, 1]),
            EAGAIN as i64
        );
    }
}

#[test]
fn descriptors_are_local_to_each_guest_with_and_without_virtual_files() {
    const EPOLL_CTL_ADD: u64 = 1;
    for arch in ARCHITECTURES {
        for virtual_files in [false, true] {
            let mut first = environment(arch);
            let mut second = environment(arch);
            let open_set = |guest: &mut Emu, value: u8| {
                let files = if virtual_files {
                    guest.set_linux_files(vec![value], vec![value]);
                    guest.maps.write_bytes(DATA, b"/proc/self/exe\0");
                    let file = invoke(guest, Operation::OpenAt, [AT_FDCWD, DATA, 0]);
                    let memfd = invoke(guest, Operation::Memfd, [DATA, 0, 0]);
                    assert!(file >= 3 && memfd >= 3);
                    guest.maps.write_byte(DATA, value);
                    assert_eq!(invoke(guest, Operation::Write, [memfd as u64, DATA, 1]), 1);
                    assert_eq!(
                        invoke(guest, Operation::Seek, [memfd as u64, 0, SEEK_SET]),
                        0
                    );
                    Some([file as u64, memfd as u64])
                } else {
                    None
                };
                let socket = invoke(guest, Operation::Socket, [AF_INET, SOCK_STREAM, 0]);
                let epoll = invoke(guest, Operation::Epoll, [O_CLOEXEC as u64, 0, 0]);
                assert!(socket >= 3 && epoll >= 3);
                let (reader, writer) = pipe(guest);
                guest.maps.write_byte(DATA, value);
                assert_eq!(invoke(guest, Operation::Write, [writer, DATA, 1]), 1);
                (files, [socket as u64, epoll as u64, reader, writer])
            };
            let first_set = open_set(&mut first, 1);
            let second_set = open_set(&mut second, 2);
            assert_eq!(first_set, second_set, "{arch:?}");
            let (files, special) = second_set;
            let [socket, epoll, reader, writer] = special;
            for fd in special.into_iter().chain(files.into_iter().flatten()) {
                assert_eq!(invoke(&mut first, Operation::Close, [fd, 0, 0]), 0);
                assert_eq!(
                    invoke(&mut first, Operation::Close, [fd, 0, 0]),
                    EBADF as i64
                );
                assert!(invoke(&mut second, Operation::Fcntl, [fd, F_GETFD as u64, 0]) >= 0);
            }
            for (op, arg) in [
                (Operation::Dup, 0),
                (Operation::DupTo, writer),
                (Operation::Seek, 0),
                (Operation::Fstat, DATA),
                (Operation::Ioctl, 0),
            ] {
                assert_eq!(
                    invoke(&mut first, op, [socket, arg, 0]),
                    EBADF as i64,
                    "{arch:?} {op:?}"
                );
            }
            assert_eq!(
                invoke(
                    &mut first,
                    Operation::EpollCtl,
                    [epoll, EPOLL_CTL_ADD, socket]
                ),
                EBADF as i64
            );
            assert_eq!(
                invoke(
                    &mut second,
                    Operation::EpollCtl,
                    [epoll, EPOLL_CTL_ADD, socket]
                ),
                0
            );
            assert_eq!(invoke(&mut second, Operation::Read, [reader, DATA, 1]), 1);
            assert_eq!(second.maps.read_byte(DATA), Some(2));
            assert_eq!(invoke(&mut second, Operation::Close, [writer, 0, 0]), 0);
            assert_eq!(invoke(&mut second, Operation::Read, [reader, DATA, 1]), 0);
            if let Some([file, memfd]) = files {
                for input in [STDIN_FILENO as u64, file, memfd] {
                    assert_eq!(invoke(&mut second, Operation::Read, [input, DATA, 1]), 1);
                    assert_eq!(second.maps.read_byte(DATA), Some(2));
                }
            }
        }
    }
}

#[test]
fn fork_shares_open_objects_but_snapshots_keep_private_copies() {
    for virtual_files in [false, true] {
        let mut emu = environment(Arch::X86_64);
        if virtual_files {
            emu.set_linux_files(Vec::new(), Vec::new());
        }
        let (reader, writer) = pipe(&mut emu);
        let event = invoke(&mut emu, Operation::Eventfd2, [9, EFD_NONBLOCK as u64, 0]) as u64;
        let alias = invoke(&mut emu, Operation::Dup, [reader, 0, 0]) as u64;
        assert_eq!(
            invoke(&mut emu, Operation::Fcntl, [alias, F_GETFD as u64, 0]),
            0
        );
        let child = emu.fork_begin().unwrap();
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);
        assert_eq!(invoke(&mut emu, Operation::Close, [alias, 0, 0]), 0);
        assert_eq!(invoke(&mut emu, Operation::Read, [event, DATA, 8]), 8);
        assert_eq!(invoke(&mut emu, Operation::Write, [writer, DATA, 8]), 8);
        assert_eq!(invoke(&mut emu, Operation::Close, [writer, 0, 0]), 0);
        assert_eq!(emu.process_exit(0), Some(child));
        assert_eq!(
            invoke(&mut emu, Operation::Read, [event, DATA, 8]),
            EAGAIN as i64
        );
        assert_eq!(invoke(&mut emu, Operation::Close, [reader, 0, 0]), 0);
        let mut restored = helpers::roundtrip_snapshot(&emu);
        for guest in [&mut emu, &mut restored] {
            assert_eq!(invoke(guest, Operation::Close, [writer, 0, 0]), 0);
            assert_eq!(invoke(guest, Operation::Read, [alias, DATA, 8]), 8);
            assert_eq!(guest.maps.read_qword(DATA), Some(9));
            assert_eq!(invoke(guest, Operation::Read, [alias, DATA, 8]), 0);
        }
    }
}

#[test]
fn legacy_open_does_not_alias_an_existing_socket() {
    for arch in ARCHITECTURES {
        let mut emu = environment(arch);
        emu.set_linux_files(b"abc".to_vec(), Vec::new());
        let socket = invoke(&mut emu, Operation::Socket, [AF_INET, SOCK_STREAM, 0]);
        emu.maps.write_string(DATA, "/proc/self/exe");
        let file = if arch == Arch::X86 {
            syscall(&mut emu, NR32_OPEN, [DATA])
        } else {
            invoke(&mut emu, Operation::OpenAt, [AT_FDCWD, DATA, 0]) as u64
        };
        assert_ne!(file, socket as u64);
        assert!(emu.linux_fds().socket(socket as u32).is_ok());
        let alias = invoke(&mut emu, Operation::Dup, [file, 0, 0]) as u64;
        assert_eq!(invoke(&mut emu, Operation::Seek, [file, 1, SEEK_SET]), 1);
        assert_eq!(invoke(&mut emu, Operation::Read, [alias, DATA, 1]), 1);
        assert_eq!(emu.maps.read_byte(DATA), Some(b'b'));
    }
}

#[test]
fn i386_socketcall_reads_the_complete_argument_array_from_ecx() {
    let mut emu = emu32();
    let args = 0x20000;
    emu.maps
        .create_map("socketcall arguments", args, 24, Permission::READ_WRITE)
        .unwrap();
    emu.regs_mut().set_esp(0x40000);
    let invoke = |emu: &mut Emu, selector: u32, address: u64| {
        syscall(emu, NR32_SOCKETCALL, [selector as u64, address])
    };
    assert_eq!(invoke(&mut emu, SYS_SOCKET, args + 16), EFAULT);
    assert_eq!(invoke(&mut emu, 0, args), EINVAL);
    assert!(emu.maps.write_dword(args, 2));
    assert!(emu.maps.write_dword(args + 4, 2));
    let descriptor = invoke(&mut emu, SYS_SOCKET, args);
    assert!(emu.maps.write_dword(args, descriptor as u32));
    assert!(emu.maps.write_dword(args + 8, 31));
    assert_eq!(invoke(&mut emu, SYS_RECVFROM, args), EFAULT);
    let output = 0x30000;
    emu.maps
        .create_map("recv buffer", output, 31, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_dword(args + 4, output as u32);
    assert_eq!(invoke(&mut emu, SYS_RECVFROM, args), EAGAIN);
    assert_eq!(emu.regs().get_esp(), 0x40000);
    assert_eq!(syscall(&mut emu, NR32_CLOSE, [descriptor, 0, 0]), 0);
}

#[test]
fn socket_address_queries_respect_the_guest_capacity() {
    const ADDRESS: u64 = 0x500000;
    const OUTPUT: u64 = ADDRESS + 16;
    const CAPACITY: u64 = OUTPUT + 16;
    const AF_INET: u64 = 2;
    const SOCK_STREAM: u64 = 1;
    for (arch, socket, bind, getsockname) in [
        (Arch::X86, NR32_SOCKET, NR32_BIND, NR32_GETSOCKNAME),
        (Arch::X86_64, NR64_SOCKET, NR64_BIND, NR64_GETSOCKNAME),
        (Arch::Aarch64, NRA64_SOCKET, NRA64_BIND, NRA64_GETSOCKNAME),
    ] {
        let mut emu = Emu::new(arch);
        emu.os = OperatingSystem::Linux;
        emu.maps
            .create_map("sockaddr", ADDRESS, 64, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_word(ADDRESS, AF_INET as u16);
        let fd = syscall(&mut emu, socket, [AF_INET, SOCK_STREAM, 0]);
        assert_eq!(syscall(&mut emu, bind, [fd, ADDRESS, 16]), 0);
        emu.maps.write_byte(OUTPUT + 2, 0xff);
        emu.maps.write_dword(CAPACITY, 2);
        assert_eq!(syscall(&mut emu, getsockname, [fd, OUTPUT, CAPACITY]), 0);
        assert_eq!(emu.maps.read_word(OUTPUT), Some(AF_INET as u16));
        assert_eq!(emu.maps.read_byte(OUTPUT + 2), Some(0xff));
        assert_eq!(emu.maps.read_dword(CAPACITY), Some(16));
    }
}

#[test]
fn descriptor_errors_distinguish_wrong_type_from_closed() {
    for (arch, listen) in [
        (Arch::X86, NR32_LISTEN),
        (Arch::X86_64, NR64_LISTEN),
        (Arch::Aarch64, NRA64_LISTEN),
    ] {
        let mut emu = environment(arch);
        for kind in [Operation::Eventfd2, Operation::Epoll] {
            let fd = invoke(&mut emu, kind, [0, 0]);
            assert!(fd >= 3);
            let fd = fd as u64;
            assert_eq!(invoke(&mut emu, Operation::Fcntl, [fd, F_GETFD as u64]), 0);
            assert_eq!(syscall(&mut emu, listen, [fd, 1]), ENOTSOCK);
            assert_eq!(invoke(&mut emu, Operation::Close, [fd]), 0);
            assert_eq!(
                invoke(&mut emu, Operation::Fcntl, [fd, F_GETFD as u64]),
                EBADF as i64
            );
        }
    }
}
