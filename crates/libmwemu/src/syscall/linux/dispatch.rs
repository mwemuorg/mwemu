//! Decode the trap once. All Linux gateways use the same hook and fallback order.

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::arch::Arch::{Aarch64, X86, X86_64};
use crate::emu::Emu;
use crate::syscall::linux::constants::errors::ENOSYS;
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::process::Wait;
use crate::syscall::linux::time::Timespec;
use crate::syscall::linux::{
    self, files, io, mappings, net, poll, process, signal, thread, time, tls32,
};

pub(crate) fn gateway(emu: &mut Emu, call: LinuxSyscall) {
    let nr = call.number(emu);
    if emu.resume_due_linux_process() {
        return;
    }
    emu.select_linux_descriptors(emu.current_thread().linux.files);
    if !emu.call_syscall_hook(nr) {
        return;
    }
    if emu.cfg.trace_calls {
        let name = syscall_name(call, nr);
        log_red!(
            emu,
            "linux {:?} syscall {name} number={nr} pc={:#x}",
            call.arch,
            emu.pc()
        );
    }
    Operation::resolve(call.arch, nr).invoke(emu, call, nr);
}

enum Operation {
    File(files::Op),
    Socket(u32),
    Handler(fn(&mut Emu, LinuxSyscall)),
    Unknown,
}

impl Operation {
    fn invoke(self, emu: &mut Emu, call: LinuxSyscall, nr: u64) {
        match self {
            Self::File(op) => {
                if !files::invoke(emu, call, op) {
                    unsupported(emu, call, nr);
                }
            }
            Self::Socket(op) => net::invoke(emu, call, op),
            Self::Handler(handler) => handler(emu, call),
            Self::Unknown => unsupported(emu, call, nr),
        }
    }

