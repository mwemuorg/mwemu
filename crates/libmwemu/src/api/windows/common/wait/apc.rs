//! Ordinary APCs require an alertable wait. Special APCs run on return to guest code.

use std::mem;

use serde::{Deserialize, Serialize};

use super::{State, return_win};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::windows::Continuation;
use crate::arch::Arch;
use crate::arch::aarch64::context::ContextArm64;
use crate::context::context64::Context64;
use crate::emu::Emu;
use crate::exception::unwind64;
use crate::winapi::common::threads;
use crate::winapi::policy::{callback_failed, invoke_callback};
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::CONTEXT_FULL;
use crate::windows::constants::process::*;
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
    Win32Ex { data: u64, flags: u32 },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct TimerApc {
    pub(super) timer: u64,
    pub(super) owner: u64,
    pub(super) routine: u64,
    pub(super) context: u64,
}

fn enqueue(emu: &mut Emu, handle: u64, apc: UserApc) -> Result<usize, u64> {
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
    Ok(index)
}

pub(crate) fn queue(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let [routine, thread, data] = call.args(emu)?;
    let flags = if extended {
        call.arg_u32(emu, 3)?
    } else {
        QUEUE_USER_APC_FLAGS_NONE
    };
    log_api!(
        emu,
        "routine={routine:#x} thread={thread:#x} data={data:#x} flags={flags:#x}"
    );
    if flags & !(QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC | QUEUE_USER_APC_CALLBACK_DATA_CONTEXT) != 0
    {
        return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
    }
    if flags != QUEUE_USER_APC_FLAGS_NONE && !emu.cfg.arch.is_64bits() {
        return Ok(ApiExit::Unsupported);
    }
    let args = if extended {
        ApcArguments::Win32Ex { data, flags }
    } else {
        ApcArguments::Win32(data)
    };
    let apc = UserApc {
        routine,
        args,
        timer: None,
    };
    let special = apc.special();
    let target = enqueue(emu, thread, apc);
    if special && target == Ok(emu.current_thread_id) {
        // Capture the completed API return, including its result register.
        return Ok(ApiExit::resume(Some(1), Continuation::DeliverApcs));
    }
    return_win(emu, target.map(|_| 1), 0)
}

pub(crate) fn queue_nt(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [thread, routine, context, status, reserved] = call.args(emu)?;
    let status = match enqueue(
        emu,
        thread,
        UserApc {
            timer: None,
            routine,
            args: ApcArguments::Native([context, status, reserved]),
        },
    ) {
        Ok(_) => STATUS_SUCCESS,
        Err(ERROR_ACCESS_DENIED) => STATUS_ACCESS_DENIED,
        Err(ERROR_GEN_FAILURE) => STATUS_THREAD_IS_TERMINATING,
        Err(ERROR_INVALID_PARAMETER) => STATUS_INVALID_PARAMETER,
        Err(_) => STATUS_INVALID_HANDLE,
    };
    log_api!(
        emu,
        "thread={thread:#x} routine={routine:#x} context={context:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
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

const CALLBACK_DATA_SIZE: u64 = 4 * size_of::<u64>() as u64;
const CONTEXT_POINTER: u64 = size_of::<u64>() as u64;
const STACK_ALIGNMENT: u64 = 16;

fn callback_frame(emu: &mut Emu, data: u64) -> Option<(u64, u64)> {
    let size = match emu.cfg.arch {
        Arch::Aarch64 => ContextArm64::SIZE,
        Arch::X86_64 => Context64::GUEST_SIZE,
        Arch::X86 => return None,
    };
    let length = size + CALLBACK_DATA_SIZE;
    let base = emu.sp().checked_sub(length)? & !(STACK_ALIGNMENT - 1);
    let context = base + CALLBACK_DATA_SIZE;
    if !emu.maps.fill_range(base, 0, length as usize)
        || !emu.maps.write_qword(base, data)
        || !emu.maps.write_qword(base + CONTEXT_POINTER, context)
    {
        return None;
    }
    if emu.cfg.is_aarch64() {
        let regs = *emu.regs_aarch64();
        ContextArm64::capture(&mut emu.maps, context, &regs).then_some(())?;
    } else {
        unwind64::capture_context(emu, context, emu.pc()).ok()?;
        emu.maps
            .write_dword(context + Context64::FLAGS_OFFSET, CONTEXT_FULL)
            .then_some(())?;
    }
    Some((base, context))
}

impl UserApc {
    fn special(&self) -> bool {
        matches!(self.args, ApcArguments::Win32Ex { flags, .. }
            if flags & QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC != 0)
    }

    fn origin(&self) -> (&'static str, &'static str) {
        match self.args {
            ApcArguments::Win32(_) => ("kernel32", "QueueUserAPC"),
            ApcArguments::Win32Ex { .. } => ("kernel32", "QueueUserAPC2"),
            ApcArguments::Native(_) => ("ntdll", "KiUserApcDispatcher"),
        }
    }

    fn invoke(&self, emu: &mut Emu, frame: Option<u64>) -> Option<u64> {
        let (library, name) = self.origin();
        match self.args {
            ApcArguments::Win32(data) | ApcArguments::Win32Ex { data, .. } => {
                if let Some(base) = frame {
                    emu.set_sp(base);
                }
                invoke_callback(emu, library, name, self.routine, [frame.unwrap_or(data)])
            }
            ApcArguments::Native(args) => invoke_callback(emu, library, name, self.routine, args),
        }
    }

    fn run(&self, emu: &mut Emu) -> Option<()> {
        let frame = match self.args {
            ApcArguments::Win32Ex { data, flags }
                if flags & QUEUE_USER_APC_CALLBACK_DATA_CONTEXT != 0 =>
            {
                Some(callback_frame(emu, data)?)
            }
            _ => None,
        };
        let parameter = frame.map(|(base, _)| base);
        let context = frame.map(|(_, address)| address);
        if emu.cfg.is_aarch64() {
            let regs = *emu.regs_aarch64();
            self.invoke(emu, parameter)?;
            *emu.regs_aarch64_mut() = match context {
                Some(address) => ContextArm64::restore(&emu.maps, address, regs)?,
                None => regs,
            };
        } else {
            let regs = *emu.regs();
            let flags = *emu.flags_ref();
            let eflags = emu.eflags().clone();
            let fpu = emu.fpu().clone();
            self.invoke(emu, parameter)?;
            *emu.regs_mut() = regs;
            *emu.flags_mut() = flags;
            *emu.eflags_mut() = eflags;
            *emu.fpu_mut() = fpu;
            if let Some(address) = context {
                let parts = emu.maps.read_dword(address + Context64::FLAGS_OFFSET)?;
                unwind64::restore_context_parts(emu, address, parts).ok()?;
            }
        }
        Some(())
    }
}

pub(crate) fn deliver(emu: &mut Emu) -> bool {
    let alertable = mem::take(&mut emu.current_thread_mut().windows.deliver_apcs);
    loop {
        let pending = &mut emu.current_thread_mut().windows.apcs;
        // A non-alertable return must not drain the ordinary queue.
        let next = if alertable {
            pending.pop_front()
        } else {
            pending
                .iter()
                .position(UserApc::special)
                .and_then(|i| pending.remove(i))
        };
        let Some(apc) = next else { return true };
        if apc.run(emu).is_none() {
            let (library, name) = apc.origin();
            callback_failed(emu, library, name);
            return false;
        }
    }
}
