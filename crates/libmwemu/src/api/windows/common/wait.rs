use serde::{Deserialize, Serialize};

use crate::api::abi::windows::{ArgumentError, WindowsAbi};
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::dispatch_api;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::{completion, memory};
use crate::winapi::environment_store::Encoding;
use crate::winapi::libraries::kernel32::file_time::native_delay;
use crate::winapi::signatures::Layout;
use crate::windows::constants::errors::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_WRITE, MAXIMUM_ALLOWED, SYNCHRONIZE,
};
use crate::windows::constants::system::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, HIGH_MEMORY_RESOURCE_NOTIFICATION,
    LOW_MEMORY_RESOURCE_NOTIFICATION, TIMER_MODIFY_STATE, TIMER2_ATTRIBUTE_IR_TIMER,
    TIMER2_ATTRIBUTE_KNOWN_MASK, TIMER2_ATTRIBUTE_NOTIFICATION,
};
use crate::windows::constants::time::FILETIME_TICKS_PER_MILLISECOND;
use crate::windows::time::guest_file_time;

mod apc;
mod pending;

pub(crate) use apc::{UserApc, deliver as deliver_apcs};
use pending::wait;
pub(crate) use pending::{
    PendingWait, alertable_delay, can_suspend, next_deadline, poll, remove_completion,
    resume_dialog, sleep_condition, suspend_dialog, wake_condition,
};

const MAXIMUM_WAIT_OBJECTS: usize = 64;
const MANUAL_RESET: u32 = 1;
const INITIALLY_SIGNALED: u32 = 2;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WaitObject {
    pub(crate) name: Option<Vec<u16>>,
    state: State,
}