    fn resolve(arch: Arch, nr: u64) -> Self {
        match (arch, nr) {
            (X86, NR32_IOCTL) | (X86_64, NR64_IOCTL) | (Aarch64, NRA64_IOCTL) => {
                Self::Handler(io::ioctl)
            }
            (X86, NR32_VFORK) | (X86_64, NR64_VFORK) => Self::Handler(process::vfork),
            (X86, NR32_FORK) | (X86_64, NR64_FORK) => Self::Handler(process::fork),
            (X86, NR32_CLONE) | (X86_64, NR64_CLONE) | (Aarch64, NRA64_CLONE) => {
                Self::Handler(process::clone_process)
            }
            (X86, NR32_CLONE3) | (X86_64, NR64_CLONE3) | (Aarch64, NRA64_CLONE3) => {
                Self::Handler(process::clone3)
            }
            (X86, NR32_EXIT) | (X86_64, NR64_EXIT) | (Aarch64, NRA64_EXIT) => {
                Self::Handler(|emu, call| thread::exit(emu, call, false))
            }
            (X86, NR32_EXIT_GROUP) | (X86_64, NR64_EXIT_GROUP) | (Aarch64, NRA64_EXIT_GROUP) => {
                Self::Handler(|emu, call| thread::exit(emu, call, true))
            }
            (X86, NR32_WAITPID) => {
                Self::Handler(|emu, call| process::wait_child(emu, call, Wait::Pid))
            }
            (X86, NR32_WAIT4) | (X86_64, NR64_WAIT4) | (Aarch64, NRA64_WAIT4) => {
                Self::Handler(|emu, call| process::wait_child(emu, call, Wait::Wait4))
            }
            (X86, NR32_WAITID) | (X86_64, NR64_WAITID) | (Aarch64, NRA64_WAITID) => {
                Self::Handler(|emu, call| process::wait_child(emu, call, Wait::Id))
            }
            (X86, NR32_GETPID) | (X86_64, NR64_GETPID) | (Aarch64, NRA64_GETPID) => {
                Self::Handler(linux::getpid)
            }
            (X86, NR32_GETPPID) | (X86_64, NR64_GETPPID) | (Aarch64, NRA64_GETPPID) => {
                Self::Handler(linux::getppid)
            }
            (X86, NR32_GETTID) | (X86_64, NR64_GETTID) | (Aarch64, NRA64_GETTID) => {
                Self::Handler(linux::gettid)
            }
            (X86, NR32_SET_TID_ADDRESS)
            | (X86_64, NR64_SET_TID_ADDRESS)
            | (Aarch64, NRA64_SET_TID_ADDRESS) => Self::Handler(linux::set_tid_address),
            (X86, NR32_SCHED_YIELD) | (X86_64, NR64_SCHED_YIELD) | (Aarch64, NRA64_SCHED_YIELD) => {
                Self::Handler(thread::sched_yield)
            }
            (X86, NR32_SCHED_GETAFFINITY)
            | (X86_64, NR64_SCHED_GETAFFINITY)
            | (Aarch64, NRA64_SCHED_GETAFFINITY) => Self::Handler(thread::sched_getaffinity),
            (X86, NR32_FUTEX)
            | (X86_64, NR64_FUTEX)
            | (Aarch64, NRA64_FUTEX)
            | (X86, NR32_FUTEX_TIME64) => Self::Handler(thread::futex),
            (X86, NR32_SET_ROBUST_LIST)
            | (X86_64, NR64_SET_ROBUST_LIST)
            | (Aarch64, NRA64_SET_ROBUST_LIST) => Self::Handler(thread::set_robust_list),
            (X86, NR32_GET_ROBUST_LIST)
            | (X86_64, NR64_GET_ROBUST_LIST)
            | (Aarch64, NRA64_GET_ROBUST_LIST) => Self::Handler(thread::get_robust_list),
            (X86, NR32_SET_THREAD_AREA) => {
                Self::Handler(|emu, call| tls32::thread_area(emu, call, false))
            }
            (X86, NR32_GET_THREAD_AREA) => {
                Self::Handler(|emu, call| tls32::thread_area(emu, call, true))
            }
            (X86, NR32_PRCTL) | (X86_64, NR64_PRCTL) | (Aarch64, NRA64_PRCTL) => {
                Self::Handler(thread::prctl)
            }
            (X86, NR32_ARCH_PRCTL) | (X86_64, NR64_ARCH_PRCTL) => Self::Handler(thread::arch_prctl),
            (X86, NR32_PRLIMIT64) | (X86_64, NR64_PRLIMIT64) | (Aarch64, NRA64_PRLIMIT64) => {
                Self::Handler(process::prlimit64)
            }
            (X86, NR32_SIGALTSTACK) | (X86_64, NR64_SIGALTSTACK) | (Aarch64, NRA64_SIGALTSTACK) => {
                Self::Handler(signal::sigaltstack)
            }
            (X86, NR32_RT_SIGPROCMASK)
            | (X86_64, NR64_RT_SIGPROCMASK)
            | (Aarch64, NRA64_RT_SIGPROCMASK) => Self::Handler(signal::sigprocmask),
            (X86, NR32_RT_SIGACTION)
            | (X86_64, NR64_RT_SIGACTION)
            | (Aarch64, NRA64_RT_SIGACTION) => Self::Handler(signal::sigaction),
            (X86, NR32_TKILL) | (X86_64, NR64_TKILL) | (Aarch64, NRA64_TKILL) => {
                Self::Handler(|emu, call| signal::kill_thread(emu, call, false))
            }
            (X86, NR32_TGKILL) | (X86_64, NR64_TGKILL) | (Aarch64, NRA64_TGKILL) => {
                Self::Handler(|emu, call| signal::kill_thread(emu, call, true))
            }
            (X86, NR32_OLD_MMAP) => Self::Handler(mappings::old_mmap),
            (X86, NR32_MMAP2) | (X86_64, NR64_MMAP) | (Aarch64, NRA64_MMAP) => {
                Self::Handler(mappings::mmap)
            }
            (X86, NR32_MSYNC) | (X86_64, NR64_MSYNC) | (Aarch64, NRA64_MSYNC) => {
                Self::Handler(mappings::msync)
            }
            (X86, NR32_MUNMAP) | (X86_64, NR64_MUNMAP) | (Aarch64, NRA64_MUNMAP) => {
                Self::Handler(mappings::munmap)
            }
            (X86, NR32_MPROTECT) | (X86_64, NR64_MPROTECT) | (Aarch64, NRA64_MPROTECT) => {
                Self::Handler(mappings::mprotect)
            }
            (X86, NR32_BRK) => Self::Handler(mappings::brk32),
            (X86_64, NR64_BRK) | (Aarch64, NRA64_BRK) => Self::Handler(mappings::brk64),
            (X86, NR32_NANOSLEEP) | (X86_64, NR64_NANOSLEEP) | (Aarch64, NRA64_NANOSLEEP) => {
                Self::Handler(time::nanosleep)
            }
            (X86, NR32_CLOCK_NANOSLEEP)
            | (X86_64, NR64_CLOCK_NANOSLEEP)
            | (Aarch64, NRA64_CLOCK_NANOSLEEP) => Self::Handler(|emu, call| {
                time::clock_nanosleep(emu, call, Timespec::native(call.arch))
            }),
            (X86, NR32_CLOCK_NANOSLEEP_TIME64) => {
                Self::Handler(|emu, call| time::clock_nanosleep(emu, call, Timespec::Time64))
            }
            (X86, NR32_GETTIMEOFDAY)
            | (X86_64, NR64_GETTIMEOFDAY)
            | (Aarch64, NRA64_GETTIMEOFDAY) => Self::Handler(|emu, call| {
                time::gettimeofday(emu, call, Timespec::native(call.arch))
            }),
            (X86, NR32_CLOCK_GETTIME)
            | (X86_64, NR64_CLOCK_GETTIME)
            | (Aarch64, NRA64_CLOCK_GETTIME) => Self::Handler(|emu, call| {
                time::clock_gettime(emu, call, Timespec::native(call.arch))
            }),
            (X86, NR32_CLOCK_GETTIME64) => {
                Self::Handler(|emu, call| time::clock_gettime(emu, call, Timespec::Time64))
            }
            (X86, NR32_CLOCK_GETRES)
            | (X86_64, NR64_CLOCK_GETRES)
            | (Aarch64, NRA64_CLOCK_GETRES) => Self::Handler(|emu, call| {
                time::clock_getres(emu, call, Timespec::native(call.arch))
            }),
            (X86, NR32_CLOCK_GETRES_TIME64) => {
                Self::Handler(|emu, call| time::clock_getres(emu, call, Timespec::Time64))
            }
            (X86, NR32_TIME) | (X86_64, NR64_TIME) => Self::Handler(time::time),
            (X86, NR32_GETRANDOM) | (X86_64, NR64_GETRANDOM) | (Aarch64, NRA64_GETRANDOM) => {
                Self::Handler(linux::getrandom)
            }
            (X86, NR32_UNAME) | (X86_64, NR64_UNAME) | (Aarch64, NRA64_UNAME) => {
                Self::Handler(linux::uname)
            }
            (
                X86,
                NR32_GETUID | NR32_GETEUID | NR32_GETGID | NR32_GETEGID | NR32_GETUID32
                | NR32_GETEUID32 | NR32_GETGID32 | NR32_GETEGID32,
            )
            | (X86_64, NR64_GETUID | NR64_GETEUID | NR64_GETGID | NR64_GETEGID)
            | (Aarch64, NRA64_GETUID | NRA64_GETEUID | NRA64_GETGID | NRA64_GETEGID) => {
                Self::Handler(linux::get_identity)
            }
            (X86, NR32_GETRESUID | NR32_GETRESGID) => {
                Self::Handler(|emu, call| linux::get_res_ids(emu, call, true))
            }
            (X86, NR32_GETRESUID32 | NR32_GETRESGID32)
            | (X86_64, NR64_GETRESUID | NR64_GETRESGID)
            | (Aarch64, NRA64_GETRESUID | NRA64_GETRESGID) => {
                Self::Handler(|emu, call| linux::get_res_ids(emu, call, false))
            }
            (X86, NR32_GETGROUPS) => Self::Handler(|emu, call| linux::get_groups(emu, call, true)),
            (X86, NR32_GETGROUPS32) | (X86_64, NR64_GETGROUPS) | (Aarch64, NRA64_GETGROUPS) => {
                Self::Handler(|emu, call| linux::get_groups(emu, call, false))
            }

            (X86, NR32_EPOLL_CREATE) | (X86_64, NR64_EPOLL_CREATE) => {
                Self::Handler(|emu, call| poll::create(emu, call, false))
            }
            (X86, NR32_EPOLL_CREATE1)
            | (X86_64, NR64_EPOLL_CREATE1)
            | (Aarch64, NRA64_EPOLL_CREATE1) => {
                Self::Handler(|emu, call| poll::create(emu, call, true))
            }
            (X86, NR32_EPOLL_CTL) | (X86_64, NR64_EPOLL_CTL) | (Aarch64, NRA64_EPOLL_CTL) => {
                Self::Handler(poll::control)
            }
            (X86, NR32_EPOLL_WAIT | NR32_EPOLL_PWAIT | NR32_EPOLL_PWAIT2)
            | (X86_64, NR64_EPOLL_WAIT | NR64_EPOLL_PWAIT | NR64_EPOLL_PWAIT2)
            | (Aarch64, NRA64_EPOLL_PWAIT | NRA64_EPOLL_PWAIT2) => Self::Handler(poll::wait),
            (X86, NR32_EVENTFD) | (X86_64, NR64_EVENTFD) => {
                Self::Handler(|emu, call| io::eventfd(emu, call, false))
            }
            (X86, NR32_EVENTFD2) | (X86_64, NR64_EVENTFD2) | (Aarch64, NRA64_EVENTFD2) => {
                Self::Handler(|emu, call| io::eventfd(emu, call, true))
            }
            (X86, NR32_PIPE) | (X86_64, NR64_PIPE) => {
                Self::Handler(|emu, call| io::pipe(emu, call, false))
            }
            (X86, NR32_PIPE2) | (X86_64, NR64_PIPE2) | (Aarch64, NRA64_PIPE2) => {
                Self::Handler(|emu, call| io::pipe(emu, call, true))
            }
            (X86, NR32_SOCKETCALL) => Self::Handler(net::socketcall),
            (X86, NR32_SOCKET) | (X86_64, NR64_SOCKET) | (Aarch64, NRA64_SOCKET) => {
                Self::Socket(SYS_SOCKET)
            }
            (X86, NR32_BIND) | (X86_64, NR64_BIND) | (Aarch64, NRA64_BIND) => {
                Self::Socket(SYS_BIND)
            }
            (X86, NR32_CONNECT) | (X86_64, NR64_CONNECT) | (Aarch64, NRA64_CONNECT) => {
                Self::Socket(SYS_CONNECT)
            }
            (X86, NR32_LISTEN) | (X86_64, NR64_LISTEN) | (Aarch64, NRA64_LISTEN) => {
                Self::Socket(SYS_LISTEN)
            }
            (X86_64, NR64_ACCEPT) | (Aarch64, NRA64_ACCEPT) => Self::Socket(SYS_ACCEPT),
            (X86, NR32_GETSOCKNAME) | (X86_64, NR64_GETSOCKNAME) | (Aarch64, NRA64_GETSOCKNAME) => {
                Self::Socket(SYS_GETSOCKNAME)
            }
            (X86, NR32_GETPEERNAME) | (X86_64, NR64_GETPEERNAME) | (Aarch64, NRA64_GETPEERNAME) => {
                Self::Socket(SYS_GETPEERNAME)
            }
            (X86, NR32_SOCKETPAIR) | (X86_64, NR64_SOCKETPAIR) | (Aarch64, NRA64_SOCKETPAIR) => {
                Self::Socket(SYS_SOCKETPAIR)
            }
            (X86, NR32_SENDTO) | (X86_64, NR64_SENDTO) | (Aarch64, NRA64_SENDTO) => {
                Self::Socket(SYS_SENDTO)
            }
            (X86, NR32_RECVFROM) | (X86_64, NR64_RECVFROM) | (Aarch64, NRA64_RECVFROM) => {
                Self::Socket(SYS_RECVFROM)
            }
            (X86, NR32_SHUTDOWN) | (X86_64, NR64_SHUTDOWN) | (Aarch64, NRA64_SHUTDOWN) => {
                Self::Socket(SYS_SHUTDOWN)
            }
            (X86, NR32_SETSOCKOPT) | (X86_64, NR64_SETSOCKOPT) | (Aarch64, NRA64_SETSOCKOPT) => {
                Self::Socket(SYS_SETSOCKOPT)
            }
            (X86, NR32_GETSOCKOPT) | (X86_64, NR64_GETSOCKOPT) | (Aarch64, NRA64_GETSOCKOPT) => {
                Self::Socket(SYS_GETSOCKOPT)
            }
            (X86, NR32_SENDMSG) | (X86_64, NR64_SENDMSG) | (Aarch64, NRA64_SENDMSG) => {
                Self::Socket(SYS_SENDMSG)
            }
            (X86, NR32_RECVMSG) | (X86_64, NR64_RECVMSG) | (Aarch64, NRA64_RECVMSG) => {
                Self::Socket(SYS_RECVMSG)
            }
            (X86, NR32_ACCEPT4) | (X86_64, NR64_ACCEPT4) | (Aarch64, NRA64_ACCEPT4) => {
                Self::Socket(SYS_ACCEPT4)
            }
            (X86, NR32_RECVMMSG) | (X86_64, NR64_RECVMMSG) | (Aarch64, NRA64_RECVMMSG) => {
                Self::Socket(SYS_RECVMMSG)
            }
            (X86, NR32_SENDMMSG) | (X86_64, NR64_SENDMMSG) | (Aarch64, NRA64_SENDMMSG) => {
                Self::Socket(SYS_SENDMMSG)
            }
            _ => files::operation(arch, nr).map_or(Self::Unknown, Self::File),
        }
    }
}

fn syscall_name(call: LinuxSyscall, nr: u64) -> &'static str {
    match call.arch {
        X86 => i386_syscall_name(nr),
        X86_64 => x86_64_syscall_name(nr),
        Aarch64 => aarch64_syscall_name(nr),
    }
    .unwrap_or("unknown")
}

fn unsupported(emu: &mut Emu, call: LinuxSyscall, nr: u64) {
    let name = syscall_name(call, nr);
    log_red!(
        emu,
        "linux {:?} syscall {name} number={nr} unsupported",
        call.arch
    );
    call.set_return(emu, ENOSYS);
}
