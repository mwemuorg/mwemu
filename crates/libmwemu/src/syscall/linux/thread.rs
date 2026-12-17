//! Linux thread scheduling, synchronization and per-thread state.

use serde::{Deserialize, Serialize};

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EAGAIN, EFAULT, EINVAL, ENODEV, ENOSYS, ESRCH};
use crate::syscall::linux::constants::system::*;
use crate::syscall::linux::{current_tid, live_threads, process, yield_current};
use crate::threading::process::exit_status;

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
const FUTEX_PRIVATE_FLAG: u64 = 128;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const PR_SET_NAME: u64 = 15;
const PR_GET_NAME: u64 = 16;
const TASK_COMM_LEN: usize = 16;

// A vfork parent sleeps on a synthetic key until its child exits or execs.
pub(super) const VFORK_WAIT_KEY: u64 = 0xffff_ffff_0000_0000;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(crate) struct LinuxThreadState {
    pub files: u64,
    pub signal_mask: u64,
    pub robust_list: u64,
    pub futex_mask: u32,
    name: [u8; TASK_COMM_LEN],
}

pub(super) fn find(emu: &Emu, tid: u64) -> Option<usize> {
    if tid == 0 {
        return Some(emu.current_thread_id);
    }
    emu.threads.iter().enumerate().position(|(index, t)| {
        let id = if index == 0 { emu.processes.pid } else { t.id };
        !t.suspended && id == tid
    })
}

/// Wake up to `max` threads blocked on `uaddr`; returns how many woke.
fn wake_waiters(emu: &mut Emu, uaddr: u64, max: u64, mask: u32) -> u64 {
    let mut woken = 0;
    for thread in emu.threads.iter_mut() {
        if woken == max {
            break;
        }
        if thread.blocked_on_cs == Some(uaddr)
            && (thread.linux.futex_mask == 0 || thread.linux.futex_mask & mask != 0)
        {
            thread.linux.futex_mask = 0;
            thread.blocked_on_cs = None;
            thread.wake_tick = 0;
            woken += 1;
        }
    }
    woken
}

/// End the current thread. A CLONE_CHILD_CLEARTID / set_tid_address word is
/// zeroed and its futex waiters woken (how pthread_join and Go's thread
/// teardown learn the thread is gone), and a vfork parent is released.
pub(super) fn retire_current_thread(emu: &mut Emu, status: u64) {
    let tid = current_tid(emu);
    let clear = emu.threads[emu.current_thread_id].clear_child_tid;
    if clear != 0 {
        emu.maps.write_dword(clear, 0);
        wake_waiters(emu, clear, u64::MAX, u32::MAX);
    }
    if wake_waiters(emu, VFORK_WAIT_KEY | tid, u64::MAX, u32::MAX) != 0 {
        emu.processes
            .record_completed_child(tid, exit_status(status));
    }
    emu.threads[emu.current_thread_id].suspended = true;
    if let Some(next) = emu.threads.iter().find(|t| !t.suspended) {
        emu.select_linux_descriptors(next.linux.files);
    }
}

/// Identify the parent parked by CLONE_VFORK before replacing the child image.
pub(crate) fn vfork_parent(emu: &Emu) -> Option<(usize, u64)> {
    let tid = current_tid(emu);
    let key = VFORK_WAIT_KEY | tid;
    let index = emu
        .threads
        .iter()
        .position(|t| t.blocked_on_cs == Some(key))?;
    Some((index, tid))
}

pub(super) fn exit(emu: &mut Emu, call: LinuxSyscall, group: bool) {
    if vfork_parent(emu).is_some() || (!group && live_threads(emu) > 1) {
        let [status, ..] = call.args(emu);
        retire_current_thread(emu, status);
    } else {
        process::exit(emu, call);
    }
}

pub(super) fn sched_yield(emu: &mut Emu, call: LinuxSyscall) {
    yield_current(emu);
    call.set_return(emu, 0);
}

pub(super) fn sched_getaffinity(emu: &mut Emu, call: LinuxSyscall) {
    let [tid, len, mask, ..] = call.args(emu);
    let len = len as u32 as usize;
    let width = call.word_size();
    let result = if len == 0 || !len.is_multiple_of(width) {
        EINVAL
    } else if find(emu, tid).is_none() {
        ESRCH
    } else if !call.accessible(emu, mask, width, Permission::WRITE)
        || !call.write_word(emu, mask, 1)
    {
        EFAULT
    } else {
        width as u64
    };
    call.set_return(emu, result);
}