#[derive(Clone, Serialize, Deserialize)]
enum State {
    Event {
        manual: bool,
        signaled: bool,
        cng_notify: bool,
    },
    Mutex {
        owner: Option<u64>,
        depth: u32,
    },
    Semaphore {
        count: i32,
        limit: i32,
    },
    Timer(Timer),
    Timer2(Timer),
    MemoryNotification {
        high: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Timer {
    manual: bool,
    signaled: bool,
    deadline: Option<u64>,
    period: u64,
    apc: Option<apc::TimerApc>,
}

impl Timer {
    fn new(manual: bool) -> Self {
        Self {
            manual,
            signaled: false,
            deadline: None,
            period: 0,
            apc: None,
        }
    }

    fn arm(&mut self, deadline: u64, period: u64, apc: Option<apc::TimerApc>) {
        self.deadline = Some(deadline);
        self.period = period;
        self.apc = apc;
        self.signaled = false;
    }

    fn fire(&mut self, now: u64) {
        if let Some(due) = self.deadline
            && due <= now
        {
            self.signaled = true;
            self.deadline = if self.period == 0 {
                None
            } else {
                now.checked_add(self.period - (now - due) % self.period)
            };
        }
    }
}

impl WaitObject {
    pub(crate) fn set_event(&mut self, value: bool) -> bool {
        if let State::Event { signaled, .. } = &mut self.state {
            *signaled = value;
            true
        } else {
            false
        }
    }
}

impl State {
    fn ready(&mut self, tid: u64, now: u64) -> bool {
        match self {
            Self::Event { signaled, .. } => *signaled,
            Self::MemoryNotification { high } => *high,
            Self::Mutex { owner, .. } => owner.is_none_or(|id| id == tid),
            Self::Semaphore { count, .. } => *count > 0,
            Self::Timer(timer) | Self::Timer2(timer) => {
                timer.fire(now);
                timer.signaled
            }
        }
    }

    fn acquire(&mut self, tid: u64) {
        match self {
            Self::Event {
                manual: false,
                signaled,
                ..
            } => *signaled = false,
            Self::Timer(timer) | Self::Timer2(timer) if !timer.manual => timer.signaled = false,
            Self::Mutex { owner, depth } => {
                *owner = Some(tid);
                *depth = depth.saturating_add(1);
            }
            Self::Semaphore { count, .. } => *count -= 1,
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Event,
    Mutex,
    Semaphore,
    Timer,
    Timer2,
}
impl State {
    fn kind(&self) -> Kind {
        match self {
            Self::Event { .. } | Self::MemoryNotification { .. } => Kind::Event,
            Self::Mutex { .. } => Kind::Mutex,
            Self::Semaphore { .. } => Kind::Semaphore,
            Self::Timer(_) => Kind::Timer,
            Self::Timer2(_) => Kind::Timer2,
        }
    }
}

fn arguments(call: WindowsAbi, emu: &Emu, slots: usize) -> Result<Vec<u64>, ArgumentError> {
    (0..slots).map(|i| call.arg(emu, i)).collect()
}

fn return_win(emu: &mut Emu, result: Result<u64, u64>, failure: u64) -> ApiResult {
    let value = result.unwrap_or_else(|error| {
        emu.set_last_error(error);
        failure
    });
    Ok(ApiExit::Return(value))
}

fn object(
    emu: &mut Emu,
    name: Option<Vec<u16>>,
    kind: Kind,
    initial: Option<State>,
    access: u32,
    attributes: u32,
) -> Result<(u64, bool), u64> {
    let existing = name
        .as_ref()
        .and_then(|n| emu.handle_management.named_waitable(n));
    let id = if let Some(id) = existing {
        let obj = emu
            .handle_management
            .waitable(id)
            .ok_or(ERROR_INVALID_HANDLE)?;
        if obj.state.kind() != kind {
            return Err(ERROR_INVALID_HANDLE);
        }
        id
    } else {
        let state = initial.ok_or(ERROR_FILE_NOT_FOUND)?;
        emu.handle_management
            .create_waitable(WaitObject { name, state })
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)?
    };
    Ok((
        emu.handle_management.open_waitable(id, access, attributes),
        existing.is_some(),
    ))
}

struct ObjectArguments {
    name_index: usize,
    count: usize,
}

fn create_or_open_object(
    emu: &mut Emu,
    call: WindowsAbi,
    codec: Encoding,
    kind: Kind,
    create: bool,
    ex: bool,
    layout: ObjectArguments,
) -> ApiResult {
    let args = arguments(call, emu, layout.count)?;
    let name_index = layout.name_index;
    let inherit = if !create {
        args[1] as u32 != 0
    } else if args[0] == 0 {
        false
    } else {
        let sa = args[0];
        let width = memory::pointer_size(emu);
        if !emu
            .maps
            .can_access_range(sa, (3 * width) as usize, Permission::READ)
        {
            return return_win(emu, Err(ERROR_NOACCESS), 0);
        }
        // CreateEvent reads the descriptor and inheritance flag even when nLength is zero.
        if !matches!(kind, Kind::Event) && emu.maps.read_dword(sa) != Some((3 * width) as u32) {
            return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
        }
        if memory::read_pointer(emu, sa + width) != Some(0) {
            return Ok(ApiExit::Unsupported);
        }
        emu.maps.read_dword(sa + 2 * width) != Some(0)
    };
    let name = if args[name_index] == 0 {
        None
    } else {
        match codec.read(emu, args[name_index]) {
            Ok(value) if !value.is_empty() => Some(value),
            Ok(_) => None,
            Err(e) => return return_win(emu, Err(e), 0),
        }
    };
    let initial = if !create {
        None
    } else {
        let flags = if ex { args[2] as u32 } else { 0 };
        let state = match kind {
            Kind::Event => {
                if ex && flags & !(MANUAL_RESET | INITIALLY_SIGNALED) != 0 {
                    return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
                }
                State::Event {
                    cng_notify: false,
                    manual: if ex {
                        flags & MANUAL_RESET != 0
                    } else {
                        args[1] as u32 != 0
                    },
                    signaled: if ex {
                        flags & INITIALLY_SIGNALED != 0
                    } else {
                        args[2] as u32 != 0
                    },
                }
            }
            Kind::Mutex => {
                if ex && flags & !1 != 0 {
                    return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
                }
                let owned = if ex { flags != 0 } else { args[1] as u32 != 0 };
                State::Mutex {
                    owner: owned.then_some(emu.current_thread().id),
                    depth: u32::from(owned),
                }
            }
            Kind::Semaphore => {
                let count = args[1] as i32;
                let limit = args[2] as i32;
                if count < 0 || limit <= 0 || count > limit || ex && args[4] != 0 {
                    return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
                }
                State::Semaphore { count, limit }
            }
            Kind::Timer | Kind::Timer2 => {
                // Both resolutions use the guest clock. The reset mode is independent of resolution.
                if ex && flags & !(MANUAL_RESET | CREATE_WAITABLE_TIMER_HIGH_RESOLUTION) != 0 {
                    return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
                }
                let manual = if ex {
                    flags & MANUAL_RESET != 0
                } else {
                    args[1] as u32 != 0
                };
                State::Timer(Timer::new(manual))
            }
        };
        Some(state)
    };
    let access = if !create {
        args[0] as u32
    } else if ex {
        args[layout.count - 1] as u32
    } else {
        u32::MAX
    };
    let attributes = if inherit { OBJ_INHERIT } else { 0 };
    let result = object(emu, name, kind, initial, access, attributes).map(|(h, exists)| {
        if create {
            emu.set_last_error(if exists {
                ERROR_ALREADY_EXISTS
            } else {
                ERROR_SUCCESS
            });
        }
        h
    });
    return_win(emu, result, 0)
}

fn mutable_state(emu: &mut Emu, handle: u64) -> Result<&mut State, u64> {
    let id = emu
        .handle_management
        .waitable_id(handle)
        .ok_or(ERROR_INVALID_HANDLE)?;
    Ok(&mut emu
        .handle_management
        .waitable(id)
        .ok_or(ERROR_INVALID_HANDLE)?
        .state)
}

pub(crate) fn create_memory_notification(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let condition = call.arg_u32(emu, 0)?;
    log_api!(emu, "condition={condition}");
    // GlobalMemoryStatusEx reports a fixed 2 GiB available out of 4 GiB.
    let high = match condition {
        LOW_MEMORY_RESOURCE_NOTIFICATION => false,
        HIGH_MEMORY_RESOURCE_NOTIFICATION => true,
        _ => return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0),
    };
    let state = State::MemoryNotification { high };
    let result =
        object(emu, None, Kind::Event, Some(state), SYNCHRONIZE, 0).map(|(handle, _)| handle);
    return_win(emu, result, 0)
}

pub(crate) fn query_memory_notification(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, out] = call.args(emu)?;
    log_api!(emu, "handle={handle:#x} output={out:#x}");
    let signaled = match mutable_state(emu, handle) {
        Ok(State::MemoryNotification { high }) => *high,
        _ => return return_win(emu, Err(ERROR_INVALID_HANDLE), 0),
    };
    if out == 0 || !emu.maps.write_dword(out, u32::from(signaled)) {
        return return_win(emu, Err(ERROR_NOACCESS), 0);
    }
    Ok(ApiExit::Return(1))
}

fn can_modify_timer(access: u32) -> bool {
    access & (TIMER_MODIFY_STATE | GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED) != 0
}

struct TimerSetting {
    due: i64,
    period: u64,
    routine: u64,
    context: u64,
}

fn modify_timer(emu: &mut Emu, handle: u64, setting: Option<TimerSetting>) -> Result<bool, u64> {
    let (id, access) = emu
        .handle_management
        .waitable_handle(handle)
        .ok_or(ERROR_INVALID_HANDLE)?;
    if !can_modify_timer(access) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let now = emu.tick as u64;
    let owner = emu.current_thread().id;
    let arm = setting.map(|setting| {
        let apc = (setting.routine != 0).then_some(apc::TimerApc {
            timer: id,
            owner,
            routine: setting.routine,
            context: setting.context,
        });
        (
            now.saturating_add(timeout_ms(emu, setting.due)),
            setting.period,
            apc,
        )
    });
    let (State::Timer(timer) | State::Timer2(timer)) = mutable_state(emu, handle)? else {
        return Err(ERROR_INVALID_HANDLE);
    };
    timer.fire(now);
    let previous = timer.signaled;
    if let Some((deadline, period, apc)) = arm {
        timer.arm(deadline, period, apc);
    } else {
        // Cancellation does not clear a signal that has already occurred.
        timer.deadline = None;
        timer.apc = None;
    }
    apc::cancel_timer(emu, id);
    Ok(previous)
}

fn set_timer_nt(emu: &mut Emu, call: WindowsAbi, cancel: bool) {
    let slots = if cancel {
        NtApi::NtCancelTimer
    } else {
        NtApi::NtSetTimer
    }
    .words();
    dispatch_api!(emu, Layout::native(call, slots) => set_native_timer(cancel, slots));
}

fn set_native_timer(emu: &mut Emu, call: WindowsAbi, cancel: bool, slots: usize) -> ApiResult {
    let args = arguments(call, emu, slots)?;
    let handle = args[0];
    let previous = args[slots - 1];
    if !cancel && args[4] as u8 != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if previous != 0 && !emu.maps.validate_write_range(previous, 1) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let setting = if cancel {
            None
        } else {
            let period = args[5] as i32;
            if period < 0 {
                return Err(STATUS_INVALID_PARAMETER);
            }
            Some(TimerSetting {
                due: emu
                    .maps
                    .read_qword(args[1])
                    .ok_or(STATUS_ACCESS_VIOLATION)? as i64,
                period: period as u64,
                routine: args[2],
                context: args[3],
            })
        };
        let was_signaled = modify_timer(emu, handle, setting).map_err(|error| match error {
            ERROR_ACCESS_DENIED => STATUS_ACCESS_DENIED,
            _ if emu.handle_management.contains_handle(handle) => STATUS_OBJECT_TYPE_MISMATCH,
            _ => STATUS_INVALID_HANDLE,
        })?;
        if previous != 0 {
            emu.maps.write_byte(previous, was_signaled as u8);
        }
        Ok(())
    })();
    let status = result.err().unwrap_or(STATUS_SUCCESS);
    log_api!(
        emu,
        "timer={handle:#x} previous={previous:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjectChange {
    SetEvent,
    ResetEvent,
    ReleaseSemaphore,
    ReleaseMutex,
    CancelTimer,
}

