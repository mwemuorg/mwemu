//! Suspend a Windows wait after consuming the call frame. Only the result is
//! outstanding when the scheduler makes the caller runnable again.

use serde::{Deserialize, Serialize};

use super::{State, WaitError, apc, deadline};
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::winapi::common::{completion, process, threads};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_EXECUTE, MAXIMUM_ALLOWED, SYNCHRONIZE,
};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Target {
    Object(u64),
    Thread(usize),
    Process,
    Completion(u64),
}

impl Target {
    fn resolve(emu: &Emu, handle: u64) -> Result<Self, WaitError> {
        if let Some((id, access)) = emu.handle_management.waitable_handle(handle) {
            if access & (SYNCHRONIZE | GENERIC_EXECUTE | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
                return Err(WaitError::Win(ERROR_ACCESS_DENIED));
            }
            return Ok(Self::Object(id));
        }
        if emu.handle_management.native_object(handle) == Some(NativeObject::IoCompletion) {
            return Ok(Self::Completion(handle));
        }
        if let Some(index) = threads::thread_index(emu, handle) {
            if emu
                .handle_management
                .thread_handle(handle)
                .is_some_and(|(_, access)| {
                    access & (SYNCHRONIZE | GENERIC_EXECUTE | GENERIC_ALL | MAXIMUM_ALLOWED) == 0
                })
            {
                return Err(WaitError::Win(ERROR_ACCESS_DENIED));
            }
            return Ok(Self::Thread(index));
        }
        if process::query_current_process(emu, handle) {
            return Ok(Self::Process);
        }
        Err(WaitError::Win(ERROR_INVALID_HANDLE))
    }

    fn ready(self, emu: &mut Emu, tid: u64) -> Result<bool, WaitError> {
        match self {
            Self::Process => Ok(false),
            Self::Thread(index) => emu
                .threads
                .get(index)
                .map(|thread| thread.exit_value.is_some())
                .ok_or(WaitError::Win(ERROR_INVALID_HANDLE)),
            Self::Completion(port) => {
                if emu.handle_management.native_object(port) != Some(NativeObject::IoCompletion) {
                    return Err(WaitError::Win(ERROR_INVALID_HANDLE));
                }
                Ok(completion::ready(emu, port))
            }
            Self::Object(id) => {
                let object = emu
                    .handle_management
                    .waitable(id)
                    .ok_or(WaitError::Win(ERROR_INVALID_HANDLE))?;
                if let State::Mutex {
                    owner: Some(owner), ..
                } = object.state
                    && !emu
                        .threads
                        .iter()
                        .any(|thread| thread.id == owner && thread.exit_value.is_none())
                {
                    return Ok(true);
                }
                Ok(object.state.ready(tid, emu.tick as u64))
            }
        }
    }

