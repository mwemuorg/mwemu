//! Linux poll objects share the same descriptor table as files and sockets.
//! Readiness and blocking are still approximated by a scheduler yield.

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::syscall::linux::constants::errors::{EBADF, EINVAL};
use crate::syscall::linux::constants::io::{O_CLOEXEC, O_RDWR};
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::files::Resource;
use crate::syscall::linux::{io, yield_current};

pub(super) fn dispatch(emu: &mut Emu, call: LinuxSyscall, number: u64) -> bool {
    use Arch::{Aarch64, X86, X86_64};
    match (call.arch, number) {
        (X86, NR32_EPOLL_CREATE) | (X86_64, NR64_EPOLL_CREATE) => create(emu, call, false),
        (X86, NR32_EPOLL_CREATE1)
        | (X86_64, NR64_EPOLL_CREATE1)
        | (Aarch64, NRA64_EPOLL_CREATE1) => create(emu, call, true),
        (X86, NR32_EPOLL_CTL) | (X86_64, NR64_EPOLL_CTL) | (Aarch64, NRA64_EPOLL_CTL) => {
            control(emu, call)
        }
        (X86, NR32_EPOLL_WAIT | NR32_EPOLL_PWAIT | NR32_EPOLL_PWAIT2)
        | (X86_64, NR64_EPOLL_WAIT | NR64_EPOLL_PWAIT | NR64_EPOLL_PWAIT2)
        | (Aarch64, NRA64_EPOLL_PWAIT | NRA64_EPOLL_PWAIT2) => wait(emu, call),
        (X86, NR32_EVENTFD) | (X86_64, NR64_EVENTFD) => io::eventfd(emu, call, false),
        (X86, NR32_EVENTFD2) | (X86_64, NR64_EVENTFD2) | (Aarch64, NRA64_EVENTFD2) => {
            io::eventfd(emu, call, true)
        }
        (X86, NR32_PIPE) | (X86_64, NR64_PIPE) => io::pipe(emu, call, false),
        (X86, NR32_PIPE2) | (X86_64, NR64_PIPE2) | (Aarch64, NRA64_PIPE2) => {
            io::pipe(emu, call, true)
        }
        _ => return false,
    }
    true
}

fn create(emu: &mut Emu, call: LinuxSyscall, has_flags: bool) {
    let arg = call.args(emu)[0] as u32;
    let flags = if has_flags { arg } else { 0 };
    let result = if flags & !O_CLOEXEC != 0 || (!has_flags && arg as i32 <= 0) {
        EINVAL
    } else {
        emu.linux_fds_mut()
            .allocate(Resource::Epoll, flags | O_RDWR as u32)
    };
    log_red!(
        emu,
        "linux epoll_create flags={flags:#x} result={}",
        result as i64
    );
    call.set_return(emu, result);
}

fn validate(emu: &Emu, epfd: u32) -> Result<(), u64> {
    match emu.linux_fds().resource(epfd) {
        Some(Resource::Epoll) => Ok(()),
        Some(_) => Err(EINVAL),
        None => Err(EBADF),
    }
}

fn control(emu: &mut Emu, call: LinuxSyscall) {
    let [epfd, op, fd, ..] = call.args(emu);
    let result = match validate(emu, epfd as u32) {
        Err(errno) => errno,
        Ok(()) if emu.linux_fds().resource(fd as u32).is_none() => EBADF,
        Ok(()) if emu.linux_fds().same_description(epfd as u32, fd as u32) => EINVAL,
        Ok(()) => 0,
    };
    log_red!(
        emu,
        "linux epoll_ctl epfd={epfd} op={op} fd={fd} result={}",
        result as i64
    );
    call.set_return(emu, result);
}

fn wait(emu: &mut Emu, call: LinuxSyscall) {
    let epfd = call.args(emu)[0] as u32;
    let result = match validate(emu, epfd) {
        Err(errno) => errno,
        Ok(()) => {
            yield_current(emu);
            0
        }
    };
    log_red!(emu, "linux epoll_wait epfd={epfd} result={}", result as i64);
    call.set_return(emu, result);
}