fn change(
    emu: &mut Emu,
    operation: ObjectChange,
    handle: u64,
    amount: i32,
    previous: u64,
) -> Result<(), u64> {
    if previous != 0 && !emu.maps.validate_write_range(previous, 4) {
        return Err(ERROR_NOACCESS);
    }
    let tid = emu.current_thread().id;
    if operation == ObjectChange::CancelTimer {
        return modify_timer(emu, handle, None).map(|_| ());
    }
    let old = match (operation, mutable_state(emu, handle)?) {
        (ObjectChange::SetEvent | ObjectChange::ResetEvent, State::Event { signaled, .. }) => {
            let old = i32::from(*signaled);
            *signaled = operation == ObjectChange::SetEvent;
            old
        }
        (ObjectChange::ReleaseMutex, State::Mutex { owner, depth }) => {
            if *owner != Some(tid) {
                return Err(ERROR_NOT_OWNER);
            }
            let old = *depth;
            *depth -= 1;
            if *depth == 0 {
                *owner = None;
            }
            old as i32
        }
        (ObjectChange::ReleaseSemaphore, State::Semaphore { count, limit }) => {
            if amount <= 0 {
                return Err(ERROR_INVALID_PARAMETER);
            }
            let old = *count;
            *count = count
                .checked_add(amount)
                .filter(|n| *n <= *limit)
                .ok_or(ERROR_TOO_MANY_POSTS)?;
            old
        }
        _ => return Err(ERROR_INVALID_HANDLE),
    };
    if previous != 0 {
        emu.maps.write_dword(previous, old as u32);
    }
    completion::poll(emu);
    poll(emu);
    Ok(())
}

