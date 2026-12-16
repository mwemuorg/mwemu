//! Normal user APCs run on the target thread when it enters an alertable wait.

use serde::{Deserialize, Serialize};

use super::{State, return_win};
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::winapi::common::threads;
use crate::winapi::policy::{api_try, invoke_callback};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::THREAD_SET_CONTEXT;
use crate::windows::constants::security::{GENERIC_ALL, GENERIC_WRITE, MAXIMUM_ALLOWED};
use crate::windows::time::guest_file_time;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct UserApc {
    routine: u64,
    args: ApcArguments,
    timer: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
enum ApcArguments {
    Win32(u64),
    Native([u64; 3]),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct TimerApc {
    pub(super) timer: u64,
    pub(super) owner: u64,
    pub(super) routine: u64,
    pub(super) context: u64,
}

fn enqueue(emu: &mut Emu, handle: u64, apc: UserApc) -> Result<(), u64> {
    let index = threads::thread_index(emu, handle).ok_or(ERROR_INVALID_HANDLE)?;
    if emu
        .handle_management
        .thread_handle(handle)
        .is_some_and(|(_, access)| {
            access & (THREAD_SET_CONTEXT | GENERIC_ALL | GENERIC_WRITE | MAXIMUM_ALLOWED) == 0
        })
    {
        return Err(ERROR_ACCESS_DENIED);
    }
    if emu.threads[index].exit_value.is_some() {
        return Err(ERROR_GEN_FAILURE);
    }
    if apc.routine == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    emu.threads[index].windows.apcs.push_back(apc);
    Ok(())
}

pub(super) fn queue(emu: &mut Emu, library: &str) {
    let call = WinApi(Stdcall);
    let [routine, thread, data] = api_try!(emu, call.args(emu));
    let result = enqueue(
        emu,
        thread,
        UserApc {
            timer: None,
            routine,
            args: ApcArguments::Win32(data),
        },
    );
    log_red!(
        emu,
        "{library}!QueueUserAPC routine={routine:#x} thread={thread:#x} data={data:#x}"
    );
    return_win(emu, 3, result.map(|()| 1), 0);
}

pub(super) fn queue_nt(emu: &mut Emu, api: &str, call: WindowsAbi) {
    let [thread, routine, context, status, reserved] = api_try!(emu, call.args(emu));
    let status = match enqueue(
        emu,
        thread,
        UserApc {
            timer: None,
            routine,
            args: ApcArguments::Native([context, status, reserved]),
        },
    ) {
        Ok(()) => STATUS_SUCCESS,
        Err(ERROR_ACCESS_DENIED) => STATUS_ACCESS_DENIED,
        Err(ERROR_GEN_FAILURE) => STATUS_THREAD_IS_TERMINATING,
        Err(ERROR_INVALID_PARAMETER) => STATUS_INVALID_PARAMETER,
        Err(_) => STATUS_INVALID_HANDLE,
    };
    log_red!(
        emu,
        "ntdll!{api} thread={thread:#x} routine={routine:#x} context={context:#x} => {status:#x}"
    );
    call.set_return(emu, status);
    call.cleanup_args(emu, 5);
}

pub(super) fn next_deadline(emu: &Emu, owner: u64) -> Option<u64> {
    emu.handle_management
        .waitables()
        .filter_map(|obj| {
            if let State::Timer(timer) | State::Timer2(timer) = &obj.state
                && timer.apc.is_some_and(|apc| apc.owner == owner)
            {
                timer.deadline
            } else {
                None
            }
        })
        .min()
}

pub(super) fn cancel_timer(emu: &mut Emu, id: u64) {
    for thread in &mut emu.threads {
        thread.windows.apcs.retain(|apc| apc.timer != Some(id));
    }
}

pub(super) fn poll_timers(emu: &mut Emu) {
    let now = emu.tick as u64;
    let time = guest_file_time(emu);
    for object in emu.handle_management.waitables_mut() {
        let (State::Timer(timer) | State::Timer2(timer)) = &mut object.state else {
            continue;
        };
        let Some(apc) = timer.apc else {
            continue;
        };
        if timer.deadline.is_none_or(|due| due > now) {
            continue;
        }
        timer.fire(now);
        if let Some(thread) = emu
            .threads
            .iter_mut()
            .find(|t| t.id == apc.owner && t.exit_value.is_none())
            && !thread
                .windows
                .apcs
                .iter()
                .any(|entry| entry.timer == Some(apc.timer))
        {
            thread.windows.apcs.push_back(UserApc {
                timer: Some(apc.timer),
                routine: apc.routine,
                args: ApcArguments::Native([
                    apc.context,
                    time & u32::MAX as u64,
                    time >> u32::BITS,
                ]),
            });
        }
    }
}

pub(crate) fn deliver(emu: &mut Emu) -> bool {
    if !emu.current_thread().windows.deliver_apcs {
        return true;
    }
    emu.current_thread_mut().windows.deliver_apcs = false;
    while let Some(apc) = emu.current_thread_mut().windows.apcs.pop_front() {
        let regs = *emu.regs();
        let flags = *emu.flags_ref();
        let eflags = emu.eflags().clone();
        let fpu = emu.fpu().clone();
        let result = match apc.args {
            ApcArguments::Win32(data) => {
                invoke_callback(emu, "kernel32", "QueueUserAPC", apc.routine, [data])
            }
            ApcArguments::Native(args) => {
                invoke_callback(emu, "ntdll", "KiUserApcDispatcher", apc.routine, args)
            }
        };
        if result.is_none() {
            return false;
        }
        *emu.regs_mut() = regs;
        *emu.flags_mut() = flags;
        *emu.eflags_mut() = eflags;
        *emu.fpu_mut() = fpu;
    }
    true
}
