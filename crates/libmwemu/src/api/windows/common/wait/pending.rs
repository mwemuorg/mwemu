//! Suspend a Windows wait after consuming the call frame. Only the result is
//! outstanding when the scheduler makes the caller runnable again.

use serde::{Deserialize, Serialize};

use super::{State, WaitError, apc, deadline};
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::winapi::common::{completion, process, threads};
use crate::winapi::libraries::kernel32::sync::reacquire_srw;
use crate::winapi::libraries::user32::dialogs::ModalDialog;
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
    Child { pid: u32, thread: bool },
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
        let thread = emu.handle_management.thread_handle(handle);
        if let Some(child) = emu
            .handle_management
            .child_for_handle(handle, thread.is_some())
        {
            let access = thread
                .map(|(_, access)| access)
                .or_else(|| emu.handle_management.process_access(handle));
            if !access.is_some_and(|access| {
                access & (SYNCHRONIZE | GENERIC_EXECUTE | GENERIC_ALL | MAXIMUM_ALLOWED) != 0
            }) {
                return Err(WaitError::Win(ERROR_ACCESS_DENIED));
            }
            return Ok(Self::Child {
                pid: child.pid,
                thread: thread.is_some(),
            });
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
            Self::Child { pid, .. } => emu
                .handle_management
                .child(pid)
                .map(|child| child.exit_code.is_some())
                .ok_or(WaitError::Win(ERROR_INVALID_HANDLE)),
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
    Address {
        address: u64,
        order: u64,
    },
    Remove(completion::RemoveRequest),
    Dialog {
        dialog: ModalDialog,
        ready: bool,
    },
    Condition {
        address: u64,
        lock: u64,
        shared: bool,
        order: u64,
        notified: bool,
    },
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

    pub(crate) fn ready_to_resume(&self) -> bool {
        matches!(self.action, Action::Dialog { ready: true, .. })
    }

    fn next_deadline(&self, emu: &Emu, owner: u64) -> Option<u64> {
        if matches!(self.action, Action::Dialog { .. }) {
            return emu.user_timers.guest_deadline(owner, &emu.guest_windows);
        }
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
            // Polls and waits already satisfied by another target must not run a child.
            if let Some(pid) = self.targets.iter().find_map(|target| match target {
                Target::Child { pid, .. } if runnable_child(emu, *pid) => Some(*pid),
                Target::Completion(port) => emu
                    .handle_management
                    .completions
                    .members(*port)
                    .find(|pid| runnable_child(emu, *pid)),
                _ => None,
            }) {
                if !process::run_child(emu, pid) {
                    return Err(WaitError::WouldBlock);
                }
                if self.end.is_some_and(|end| end < emu.tick as u64) {
                    return Ok(Some(WAIT_TIMEOUT));
                }
                continue;
            }
            if can_suspend(emu) {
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
    let order = next_order(emu);
    PendingWait::new(emu, timeout, false, Action::Address { address, order }).begin(emu)
}

fn next_order(emu: &Emu) -> u64 {
    emu.threads
        .iter()
        .filter_map(
            |thread| match thread.windows.pending_wait.as_ref()?.action {
                Action::Address { order, .. } | Action::Condition { order, .. } => Some(order),
                _ => None,
            },
        )
        .max()
        .map_or(0, |last| last.saturating_add(1))
}

pub(crate) fn sleep_condition(
    emu: &mut Emu,
    address: u64,
    lock: u64,
    shared: bool,
    timeout: Option<u64>,
) -> Result<Option<u64>, WaitError> {
    let action = Action::Condition {
        address,
        lock,
        shared,
        order: next_order(emu),
        notified: false,
    };
    PendingWait::new(emu, timeout, false, action).begin(emu)
}

pub(crate) fn wake_condition(emu: &mut Emu, address: u64, all: bool) {
    let now = emu.tick as u64;
    let matching = emu.threads.iter_mut().filter_map(|thread| {
        let wait = thread.windows.pending_wait.as_deref_mut()?;
        if thread.exit_value.is_some() || wait.end.is_some_and(|end| end <= now) {
            return None;
        }
        match wait.action {
            Action::Condition {
                address: key,
                order,
                notified: false,
                ..
            } if key == address => Some((order, wait)),
            _ => None,
        }
    });
    let notify = |wait: &mut PendingWait| {
        if let Action::Condition { notified, .. } = &mut wait.action {
            *notified = true;
            wait.end = None;
        }
    };
    if all {
        for (_, wait) in matching {
            notify(wait);
        }
    } else if let Some((_, wait)) = matching.min_by_key(|(order, _)| *order) {
        notify(wait);
    }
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

fn runnable_child(emu: &Emu, pid: u32) -> bool {
    emu.handle_management
        .child(pid)
        .is_some_and(|child| child.exit_code.is_none() && child.suspend_count == 0)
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

pub(crate) fn can_suspend(emu: &Emu) -> bool {
    emu.cfg.enable_threading
        // A second suspended host frame would require another owner.
        && emu.call_depth <= 1
        && emu
            .threads
            .iter()
            .any(|t| t.id != emu.current_thread().id && t.exit_value.is_none())
}

pub(crate) fn suspend_dialog(emu: &mut Emu, dialog: ModalDialog) {
    let wait = PendingWait::new(
        emu,
        None,
        false,
        Action::Dialog {
            dialog,
            ready: false,
        },
    );
    emu.current_thread_mut().windows.pending_wait = Some(Box::new(wait));
}

// Guest callbacks may run only after the scheduler selected the owning thread.
pub(crate) fn resume_dialog(emu: &mut Emu) {
    let slot = &mut emu.current_thread_mut().windows.pending_wait;
    if let Some(wait) = slot.take_if(|wait| wait.ready_to_resume())
        && let Action::Dialog { dialog, .. } = wait.action
        && let Some(result) = dialog.resume(emu)
    {
        WinApi(Stdcall).set_return(emu, result);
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
        let Some(mut wait) = emu.threads[i].windows.pending_wait.take() else {
            continue;
        };
        if emu.threads[i].exit_value.is_some() {
            continue;
        }
        if let Action::Dialog { dialog, ready } = &mut wait.action {
            *ready = dialog.ready(emu, emu.threads[i].id);
            emu.threads[i].windows.pending_wait = Some(wait);
            continue;
        }
        emu.current_thread_id = i;
        // A notification or expiry ends the condition wait, but the caller
        // cannot resume until it owns the SRW lock again.
        if let Action::Condition {
            lock,
            shared,
            notified,
            ..
        } = wait.action
        {
            let expired = wait.end.is_some_and(|end| end <= emu.tick as u64);
            if !notified && !expired {
                emu.threads[i].windows.pending_wait = Some(wait);
                continue;
            }
            let result = match reacquire_srw(emu, lock, shared) {
                Ok(false) => {
                    emu.threads[i].windows.pending_wait = Some(wait);
                    continue;
                }
                Ok(true) if notified => 1,
                Ok(true) => {
                    emu.set_last_error(ERROR_TIMEOUT);
                    0
                }
                Err(error) => {
                    emu.set_last_error(error);
                    0
                }
            };
            WinApi(Stdcall).set_return(emu, result);
            continue;
        }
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