pub(crate) fn timeout_ms(emu: &Emu, interval: i64) -> u64 {
    let ticks = if interval < 0 {
        interval.unsigned_abs()
    } else {
        (interval as u64).saturating_sub(guest_file_time(emu))
    };
    ticks.div_ceil(FILETIME_TICKS_PER_MILLISECOND)
}

pub(super) fn deadline(emu: &Emu, id: u64) -> Option<u64> {
    match &emu.handle_management.waitable_ref(id)?.state {
        State::Timer(timer) | State::Timer2(timer) if !timer.signaled => timer.deadline,
        _ => None,
    }
}

pub(super) fn take_signal(emu: &mut Emu, id: u64) -> Result<bool, u64> {
    // A completion packet can claim a timer before its owner enters an alertable wait.
    if deadline(emu, id).is_some_and(|due| due <= emu.tick as u64) {
        apc::poll_timers(emu);
    }
    let tid = emu.current_thread().id;
    let state = &mut emu
        .handle_management
        .waitable(id)
        .ok_or(STATUS_INVALID_HANDLE)?
        .state;
    if matches!(state, State::Mutex { .. }) {
        return Err(STATUS_INVALID_PARAMETER_3);
    }
    let signaled = state.ready(tid, emu.tick as u64);
    if signaled {
        state.acquire(tid);
    }
    Ok(signaled)
}

fn set_waitable_timer(emu: &mut Emu, call: WindowsAbi, extended: bool, slots: usize) -> ApiResult {
    let args = arguments(call, emu, slots)?;
    let Some(due) = emu.maps.read_qword(args[1]).map(|v| v as i64) else {
        return return_win(emu, Err(ERROR_NOACCESS), 0);
    };
    let period = args[2] as i32;
    if period < 0 {
        return return_win(emu, Err(ERROR_INVALID_PARAMETER), 0);
    }
    if args[5] != 0 || extended && args[6] != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let setting = TimerSetting {
        due,
        period: period as u64,
        routine: args[3],
        context: args[4],
    };
    let result = modify_timer(emu, args[0], Some(setting)).map(|_| 1);
    return_win(emu, result, 0)
}

pub(crate) enum WaitError {
    Win(u64),
    WouldBlock,
    Interrupted,
}

fn handles(emu: &Emu, count: u32, pointer: u64) -> Result<Vec<u64>, u64> {
    if count == 0 || count as usize > MAXIMUM_WAIT_OBJECTS {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let mut items = Vec::with_capacity(count as usize);
    for i in 0..count {
        let address = pointer
            .checked_add(u64::from(i) * memory::pointer_size(emu))
            .ok_or(ERROR_NOACCESS)?;
        let h = memory::read_pointer(emu, address).ok_or(ERROR_NOACCESS)?;
        if items.contains(&h) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        items.push(h);
    }
    Ok(items)
}

pub(crate) fn win_wait(
    emu: &mut Emu,
    call: WindowsAbi,
    multiple: bool,
    extended: bool,
) -> ApiResult {
    let (list, wait_all, timeout, alertable) = if multiple {
        let [count, pointer, all, timeout] = call.args(emu)?;
        let alertable = extended && call.arg_u32(emu, 4)? != 0;
        (
            handles(emu, count as u32, pointer),
            all as u32 != 0,
            timeout,
            alertable,
        )
    } else {
        let [handle, timeout] = call.args(emu)?;
        let alertable = extended && call.arg_u32(emu, 2)? != 0;
        (Ok(vec![handle]), false, timeout, alertable)
    };
    let result = match list {
        Ok(values) => wait(
            emu,
            &values,
            wait_all,
            match timeout as u32 {
                INFINITE => None,
                ms => Some(ms as u64),
            },
            alertable,
        ),
        Err(e) => Err(WaitError::Win(e)),
    };
    Ok(match result {
        Ok(Some(value)) => ApiExit::Return(value),
        Ok(None) => ApiExit::Void,
        Err(WaitError::Win(e)) => {
            emu.set_last_error(e);
            ApiExit::Return(WAIT_FAILED)
        }
        Err(WaitError::Interrupted) => ApiExit::Stopped,
        Err(WaitError::WouldBlock) => ApiExit::Unsupported,
    })
}

pub fn WSACreateEvent(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let state = State::Event {
        cng_notify: false,
        manual: true,
        signaled: false,
    };
    let value = object(emu, None, Kind::Event, Some(state), u32::MAX, 0).map(|(handle, _)| handle);
    log_api!(emu);
    return_win(emu, value, 0)
}

pub(crate) fn winsock_event(emu: &mut Emu, call: WindowsAbi, operation: ObjectChange) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "event={handle:#x}");
    let value = change(emu, operation, handle, 0, 0).map(|()| 1);
    return_win(emu, value, 0)
}

pub fn WSACloseEvent(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    log_api!(emu, "event={handle:#x}");
    let is_event = matches!(mutable_state(emu, handle), Ok(State::Event { .. }));
    let closed = is_event && emu.handle_management.close_handle(handle);
    return_win(emu, closed.then_some(1).ok_or(ERROR_INVALID_HANDLE), 0)
}

fn change_object(
    emu: &mut Emu,
    call: WindowsAbi,
    operation: ObjectChange,
    slots: usize,
) -> ApiResult {
    let args = arguments(call, emu, slots)?;
    let result = change(
        emu,
        operation,
        args[0],
        args.get(1).copied().unwrap_or_default() as i32,
        args.get(2).copied().unwrap_or_default(),
    )
    .map(|()| 1);
    return_win(emu, result, 0)
}

