//! Decode the trap once. All Linux gateways use the same hook and fallback order.

use crate::api::abi::unix::LinuxSyscall;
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
    if files::dispatch(emu, call, nr)
        || poll::dispatch(emu, call, nr)
        || net::dispatch(emu, call, nr)
    {
        return;
    }

    match (call.arch, nr) {
        (X86, NR32_IOCTL) | (X86_64, NR64_IOCTL) | (Aarch64, NRA64_IOCTL) => io::ioctl(emu, call),

        (X86, NR32_VFORK) | (X86_64, NR64_VFORK) => process::vfork(emu, call),
        (X86, NR32_FORK) | (X86_64, NR64_FORK) => process::fork(emu, call),
        (X86, NR32_CLONE) | (X86_64, NR64_CLONE) | (Aarch64, NRA64_CLONE) => {
            process::clone_process(emu, call)
        }
        (X86, NR32_CLONE3) | (X86_64, NR64_CLONE3) | (Aarch64, NRA64_CLONE3) => {
            process::clone3(emu, call)
        }
        (X86, NR32_EXIT) | (X86_64, NR64_EXIT) | (Aarch64, NRA64_EXIT) => {
            thread::exit(emu, call, false)
        }
        (X86, NR32_EXIT_GROUP) | (X86_64, NR64_EXIT_GROUP) | (Aarch64, NRA64_EXIT_GROUP) => {
            thread::exit(emu, call, true)
        }
        (X86, NR32_WAITPID) => process::wait_child(emu, call, Wait::Pid),
        (X86, NR32_WAIT4) | (X86_64, NR64_WAIT4) | (Aarch64, NRA64_WAIT4) => {
            process::wait_child(emu, call, Wait::Wait4)
        }
        (X86, NR32_WAITID) | (X86_64, NR64_WAITID) | (Aarch64, NRA64_WAITID) => {
            process::wait_child(emu, call, Wait::Id)
        }
        (X86, NR32_GETPID) | (X86_64, NR64_GETPID) | (Aarch64, NRA64_GETPID) => {
            linux::getpid(emu, call)
        }
        (X86, NR32_GETPPID) | (X86_64, NR64_GETPPID) | (Aarch64, NRA64_GETPPID) => {
            linux::getppid(emu, call)
        }
        (X86, NR32_GETTID) | (X86_64, NR64_GETTID) | (Aarch64, NRA64_GETTID) => {
            linux::gettid(emu, call)
        }
        (X86, NR32_SET_TID_ADDRESS)
        | (X86_64, NR64_SET_TID_ADDRESS)
        | (Aarch64, NRA64_SET_TID_ADDRESS) => linux::set_tid_address(emu, call),
        (X86, NR32_SCHED_YIELD) | (X86_64, NR64_SCHED_YIELD) | (Aarch64, NRA64_SCHED_YIELD) => {
            thread::sched_yield(emu, call)
        }
        (X86, NR32_SCHED_GETAFFINITY)
        | (X86_64, NR64_SCHED_GETAFFINITY)
        | (Aarch64, NRA64_SCHED_GETAFFINITY) => thread::sched_getaffinity(emu, call),
        (X86, NR32_FUTEX)
        | (X86_64, NR64_FUTEX)
        | (Aarch64, NRA64_FUTEX)
        | (X86, NR32_FUTEX_TIME64) => thread::futex(emu, call),
        (X86, NR32_SET_ROBUST_LIST)
        | (X86_64, NR64_SET_ROBUST_LIST)
        | (Aarch64, NRA64_SET_ROBUST_LIST) => thread::set_robust_list(emu, call),
        (X86, NR32_GET_ROBUST_LIST)
        | (X86_64, NR64_GET_ROBUST_LIST)
        | (Aarch64, NRA64_GET_ROBUST_LIST) => thread::get_robust_list(emu, call),
        (X86, NR32_SET_THREAD_AREA) => tls32::thread_area(emu, call, false),
        (X86, NR32_GET_THREAD_AREA) => tls32::thread_area(emu, call, true),
        (X86, NR32_PRCTL) | (X86_64, NR64_PRCTL) | (Aarch64, NRA64_PRCTL) => {
            thread::prctl(emu, call)
        }
        (X86, NR32_ARCH_PRCTL) | (X86_64, NR64_ARCH_PRCTL) => thread::arch_prctl(emu, call),
        (X86, NR32_PRLIMIT64) | (X86_64, NR64_PRLIMIT64) | (Aarch64, NRA64_PRLIMIT64) => {
            process::prlimit64(emu, call)
        }

        (X86, NR32_SIGALTSTACK) | (X86_64, NR64_SIGALTSTACK) | (Aarch64, NRA64_SIGALTSTACK) => {
            signal::sigaltstack(emu, call)
        }
        (X86, NR32_RT_SIGPROCMASK)
        | (X86_64, NR64_RT_SIGPROCMASK)
        | (Aarch64, NRA64_RT_SIGPROCMASK) => signal::sigprocmask(emu, call),
        (X86, NR32_RT_SIGACTION) | (X86_64, NR64_RT_SIGACTION) | (Aarch64, NRA64_RT_SIGACTION) => {
            signal::sigaction(emu, call)
        }
        (X86, NR32_TKILL) | (X86_64, NR64_TKILL) | (Aarch64, NRA64_TKILL) => {
            signal::kill_thread(emu, call, false)
        }
        (X86, NR32_TGKILL) | (X86_64, NR64_TGKILL) | (Aarch64, NRA64_TGKILL) => {
            signal::kill_thread(emu, call, true)
        }

        (X86, NR32_OLD_MMAP) => mappings::old_mmap(emu, call),
        (X86, NR32_MMAP2) | (X86_64, NR64_MMAP) | (Aarch64, NRA64_MMAP) => {
            mappings::mmap(emu, call)
        }
        (X86, NR32_MSYNC) | (X86_64, NR64_MSYNC) | (Aarch64, NRA64_MSYNC) => {
            mappings::msync(emu, call)
        }
        (X86, NR32_MUNMAP) | (X86_64, NR64_MUNMAP) | (Aarch64, NRA64_MUNMAP) => {
            mappings::munmap(emu, call)
        }
        (X86, NR32_MPROTECT) | (X86_64, NR64_MPROTECT) | (Aarch64, NRA64_MPROTECT) => {
            mappings::mprotect(emu, call)
        }
        (X86, NR32_BRK) => mappings::brk32(emu, call),
        (X86_64, NR64_BRK) | (Aarch64, NRA64_BRK) => mappings::brk64(emu, call),

        (X86, NR32_NANOSLEEP) | (X86_64, NR64_NANOSLEEP) | (Aarch64, NRA64_NANOSLEEP) => {
            time::nanosleep(emu, call)
        }
        (X86, NR32_CLOCK_NANOSLEEP)
        | (X86_64, NR64_CLOCK_NANOSLEEP)
        | (Aarch64, NRA64_CLOCK_NANOSLEEP) => {
            time::clock_nanosleep(emu, call, Timespec::native(call.arch))
        }
        (X86, NR32_CLOCK_NANOSLEEP_TIME64) => time::clock_nanosleep(emu, call, Timespec::Time64),
        (X86, NR32_GETTIMEOFDAY) | (X86_64, NR64_GETTIMEOFDAY) | (Aarch64, NRA64_GETTIMEOFDAY) => {
            time::gettimeofday(emu, call, Timespec::native(call.arch))
        }
        (X86, NR32_CLOCK_GETTIME)
        | (X86_64, NR64_CLOCK_GETTIME)
        | (Aarch64, NRA64_CLOCK_GETTIME) => {
            time::clock_gettime(emu, call, Timespec::native(call.arch))
        }
        (X86, NR32_CLOCK_GETTIME64) => time::clock_gettime(emu, call, Timespec::Time64),
        (X86, NR32_CLOCK_GETRES) | (X86_64, NR64_CLOCK_GETRES) | (Aarch64, NRA64_CLOCK_GETRES) => {
            time::clock_getres(emu, call, Timespec::native(call.arch))
        }
        (X86, NR32_CLOCK_GETRES_TIME64) => time::clock_getres(emu, call, Timespec::Time64),
        (X86, NR32_TIME) | (X86_64, NR64_TIME) => time::time(emu, call),

        (X86, NR32_GETRANDOM) | (X86_64, NR64_GETRANDOM) | (Aarch64, NRA64_GETRANDOM) => {
            linux::getrandom(emu, call)
        }
        (X86, NR32_UNAME) | (X86_64, NR64_UNAME) | (Aarch64, NRA64_UNAME) => {
            linux::uname(emu, call)
        }
        (
            X86,
            NR32_GETUID | NR32_GETEUID | NR32_GETGID | NR32_GETEGID | NR32_GETUID32
            | NR32_GETEUID32 | NR32_GETGID32 | NR32_GETEGID32,
        )
        | (X86_64, NR64_GETUID | NR64_GETEUID | NR64_GETGID | NR64_GETEGID)
        | (Aarch64, NRA64_GETUID | NRA64_GETEUID | NRA64_GETGID | NRA64_GETEGID) => {
            linux::get_identity(emu, call)
        }
        (X86, NR32_GETRESUID | NR32_GETRESGID) => linux::get_res_ids(emu, call, true),
        (X86, NR32_GETRESUID32 | NR32_GETRESGID32)
        | (X86_64, NR64_GETRESUID | NR64_GETRESGID)
        | (Aarch64, NRA64_GETRESUID | NRA64_GETRESGID) => linux::get_res_ids(emu, call, false),
        (X86, NR32_GETGROUPS) => linux::get_groups(emu, call, true),
        (X86, NR32_GETGROUPS32) | (X86_64, NR64_GETGROUPS) | (Aarch64, NRA64_GETGROUPS) => {
            linux::get_groups(emu, call, false)
        }
        _ => unsupported(emu, call, nr),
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
