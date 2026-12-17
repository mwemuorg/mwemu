use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::syscall::linux::constants::errors::{EFAULT, EINVAL};

pub mod constants;
mod dispatch;
pub mod files;
pub(crate) mod io;
pub(crate) mod mappings;
mod net;
mod poll;
pub(crate) mod process;
mod signal;
pub(crate) mod thread;
mod time;
pub(crate) mod tls32;

pub(crate) use dispatch::gateway;

// Keep the entry points used by the instruction handlers and library clients.
pub mod syscall32 {
    use super::{Arch, Emu, LinuxSyscall, dispatch};

    pub fn gateway(emu: &mut Emu) {
        dispatch::gateway(emu, LinuxSyscall::new(Arch::X86));
    }
}

pub mod syscall64 {
    use super::{Arch, Emu, LinuxSyscall, dispatch};

    pub fn gateway(emu: &mut Emu) {
        dispatch::gateway(emu, LinuxSyscall::new(Arch::X86_64));
    }
}

pub mod syscall_aarch64 {
    use super::{Arch, Emu, LinuxSyscall, dispatch};

    pub fn gateway(emu: &mut Emu) {
        dispatch::gateway(emu, LinuxSyscall::new(Arch::Aarch64));
    }
}

pub(crate) fn current_tid(emu: &Emu) -> u64 {
    if emu.current_thread_id == 0 {
        emu.processes.pid
    } else {
        emu.threads[emu.current_thread_id].id
    }
}

fn getpid(emu: &mut Emu, call: LinuxSyscall) {
    log_red!(emu, "linux getpid pid={}", emu.processes.pid);
    call.set_return(emu, emu.processes.pid);
}

fn getppid(emu: &mut Emu, call: LinuxSyscall) {
    log_red!(emu, "linux getppid ppid={}", emu.processes.ppid);
    call.set_return(emu, emu.processes.ppid);
}

fn gettid(emu: &mut Emu, call: LinuxSyscall) {
    let tid = current_tid(emu);
    log_red!(emu, "linux gettid tid={tid}");
    call.set_return(emu, tid);
}

fn set_tid_address(emu: &mut Emu, call: LinuxSyscall) {
    let address = call.args(emu)[0];
    let tid = current_tid(emu);
    emu.threads[emu.current_thread_id].clear_child_tid = address;
    log_red!(emu, "linux set_tid_address address={address:#x} tid={tid}");
    call.set_return(emu, tid);
}

fn uname(emu: &mut Emu, call: LinuxSyscall) {
    const FIELD_SIZE: usize = 65;
    let [address, ..] = call.args(emu);
    let fields = match emu.cfg.arch {
        Arch::Aarch64 => ["Linux", "mwemu", "5.15.0", "#1 SMP", "aarch64", "(none)"],
        arch => {
            let machine = if arch == Arch::X86 { "i686" } else { "x86_64" };
            [
                "Linux",
                "saturn",
                "5.10.0-23-amd64",
                "#1 SMP Debian 5.10.179-1 (2023-05-12)",
                machine,
                "(none)",
            ]
        }
    };
    let mut data = [0; FIELD_SIZE * 6];
    let (slots, _) = data.as_chunks_mut::<FIELD_SIZE>();
    for (field, slot) in fields.iter().zip(slots) {
        slot[..field.len()].copy_from_slice(field.as_bytes());
    }
    let ok = address != 0
        && emu.maps.validate_write_range(address, data.len() as u64)
        && emu.maps.write_bytes(address, &data);
    log_red!(emu, "linux uname address={address:#x}");
    call.set_return(emu, if ok { 0 } else { EFAULT });
}

fn getrandom(emu: &mut Emu, call: LinuxSyscall) {
    const GRND_NONBLOCK: u32 = 1;
    const GRND_RANDOM: u32 = 2;
    const GRND_INSECURE: u32 = 4;
    let [address, size, flags, ..] = call.args(emu);
    let flags = flags as u32;
    let incompatible = GRND_RANDOM | GRND_INSECURE;
    let result =
        if flags & !(GRND_NONBLOCK | incompatible) != 0 || flags & incompatible == incompatible {
            EINVAL
        } else if emu.fill_random(address, size) {
            size
        } else {
            EFAULT
        };
    log_red!(emu, "linux getrandom({address:#x}, {size}, {flags:#x})");
    call.set_return(emu, result);
}

pub(crate) const GUEST_ID: u32 = 1000;

fn get_identity(emu: &mut Emu, call: LinuxSyscall) {
    call.set_return(emu, GUEST_ID as u64);
}

fn get_res_ids(emu: &mut Emu, call: LinuxSyscall, legacy: bool) {
    let [real, effective, saved, ..] = call.args(emu);
    let bytes = GUEST_ID.to_le_bytes();
    let id = if legacy {
        &bytes[..size_of::<u16>()]
    } else {
        &bytes
    };
    let ok = [real, effective, saved]
        .into_iter()
        .all(|address| address != 0 && emu.maps.write_bytes(address, id));
    call.set_return(emu, if ok { 0 } else { EFAULT });
}

fn get_groups(emu: &mut Emu, call: LinuxSyscall, legacy: bool) {
    let [size, out, ..] = call.args(emu);
    let bytes = GUEST_ID.to_le_bytes();
    let id = if legacy {
        &bytes[..size_of::<u16>()]
    } else {
        &bytes
    };
    let result = match size as i32 {
        n if n < 0 => EINVAL,
        0 => 1,
        _ if out != 0 && emu.maps.write_bytes(out, id) => 1,
        _ => EFAULT,
    };
    call.set_return(emu, result);
}

/// Threads still able to run or be woken (an exited thread stays in the
/// vector, suspended, because the scheduler indexes by position).
fn live_threads(emu: &Emu) -> usize {
    emu.threads.iter().filter(|t| !t.suspended).count()
}

/// Park the current thread until all others are blocked or sleeping, then
/// let it run again: the emulator's tick only advances when nothing else is
/// runnable, so this is "lowest priority", which is what a yield, a sleep or
/// a timed wait want from a scheduler without real time.
fn yield_current(emu: &mut Emu) {
    if live_threads(emu) > 1 {
        let tick = emu.tick;
        emu.threads[emu.current_thread_id].wake_tick = tick.saturating_add(1);
    }
}
