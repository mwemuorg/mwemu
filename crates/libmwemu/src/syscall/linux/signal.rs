//! Linux signal registration and queries. Signal delivery is not modeled.

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{EFAULT, EINVAL, ENOMEM, EPERM, ESRCH};
use crate::syscall::linux::constants::system::*;
use crate::syscall::linux::thread;
use crate::threading::context::SignalStack;
use crate::threading::process::SignalAction;

const UNBLOCKABLE: u64 = (1 << (SIGKILL - 1)) | (1 << (SIGSTOP - 1));
const SIGNAL_COUNT: u32 = u64::BITS;

fn on_signal_stack(stack: SignalStack, sp: u64) -> bool {
    stack.flags & SS_AUTODISARM == 0 && sp > stack.pointer && sp - stack.pointer <= stack.size
}

fn read_stack(emu: &Emu, call: LinuxSyscall, address: u64) -> Result<SignalStack, u64> {
    let word = call.word_size();
    if !call.accessible(emu, address, word * 3, Permission::READ) {
        return Err(EFAULT);
    }
    Ok(SignalStack {
        pointer: call.read_word(emu, address).ok_or(EFAULT)?,
        flags: emu.maps.read_dword(address + word as u64).ok_or(EFAULT)?,
        size: call
            .read_word(emu, address + (word * 2) as u64)
            .ok_or(EFAULT)?,
    })
}

fn update_stack(emu: &mut Emu, call: LinuxSyscall, input: u64, output: u64) -> Result<(), u64> {
    let old = emu.current_thread().signal_stack;
    let on_stack = on_signal_stack(old, emu.sp());
    if input != 0 {
        let mut next = read_stack(emu, call, input)?;
        if on_stack {
            return Err(EPERM);
        }
        let minimum = if call.arch == Arch::Aarch64 {
            MINSIGSTKSZ_AARCH64
        } else {
            MINSIGSTKSZ
        };
        match next.flags & !SS_AUTODISARM {
            SS_DISABLE => {
                next.pointer = 0;
                next.size = 0;
            }
            0 | SS_ONSTACK if next.size >= minimum => {}
            0 | SS_ONSTACK => return Err(ENOMEM),
            _ => return Err(EINVAL),
        }
        emu.current_thread_mut().signal_stack = next;
    }
    if output != 0 {
        let flags = (old.flags & SS_AUTODISARM)
            | if old.size == 0 {
                SS_DISABLE
            } else if on_stack {
                SS_ONSTACK
            } else {
                0
            };
        let word = call.word_size();
        let mut bytes = [0; 3 * size_of::<u64>()];
        bytes[..word].copy_from_slice(&old.pointer.to_le_bytes()[..word]);
        bytes[word..word + 4].copy_from_slice(&flags.to_le_bytes());
        bytes[2 * word..3 * word].copy_from_slice(&old.size.to_le_bytes()[..word]);
        // A fault copying old_ss does not undo a successful installation.
        if !call.accessible(emu, output, 3 * word, Permission::WRITE)
            || !emu.maps.write_bytes(output, &bytes[..3 * word])
        {
            return Err(EFAULT);
        }
    }
    Ok(())
}

pub(super) fn sigaltstack(emu: &mut Emu, call: LinuxSyscall) {
    let [input, output, ..] = call.args(emu);
    let result = update_stack(emu, call, input, output);
    log_red!(
        emu,
        "linux sigaltstack ss={input:#x} old_ss={output:#x} result={result:?}"
    );
    call.set_status(emu, result);
}

pub(super) fn sigprocmask(emu: &mut Emu, call: LinuxSyscall) {
    let [how, input, output, size, ..] = call.args(emu);
    let previous = emu.current_thread().linux.signal_mask;
    if size != SIGSET_SIZE {
        call.set_return(emu, EINVAL);
        return;
    }
    if input != 0 {
        let Some(mask) = emu.maps.read_qword(input) else {
            call.set_return(emu, EFAULT);
            return;
        };
        let next = match how as u32 {
            SIG_BLOCK => previous | mask,
            SIG_UNBLOCK => previous & !mask,
            SIG_SETMASK => mask,
            _ => {
                call.set_return(emu, EINVAL);
                return;
            }
        };
        emu.current_thread_mut().linux.signal_mask = next & !UNBLOCKABLE;
    }
    let result = if output != 0 && !emu.maps.write_qword(output, previous) {
        EFAULT
    } else {
        0
    };
    call.set_return(emu, result);
}

pub(super) fn sigaction(emu: &mut Emu, call: LinuxSyscall) {
    let [signal, input, output, size, ..] = call.args(emu);
    let signal = signal as u32;
    if size != SIGSET_SIZE
        || !(1..=SIGNAL_COUNT).contains(&signal)
        || (input != 0 && matches!(signal, SIGKILL | SIGSTOP))
    {
        call.set_return(emu, EINVAL);
        return;
    }
    let width = call.word_size();
    let action_size = 3 * width + SIGSET_SIZE as usize;
    let previous = emu
        .processes
        .linux
        .signal_actions
        .get(&signal)
        .copied()
        .unwrap_or_default();
    if input != 0 {
        if !call.accessible(emu, input, action_size, Permission::READ) {
            call.set_return(emu, EFAULT);
            return;
        }
        let mut action = SignalAction::default();
        for (i, word) in [&mut action.handler, &mut action.flags, &mut action.restorer]
            .into_iter()
            .enumerate()
        {
            let Some(value) = call.read_word(emu, input + (i * width) as u64) else {
                call.set_return(emu, EFAULT);
                return;
            };
            *word = value;
        }
        let Some(mask) = emu.maps.read_qword(input + (3 * width) as u64) else {
            call.set_return(emu, EFAULT);
            return;
        };
        action.mask = mask & !UNBLOCKABLE;
        emu.processes.linux.signal_actions.insert(signal, action);
    }

    if output != 0 {
        if !call.accessible(emu, output, action_size, Permission::WRITE) {
            call.set_return(emu, EFAULT);
            return;
        }
        for (i, value) in [previous.handler, previous.flags, previous.restorer]
            .into_iter()
            .enumerate()
        {
            if !call.write_word(emu, output + (i * width) as u64, value) {
                call.set_return(emu, EFAULT);
                return;
            }
        }
        if !emu
            .maps
            .write_qword(output + (3 * width) as u64, previous.mask)
        {
            call.set_return(emu, EFAULT);
            return;
        }
    }
    call.set_return(emu, 0);
}

pub(super) fn kill_thread(emu: &mut Emu, call: LinuxSyscall, group: bool) {
    let [a, b, c, ..] = call.args(emu);
    let (pid, tid, signal) = if group {
        (a, b, c)
    } else {
        (emu.processes.pid, a, b)
    };
    let result = if tid as i32 <= 0 || pid as i32 <= 0 || signal as u32 > SIGNAL_COUNT {
        EINVAL
    } else if pid != emu.processes.pid || thread::find(emu, tid).is_none() {
        ESRCH
    } else {
        0
    };
    log_red!(
        emu,
        "linux thread signal pid={pid} tid={tid} signal={signal} result={}",
        result as i64
    );
    call.set_return(emu, result);
}