    fn acquire(self, emu: &mut Emu, tid: u64) -> bool {
        let Self::Object(id) = self else {
            return false;
        };
        let Some(object) = emu.handle_management.waitable(id) else {
            return false;
        };
        // A ready mutex owned by someone else was abandoned on thread exit.
        let abandoned =
            matches!(object.state, State::Mutex { owner: Some(owner), .. } if owner != tid);
        if abandoned {
            object.state = State::Mutex {
                owner: None,
                depth: 0,
            };
        }
        object.state.acquire(tid);
        abandoned
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum Action {
    Objects,
    Sleep,
    Address { address: u64, order: u64 },
    Remove(completion::RemoveRequest),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PendingWait {
    targets: Vec<Target>,
    all: bool,
    alertable: bool,
    end: Option<u64>,
    action: Action,
}

impl PendingWait {
    fn new(emu: &Emu, timeout: Option<u64>, alertable: bool, action: Action) -> Self {
        Self {
            targets: Vec::new(),
            all: false,
            alertable,
            end: timeout.map(|ms| (emu.tick as u64).saturating_add(ms)),
            action,
        }
    }

    fn next_deadline(&self, emu: &Emu, owner: u64) -> Option<u64> {
        let mut next = self.end;
        for target in &self.targets {
            let at = match *target {
                Target::Object(id) => deadline(emu, id),
                Target::Completion(_) => completion::next_deadline(emu),
                _ => None,
            };
            if let Some(at) = at
                && at > emu.tick as u64
            {
                next = Some(next.map_or(at, |end| end.min(at)));
            }
        }
        if self.alertable
            && let Some(at) = apc::next_deadline(emu, owner)
        {
            next = Some(next.map_or(at, |end| end.min(at)));
        }
        next
    }

    fn check(&self, emu: &mut Emu) -> Result<Option<u64>, WaitError> {
        let completion_ready = matches!(self.action, Action::Remove(_))
            && matches!(self.targets.first(), Some(Target::Completion(port)) if completion::ready(emu, *port));
        if self.alertable && !completion_ready && !emu.current_thread().windows.apcs.is_empty() {
            emu.current_thread_mut().windows.deliver_apcs = true;
            return Ok(Some(WAIT_IO_COMPLETION));
        }
        let tid = emu.current_thread().id;
        let mut selected = None;
        for (index, &target) in self.targets.iter().enumerate() {
            if target.ready(emu, tid)? {
                selected.get_or_insert(index);
                if !self.all {
                    break;
                }
            } else if self.all {
                selected = None;
                break;
            }
        }
        if let Some(index) = selected {
            if let Action::Remove(request) = &self.action {
                return Ok(Some(completion::finish_remove(emu, request)));
            }
            // Wait-all must leave every object untouched until all are ready.
            let mut result = WAIT_OBJECT_0 + index as u64;
            for (i, &target) in self.targets.iter().enumerate() {
                if !self.all && i != index {
                    continue;
                }
                let abandoned = target.acquire(emu, tid);
                if abandoned && result < WAIT_ABANDONED_0 {
                    result = WAIT_ABANDONED_0 + i as u64;
                }
            }
            return Ok(Some(result));
        }
        if self.end.is_some_and(|end| end <= emu.tick as u64) {
            return Ok(Some(match self.action {
                Action::Sleep => STATUS_SUCCESS,
                _ => WAIT_TIMEOUT,
            }));
        }
        Ok(None)
    }

    fn begin(self, emu: &mut Emu) -> Result<Option<u64>, WaitError> {
        loop {
            apc::poll_timers(emu);
            if self
                .targets
                .iter()
                .any(|t| matches!(t, Target::Completion(_)))
            {
                completion::poll(emu);
            }
            if let Some(value) = self.check(emu)? {
                if !apc::deliver(emu) {
                    return Err(WaitError::Interrupted);
                }
                return Ok(Some(value));
            }
            let other_thread = emu
                .threads
                .iter()
                .any(|t| t.id != emu.current_thread().id && t.exit_value.is_none());
            if other_thread && emu.cfg.enable_threading && emu.call_depth == 0 {
                emu.current_thread_mut().windows.pending_wait = Some(Box::new(self));
                return Ok(None);
            }
            let Some(next) = self.next_deadline(emu, emu.current_thread().id) else {
                return Err(WaitError::WouldBlock);
            };
            if emu.cfg.short_circuit_sleep && self.end == Some(next) {
                return Ok(Some(if matches!(self.action, Action::Sleep) {
                    STATUS_SUCCESS
                } else {
                    WAIT_TIMEOUT
                }));
            }
            let next = usize::try_from(next).map_err(|_| WaitError::WouldBlock)?;
            if next <= emu.tick {
                return Err(WaitError::WouldBlock);
            }
            emu.advance_to_guest_tick(next);
        }
    }
}

pub(super) fn wait(
    emu: &mut Emu,
    handles: &[u64],
    all: bool,
    timeout: Option<u64>,
    alertable: bool,
) -> Result<Option<u64>, WaitError> {
    let mut request = PendingWait::new(emu, timeout, alertable, Action::Objects);
    request.all = all;
    for &handle in handles {
        let target = Target::resolve(emu, handle)?;
        if all && request.targets.contains(&target) {
            return Err(WaitError::Win(ERROR_INVALID_PARAMETER));
        }
        request.targets.push(target);
    }
    request.begin(emu)
}

pub(super) fn wait_on_address(
    emu: &mut Emu,
    address: u64,
    timeout: Option<u64>,
) -> Result<Option<u64>, WaitError> {
    let order = emu
        .threads
        .iter()
        .filter_map(
            |thread| match thread.windows.pending_wait.as_ref()?.action {
                Action::Address { order, .. } => Some(order),
                _ => None,
            },
        )
        .max()
        .map_or(0, |last| last.saturating_add(1));
    PendingWait::new(emu, timeout, false, Action::Address { address, order }).begin(emu)
}

pub(super) fn wake_address(emu: &mut Emu, address: u64, all: bool) {
    let mut matching = emu
        .threads
        .iter()
        .enumerate()
        .filter_map(
            |(index, thread)| match thread.windows.pending_wait.as_ref()?.action {
                Action::Address {
                    address: key,
                    order,
                } if address == key && thread.exit_value.is_none() => Some((order, index)),
                _ => None,
            },
        )
        .collect::<Vec<_>>();
    if !all && let Some(&first) = matching.iter().min() {
        matching.clear();
        matching.push(first);
    }
    let caller = emu.current_thread_id;
    for (_, index) in matching {
        emu.threads[index].windows.pending_wait = None;
        emu.current_thread_id = index;
        WinApi(Stdcall).set_return(emu, 1);
    }
    emu.current_thread_id = caller;
}

pub(crate) fn alertable_delay(
    emu: &mut Emu,
    timeout: Option<u64>,
) -> Result<Option<u64>, WaitError> {
    PendingWait::new(emu, timeout, true, Action::Sleep).begin(emu)
}

pub(crate) fn remove_completion(
    emu: &mut Emu,
    handle: u64,
    timeout: Option<u64>,
    alertable: bool,
    request: completion::RemoveRequest,
) -> Option<u64> {
    let mut wait = PendingWait::new(emu, timeout, alertable, Action::Remove(request));
    wait.targets.push(Target::Completion(handle));
    match wait.begin(emu) {
        Ok(status) => status,
        Err(WaitError::WouldBlock) => Some(STATUS_NOT_IMPLEMENTED),
        Err(WaitError::Win(_)) => Some(STATUS_INVALID_HANDLE),
        Err(WaitError::Interrupted) => None,
    }
}

pub(crate) fn next_deadline(emu: &Emu) -> Option<usize> {
    emu.threads
        .iter()
        .filter(|t| !t.suspended && t.exit_value.is_none())
        .filter_map(|t| t.windows.pending_wait.as_ref()?.next_deadline(emu, t.id))
        .filter_map(|due| usize::try_from(due).ok())
        .filter(|&due| due > emu.tick)
        .min()
}

pub(crate) fn poll(emu: &mut Emu) {
    if !emu
        .threads
        .iter()
        .any(|thread| thread.windows.pending_wait.is_some())
    {
        return;
    }
    apc::poll_timers(emu);
    completion::poll(emu);
    let active = emu.current_thread_id;
    for i in 0..emu.threads.len() {
        let Some(wait) = emu.threads[i].windows.pending_wait.take() else {
            continue;
        };
        if emu.threads[i].exit_value.is_some() {
            continue;
        }
        emu.current_thread_id = i;
        let result = match wait.check(emu) {
            Ok(Some(value)) => value,
            Ok(None) => {
                emu.threads[i].windows.pending_wait = Some(wait);
                continue;
            }
            Err(WaitError::Win(ERROR_INVALID_HANDLE))
                if matches!(wait.action, Action::Remove(_)) =>
            {
                WAIT_ABANDONED_0
            }
            Err(_) => STATUS_INVALID_HANDLE,
        };
        let result = match &wait.action {
            Action::Remove(request) => request.result(emu, result),
            Action::Address { .. } => {
                emu.set_last_error(ERROR_TIMEOUT);
                0
            }
            _ => result,
        };
        // The gateway already popped the arguments before this thread slept.
        WinApi(Stdcall).set_return(emu, result);
    }
    emu.current_thread_id = active;
}