pub(super) fn futex(emu: &mut Emu, call: LinuxSyscall) {
    let [address, operation, value, timeout, _, bits] = call.args(emu);
    let op = (operation as u32 as u64) & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
    let mask = if matches!(op, FUTEX_WAIT_BITSET | FUTEX_WAKE_BITSET) {
        bits as u32
    } else {
        u32::MAX
    };
    let word = size_of::<u32>();
    let result = if !address.is_multiple_of(word as u64) || mask == 0 {
        EINVAL
    } else if !call.accessible(emu, address, word, Permission::READ) {
        EFAULT
    } else {
        match op {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => match emu.maps.read_dword(address) {
                None => EFAULT,
                Some(current) if current != value as u32 => EAGAIN,
                Some(_) => {
                    // A timed wait or a lone runnable guest may wake spuriously.
                    // Only the guest owns the lock word.
                    if timeout != 0 || live_threads(emu) <= 1 {
                        yield_current(emu);
                    } else {
                        let thread = emu.current_thread_mut();
                        thread.blocked_on_cs = Some(address);
                        thread.linux.futex_mask = mask;
                    }
                    0
                }
            },
            FUTEX_WAKE | FUTEX_WAKE_BITSET => wake_waiters(emu, address, value as u32 as u64, mask),
            _ => ENOSYS,
        }
    };
    log_red!(
        emu,
        "linux futex address={address:#x} operation={operation:#x} value={value} result={}",
        result as i64
    );
    call.set_return(emu, result);
}

pub(super) fn set_robust_list(emu: &mut Emu, call: LinuxSyscall) {
    let [head, len, ..] = call.args(emu);
    if len != (3 * call.word_size()) as u64 {
        call.set_return(emu, EINVAL);
        return;
    }
    emu.current_thread_mut().linux.robust_list = head;
    call.set_return(emu, 0);
}

pub(super) fn get_robust_list(emu: &mut Emu, call: LinuxSyscall) {
    let [tid, head, len, ..] = call.args(emu);
    let Some(index) = find(emu, tid) else {
        call.set_return(emu, ESRCH);
        return;
    };
    let word = call.word_size();
    let list = emu.threads[index].linux.robust_list;
    let result = if [head, len]
        .iter()
        .all(|&p| call.accessible(emu, p, word, Permission::WRITE))
        && call.write_word(emu, len, (3 * word) as u64)
        && call.write_word(emu, head, list)
    {
        0
    } else {
        EFAULT
    };
    call.set_return(emu, result);
}

pub(super) fn prctl(emu: &mut Emu, call: LinuxSyscall) {
    let [option, address, ..] = call.args(emu);
    let result = match option {
        PR_SET_NAME => {
            let mut name = [0; TASK_COMM_LEN];
            for (i, byte) in name[..TASK_COMM_LEN - 1].iter_mut().enumerate() {
                let Some(ch) = address
                    .checked_add(i as u64)
                    .and_then(|ptr| emu.maps.read_byte(ptr))
                else {
                    call.set_return(emu, EFAULT);
                    return;
                };
                if ch == 0 {
                    break;
                }
                *byte = ch;
            }
            emu.current_thread_mut().linux.name = name;
            0
        }
        PR_GET_NAME => {
            let name = emu.current_thread().linux.name;
            if call.accessible(emu, address, name.len(), Permission::WRITE)
                && emu.maps.write_bytes(address, &name)
            {
                0
            } else {
                EFAULT
            }
        }
        _ => EINVAL,
    };
    call.set_return(emu, result);
}

pub(super) fn arch_prctl(emu: &mut Emu, call: LinuxSyscall) {
    let [code, addr, ..] = call.args(emu);
    let result = match code {
        // The emulated CPU allows CPUID and does not implement CPUID faulting.
        ARCH_GET_CPUID => 1,
        ARCH_SET_CPUID => ENODEV,
        _ if call.arch == Arch::X86 => EINVAL,
        ARCH_SET_FS => {
            emu.regs_mut().fs = addr;
            0
        }
        ARCH_SET_GS => {
            emu.regs_mut().gs = addr;
            0
        }
        ARCH_GET_FS | ARCH_GET_GS => {
            let value = if code == ARCH_GET_FS {
                emu.regs().fs
            } else {
                emu.regs().gs
            };
            if call.accessible(emu, addr, size_of::<u64>(), Permission::WRITE)
                && emu.maps.write_qword(addr, value)
            {
                0
            } else {
                EFAULT
            }
        }
        _ => EINVAL,
    };
    call.set_return(emu, result);
}