fn timer2_manual_reset(timer_id: u64, flags: u32) -> Result<bool, u64> {
    if flags & !TIMER2_ATTRIBUTE_KNOWN_MASK != 0 {
        return Err(STATUS_INVALID_PARAMETER_4);
    }
    if flags & TIMER2_ATTRIBUTE_IR_TIMER != 0 {
        return Err(if timer_id == 0 {
            STATUS_INVALID_PARAMETER
        } else {
            STATUS_NOT_IMPLEMENTED
        });
    }
    if timer_id != 0 {
        return Err(STATUS_INVALID_PARAMETER_2);
    }
    Ok(flags & TIMER2_ATTRIBUTE_NOTIFICATION != 0)
}

fn nt_object(emu: &mut Emu, kind: Kind, create: bool, call: WindowsAbi, slots: usize) {
    let timer2 = kind == Kind::Timer2;
    dispatch_api!(emu, Layout::native(call, slots) => native_object(kind, create, timer2, slots));
}

fn native_object(
    emu: &mut Emu,
    call: WindowsAbi,
    kind: Kind,
    create: bool,
    timer2: bool,
    slots: usize,
) -> ApiResult {
    let args = arguments(call, emu, slots)?;
    let output = args[0];
    let attrs = args[2];
    let result = (|| {
        if output == 0 || !memory::writable_pointer(emu, output) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let width = memory::pointer_size(emu);
        let name = if attrs == 0 {
            None
        } else {
            let size = 6 * width;
            if emu.maps.read_dword(attrs).map(u64::from) != Some(size) {
                return Err(STATUS_INVALID_PARAMETER);
            }
            if !emu
                .maps
                .can_access_range(attrs, size as usize, Permission::READ)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            if memory::read_pointer(emu, attrs + width) != Some(0)
                || memory::read_pointer(emu, attrs + 4 * width) != Some(0)
                || memory::read_pointer(emu, attrs + 5 * width) != Some(0)
            {
                return Err(STATUS_NOT_IMPLEMENTED);
            }
            let descriptor =
                memory::read_pointer(emu, attrs + 2 * width).ok_or(STATUS_ACCESS_VIOLATION)?;
            if descriptor == 0 {
                None
            } else {
                let length = emu
                    .maps
                    .read_word(descriptor)
                    .ok_or(STATUS_ACCESS_VIOLATION)? as usize;
                let capacity = emu
                    .maps
                    .read_word(descriptor.checked_add(2).ok_or(STATUS_ACCESS_VIOLATION)?)
                    .ok_or(STATUS_ACCESS_VIOLATION)? as usize;
                if length > capacity || !length.is_multiple_of(2) {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                let ptr = memory::read_pointer(
                    emu,
                    descriptor
                        .checked_add(width)
                        .ok_or(STATUS_ACCESS_VIOLATION)?,
                )
                .ok_or(STATUS_ACCESS_VIOLATION)?;
                let mut units = Vec::with_capacity(length / 2);
                for off in (0..length).step_by(2) {
                    units.push(
                        emu.maps
                            .read_word(ptr.checked_add(off as u64).ok_or(STATUS_ACCESS_VIOLATION)?)
                            .ok_or(STATUS_ACCESS_VIOLATION)?,
                    );
                }
                let prefix: Vec<_> = r"\BaseNamedObjects\".encode_utf16().collect();
                let Some(local) = units.strip_prefix(prefix.as_slice()) else {
                    return Err(STATUS_NOT_IMPLEMENTED);
                };
                Some(local.to_owned())
            }
        };
        let initial = if !create {
            None
        } else {
            Some(match kind {
                Kind::Event | Kind::Timer if !timer2 && args[3] as u32 > 1 => {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                Kind::Event => State::Event {
                    cng_notify: false,
                    manual: args[3] == 0,
                    signaled: args[4] as u8 != 0,
                },
                Kind::Timer => State::Timer(Timer::new(args[3] as u32 == 0)),
                Kind::Timer2 => {
                    State::Timer2(Timer::new(timer2_manual_reset(args[1], args[3] as u32)?))
                }
                Kind::Mutex => {
                    let owned = args[3] as u8 != 0;
                    State::Mutex {
                        owner: owned.then_some(emu.current_thread().id),
                        depth: u32::from(owned),
                    }
                }
                Kind::Semaphore => {
                    let (count, limit) = (args[3] as i32, args[4] as i32);
                    if count < 0 || count > limit || limit <= 0 {
                        return Err(STATUS_INVALID_PARAMETER);
                    }
                    State::Semaphore { count, limit }
                }
            })
        };
        let existed = name
            .as_ref()
            .is_some_and(|n| emu.handle_management.named_waitable(n).is_some());
        let attributes = if attrs == 0 {
            0
        } else {
            emu.maps
                .read_dword(attrs + 3 * width)
                .ok_or(STATUS_ACCESS_VIOLATION)?
        };
        if attributes & !(OBJ_INHERIT | OBJ_OPENIF | OBJ_CASE_INSENSITIVE) != 0 {
            return Err(STATUS_NOT_IMPLEMENTED);
        }
        if create && existed && attrs != 0 && attributes & OBJ_OPENIF == 0 {
            return Err(STATUS_OBJECT_NAME_COLLISION);
        }
        let access = if timer2 {
            args[4] as u32
        } else {
            args[1] as u32
        };
        let (handle, already) = object(emu, name, kind, initial, access, attributes & OBJ_INHERIT)
            .map_err(|e| match e {
                ERROR_FILE_NOT_FOUND => STATUS_OBJECT_NAME_NOT_FOUND,
                ERROR_INVALID_HANDLE => STATUS_OBJECT_TYPE_MISMATCH,
                _ => STATUS_NO_MEMORY,
            })?;
        memory::write_pointer(emu, output, handle);
        Ok(if create && already {
            STATUS_OBJECT_NAME_EXISTS
        } else {
            STATUS_SUCCESS
        })
    })();
    let status = result.unwrap_or_else(|error| error);
    if status == STATUS_NOT_IMPLEMENTED {
        return Ok(ApiExit::Unsupported);
    }
    Ok(ApiExit::Return(status))
}

fn set_timer2(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, due_time, period, parameters] = call.args(emu)?;
    let result = (|| {
        if due_time == 0 {
            return Err(STATUS_INVALID_PARAMETER_2);
        }
        let due = emu
            .maps
            .read_qword(due_time)
            .ok_or(STATUS_ACCESS_VIOLATION)? as i64;
        if parameters != 0 {
            // T2_SET_PARAMETERS_V0 contains Version, Reserved, and signed NoWakeTolerance.
            if !emu.maps.can_access_range(parameters, 16, Permission::READ) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            let version = emu
                .maps
                .read_dword(parameters)
                .ok_or(STATUS_ACCESS_VIOLATION)?;
            let tolerance = emu
                .maps
                .read_qword(parameters + 8)
                .ok_or(STATUS_ACCESS_VIOLATION)? as i64;
            if version != 0 || tolerance < -1 {
                return Err(STATUS_INVALID_PARAMETER_3);
            }
        }
        let interval = if period == 0 {
            0
        } else {
            emu.maps.read_qword(period).ok_or(STATUS_ACCESS_VIOLATION)?
        };
        if (interval as i64) < 0 {
            return Err(STATUS_INVALID_PARAMETER_3);
        }
        let period = interval.div_ceil(FILETIME_TICKS_PER_MILLISECOND);
        let (id, access) = emu
            .handle_management
            .waitable_handle(handle)
            .ok_or_else(|| {
                if emu.handle_management.contains_handle(handle) {
                    STATUS_OBJECT_TYPE_MISMATCH
                } else {
                    STATUS_INVALID_HANDLE
                }
            })?;
        let at = (emu.tick as u64).saturating_add(timeout_ms(emu, due));
        let Some(WaitObject {
            state: State::Timer2(timer),
            ..
        }) = emu.handle_management.waitable(id)
        else {
            return Err(STATUS_OBJECT_TYPE_MISMATCH);
        };
        if !can_modify_timer(access) {
            return Err(STATUS_ACCESS_DENIED);
        }
        // Guest time advances while the CPU is awake, so the earliest permitted expiry is valid.
        timer.arm(at, period, None);
        apc::cancel_timer(emu, id);
        Ok(())
    })();
    let status = result.err().unwrap_or(STATUS_SUCCESS);
    log_api!(
        emu,
        "timer={handle:#x} due_time={due_time:#x} period={period:#x} parameters={parameters:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

fn native_wait_operation(
    emu: &mut Emu,
    call: WindowsAbi,
    service: NtApi,
    slots: usize,
) -> ApiResult {
    let args = arguments(call, emu, slots)?;
    let result = match service {
        NtApi::NtWaitForSingleObject | NtApi::NtWaitForMultipleObjects => {
            let multiple = service == NtApi::NtWaitForMultipleObjects;
            let (alertable, time) = if multiple {
                (args[3], args[4])
            } else {
                (args[1], args[2])
            };
            if multiple && args[2] as u32 > 1 {
                Err(WaitError::Win(ERROR_INVALID_PARAMETER))
            } else {
                let timeout = if time == 0 {
                    Ok(None)
                } else {
                    emu.maps
                        .read_qword(time)
                        .map(|v| Some(timeout_ms(emu, v as i64)))
                        .ok_or(WaitError::Win(ERROR_NOACCESS))
                };
                timeout.and_then(|timeout| {
                    let list = if multiple {
                        handles(emu, args[0] as u32, args[1]).map_err(WaitError::Win)?
                    } else {
                        vec![args[0]]
                    };
                    wait(
                        emu,
                        &list,
                        multiple && args[2] as u32 == 0,
                        timeout,
                        alertable as u8 != 0,
                    )
                })
            }
        }
        _ => {
            let (operation, amount, previous) = match service {
                NtApi::NtClearEvent => (ObjectChange::ResetEvent, 0, 0),
                NtApi::NtReleaseSemaphore => {
                    (ObjectChange::ReleaseSemaphore, args[1] as i32, args[2])
                }
                NtApi::NtReleaseMutant => (ObjectChange::ReleaseMutex, 0, args[1]),
                NtApi::NtSetEvent => (ObjectChange::SetEvent, 0, args[1]),
                NtApi::NtResetEvent => (ObjectChange::ResetEvent, 0, args[1]),
                _ => return Ok(ApiExit::Unsupported),
            };
            change(emu, operation, args[0], amount, previous)
                .map(|()| Some(STATUS_SUCCESS))
                .map_err(WaitError::Win)
        }
    };
    let status = match result {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(ApiExit::Void),
        Err(WaitError::Interrupted) => return Ok(ApiExit::Stopped),
        Err(WaitError::WouldBlock) => {
            return Ok(ApiExit::Unsupported);
        }
        Err(WaitError::Win(error)) => match error {
            ERROR_ACCESS_DENIED => STATUS_ACCESS_DENIED,
            ERROR_NOACCESS => STATUS_ACCESS_VIOLATION,
            ERROR_NOT_OWNER => STATUS_MUTANT_NOT_OWNED,
            ERROR_TOO_MANY_POSTS => STATUS_SEMAPHORE_LIMIT_EXCEEDED,
            ERROR_INVALID_PARAMETER => STATUS_INVALID_PARAMETER,
            _ => STATUS_INVALID_HANDLE,
        },
    };
    Ok(ApiExit::Return(status))
}

/// CNG configuration is fixed for the lifetime of the guest. Registering a
/// notification retains the event's state and never wakes a waiter by itself.
pub(crate) fn configure_cng_notification(emu: &mut Emu, handle: u64, register: bool) -> u64 {
    match mutable_state(emu, handle) {
        Ok(State::Event { cng_notify, .. }) => {
            if *cng_notify == register {
                return STATUS_INVALID_PARAMETER;
            }
            *cng_notify = register;
            STATUS_SUCCESS
        }
        Ok(_) => STATUS_OBJECT_TYPE_MISMATCH,
        Err(_) => STATUS_INVALID_HANDLE,
    }
}

pub(crate) fn is_notification_event(emu: &mut Emu, handle: u64) -> bool {
    matches!(mutable_state(emu, handle), Ok(State::Event { .. }))
}

fn register_wnf_event_stub(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let event = call.arg(emu, 0)?;
    let status = match mutable_state(emu, event) {
        Ok(State::Event { .. }) => STATUS_SUCCESS,
        Ok(_) => STATUS_OBJECT_TYPE_MISMATCH,
        Err(_) => STATUS_INVALID_HANDLE,
    };
    log_api!(emu, "(stub) event={event:#x} => {status:#x}");
    Ok(ApiExit::Return(status))
}

pub(crate) fn dispatch_nt(service: NtApi, emu: &mut Emu, call: WindowsAbi) -> bool {
    match service {
        NtApi::NtDelayExecution => {
            dispatch_api!(emu, NtApi::NtDelayExecution.layout(call) => native_delay())
        }
        NtApi::NtQueueApcThread => {
            dispatch_api!(emu, NtApi::NtQueueApcThread.layout(call) => apc::queue_nt())
        }
        NtApi::NtCreateIoCompletion
        | NtApi::NtCreateWaitCompletionPacket
        | NtApi::NtAssociateWaitCompletionPacket
        | NtApi::NtRemoveIoCompletion
        | NtApi::NtSetIoCompletion
        | NtApi::NtCancelWaitCompletionPacket
        | NtApi::NtRemoveIoCompletionEx
        | NtApi::NtSetIoCompletionEx => return completion::dispatch(emu, service, call),
        NtApi::NtSetTimer | NtApi::NtCancelTimer => {
            set_timer_nt(emu, call, service == NtApi::NtCancelTimer)
        }
        NtApi::NtSetTimer2 => {
            dispatch_api!(emu, NtApi::NtSetTimer2.layout(call) => set_timer2())
        }
        NtApi::NtSetWnfProcessNotificationEvent => {
            dispatch_api!(emu, NtApi::NtSetWnfProcessNotificationEvent.layout(call) => register_wnf_event_stub())
        }
        _ => return dispatch_wait(emu, call, service),
    }
    true
}

fn dispatch_wait(emu: &mut Emu, call: WindowsAbi, service: NtApi) -> bool {
    let slots = service.words();
    let native = match service {
        NtApi::NtCreateEvent | NtApi::NtOpenEvent => Some(Kind::Event),
        NtApi::NtCreateMutant | NtApi::NtOpenMutant => Some(Kind::Mutex),
        NtApi::NtCreateSemaphore | NtApi::NtOpenSemaphore => Some(Kind::Semaphore),
        NtApi::NtCreateTimer | NtApi::NtOpenTimer => Some(Kind::Timer),
        NtApi::NtCreateTimer2 => Some(Kind::Timer2),
        _ => None,
    };
    if let Some(kind) = native {
        nt_object(
            emu,
            kind,
            !matches!(
                service,
                NtApi::NtOpenEvent
                    | NtApi::NtOpenMutant
                    | NtApi::NtOpenSemaphore
                    | NtApi::NtOpenTimer
            ),
            call,
            slots,
        );
        return true;
    }
    if !matches!(
        service,
        NtApi::NtSetEvent
            | NtApi::NtResetEvent
            | NtApi::NtClearEvent
            | NtApi::NtWaitForMultipleObjects
            | NtApi::NtReleaseSemaphore
            | NtApi::NtReleaseMutant
            | NtApi::NtWaitForSingleObject
    ) {
        return false;
    }
    dispatch_api!(emu, service.layout(call) => native_wait_operation(service, slots));
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddressAction {
    Wait,
    WakeAll,
    WakeOne,
}

pub(crate) fn address_wait(emu: &mut Emu, call: WindowsAbi, operation: AddressAction) -> ApiResult {
    let address = call.arg(emu, 0)?;
    if operation != AddressAction::Wait {
        log_api!(emu, "address={address:#x}");
        pending::wake_address(emu, address, operation == AddressAction::WakeAll);
        return Ok(ApiExit::Void);
    }
    let compare = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    let timeout = call.arg_u32(emu, 3)?;
    log_api!(
        emu,
        "address={address:#x} compare={compare:#x} size={size} timeout={timeout}"
    );
    if !matches!(size, 1 | 2 | 4 | 8) {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    let bytes = |ptr: u64| {
        if ptr == 0 {
            None
        } else {
            memory::read_guest_bytes(emu, ptr, size as usize)
        }
    };
    let (Some(expected), Some(actual)) = (bytes(compare), bytes(address)) else {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    };
    if actual != expected {
        return Ok(ApiExit::Return(1));
    }
    let timeout = (timeout != INFINITE).then_some(timeout as u64);
    match pending::wait_on_address(emu, address, timeout) {
        Ok(Some(_)) => {
            emu.set_last_error(ERROR_TIMEOUT);
            Ok(ApiExit::Return(0))
        }
        Ok(None) => Ok(ApiExit::Void),
        Err(_) => Ok(ApiExit::Unsupported),
    }
}

windows_exports! {
    Kernel32, EXPORTS, |_library, _api, slots| {
        QueueUserAPC => apc::queue(false),
        QueueUserAPC2 => apc::queue(true),
        OpenEventA => create_or_open_object(Encoding::Ansi, Kind::Event, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        OpenEventW => create_or_open_object(Encoding::Wide, Kind::Event, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateEventA => create_or_open_object(Encoding::Ansi, Kind::Event, true, false, ObjectArguments { name_index: 3, count: slots }) trace(),
        CreateEventW => create_or_open_object(Encoding::Wide, Kind::Event, true, false, ObjectArguments { name_index: 3, count: slots }) trace(),
        CreateEventExA => create_or_open_object(Encoding::Ansi, Kind::Event, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        CreateEventExW => create_or_open_object(Encoding::Wide, Kind::Event, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        OpenMutexA => create_or_open_object(Encoding::Ansi, Kind::Mutex, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        OpenMutexW => create_or_open_object(Encoding::Wide, Kind::Mutex, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateMutexA => create_or_open_object(Encoding::Ansi, Kind::Mutex, true, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateMutexW => create_or_open_object(Encoding::Wide, Kind::Mutex, true, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateMutexExA => create_or_open_object(Encoding::Ansi, Kind::Mutex, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        CreateMutexExW => create_or_open_object(Encoding::Wide, Kind::Mutex, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        OpenWaitableTimerA => create_or_open_object(Encoding::Ansi, Kind::Timer, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        OpenWaitableTimerW => create_or_open_object(Encoding::Wide, Kind::Timer, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateWaitableTimerA => create_or_open_object(Encoding::Ansi, Kind::Timer, true, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateWaitableTimerW => create_or_open_object(Encoding::Wide, Kind::Timer, true, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateWaitableTimerExA => create_or_open_object(Encoding::Ansi, Kind::Timer, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        CreateWaitableTimerExW => create_or_open_object(Encoding::Wide, Kind::Timer, true, true, ObjectArguments { name_index: 1, count: slots }) trace(),
        OpenSemaphoreA => create_or_open_object(Encoding::Ansi, Kind::Semaphore, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        OpenSemaphoreW => create_or_open_object(Encoding::Wide, Kind::Semaphore, false, false, ObjectArguments { name_index: 2, count: slots }) trace(),
        CreateSemaphoreA => create_or_open_object(Encoding::Ansi, Kind::Semaphore, true, false, ObjectArguments { name_index: 3, count: slots }) trace(),
        CreateSemaphoreW => create_or_open_object(Encoding::Wide, Kind::Semaphore, true, false, ObjectArguments { name_index: 3, count: slots }) trace(),
        CreateSemaphoreExA => create_or_open_object(Encoding::Ansi, Kind::Semaphore, true, true, ObjectArguments { name_index: 3, count: slots }) trace(),
        CreateSemaphoreExW => create_or_open_object(Encoding::Wide, Kind::Semaphore, true, true, ObjectArguments { name_index: 3, count: slots }) trace(),
        WaitForMultipleObjectsEx => win_wait(true, true) trace(),
        WaitForMultipleObjects => win_wait(true, false) trace(),
        WaitForSingleObjectEx => win_wait(false, true) trace(),
        WaitForSingleObject => win_wait(false, false) trace(),
        SetEvent => change_object(ObjectChange::SetEvent, slots) trace(),
        ResetEvent => change_object(ObjectChange::ResetEvent, slots) trace(),
        ReleaseMutex => change_object(ObjectChange::ReleaseMutex, slots) trace(),
        ReleaseSemaphore => change_object(ObjectChange::ReleaseSemaphore, slots) trace(),
        CancelWaitableTimer => change_object(ObjectChange::CancelTimer, slots) trace(),
        SetWaitableTimer => set_waitable_timer(false, slots) trace(),
        SetWaitableTimerEx => set_waitable_timer(true, slots) trace(),
    }
}
