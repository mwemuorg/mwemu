use std::time::Duration;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::types::ExceptionType;
use crate::winapi::catalog::{Library, windows_exports};
use crate::winapi::common::memory::{read_pointer, writable_pointer, write_pointer};
use crate::winapi::common::wait;
use crate::windows::constants::errors::{ERROR_INVALID_PARAMETER, ERROR_TIMEOUT};
use crate::windows::constants::process::{CONDITION_VARIABLE_LOCKMODE_SHARED, INFINITE};

// An SRW lock with no waiters stores the owned bit and the count of shared owners.
const SRW_OWNED: u64 = 1;
const SRW_SHARED_OWNER: u64 = 1 << 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockAction {
    Initialize,
    Wake,
    WakeAll,
    AcquireShared,
    AcquireExclusive,
    TryShared,
    TryExclusive,
    ReleaseShared,
    ReleaseExclusive,
}

pub(crate) fn pointer_lock(emu: &mut Emu, call: WindowsAbi, action: LockAction) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "object={address:#x}");
    if !writable_pointer(emu, address) {
        return Ok(ApiExit::bad_address(emu));
    }
    if action == LockAction::Initialize {
        write_pointer(emu, address, 0);
        return Ok(ApiExit::Void);
    }
    let Some(state) = read_pointer(emu, address) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if matches!(action, LockAction::Wake | LockAction::WakeAll) {
        if state != 0 {
            return Ok(ApiExit::Unsupported);
        }
        wait::wake_condition(emu, address, action == LockAction::WakeAll);
        return Ok(ApiExit::Void);
    }
    let try_lock = matches!(action, LockAction::TryExclusive | LockAction::TryShared);
    let shared = matches!(
        action,
        LockAction::AcquireShared | LockAction::TryShared | LockAction::ReleaseShared
    );
    let release = matches!(
        action,
        LockAction::ReleaseExclusive | LockAction::ReleaseShared
    );
    let next = if release {
        released(state, shared)
    } else {
        acquired(state, shared, emu.cfg.is_x64())
    };
    let Some(next) = next else {
        return Ok(if try_lock {
            ApiExit::Return(0)
        } else {
            ApiExit::Unsupported
        });
    };
    if !write_pointer(emu, address, next) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(if try_lock {
        ApiExit::Return(1)
    } else {
        ApiExit::Void
    })
}

fn shared_owners(state: u64) -> bool {
    state & (SRW_SHARED_OWNER - 1) == SRW_OWNED && state >= SRW_SHARED_OWNER
}

fn released(state: u64, shared: bool) -> Option<u64> {
    if !shared {
        return (state == SRW_OWNED).then_some(0);
    }
    if !shared_owners(state) {
        return None;
    }
    let remaining = state - SRW_SHARED_OWNER;
    Some(if remaining == SRW_OWNED { 0 } else { remaining })
}

fn acquired(state: u64, shared: bool, is64: bool) -> Option<u64> {
    if !shared {
        return (state == 0).then_some(SRW_OWNED);
    }
    if state != 0 && !shared_owners(state) {
        return None;
    }
    (state | SRW_OWNED)
        .checked_add(SRW_SHARED_OWNER)
        .filter(|next| is64 || *next <= u32::MAX as u64)
}

pub(crate) fn reacquire_srw(emu: &mut Emu, lock: u64, shared: bool) -> Result<bool, u64> {
    let Some(state) = read_pointer(emu, lock) else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let Some(next) = acquired(state, shared, emu.cfg.is_x64()) else {
        return Ok(false);
    };
    if !write_pointer(emu, lock, next) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    Ok(true)
}

pub(crate) fn sleep_condition_srw(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [condition, lock, millis, flags] = call.args(emu)?;
    let millis = millis as u32;
    let flags = flags as u32;
    log_api!(
        emu,
        "condition={condition:#x} lock={lock:#x} timeout_ms={millis} flags={flags:#x}"
    );
    if flags & !CONDITION_VARIABLE_LOCKMODE_SHARED != 0 || condition == lock {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        return Ok(ApiExit::Return(0));
    }
    if !writable_pointer(emu, condition) || !writable_pointer(emu, lock) {
        return Ok(ApiExit::bad_address(emu));
    }
    let shared = flags == CONDITION_VARIABLE_LOCKMODE_SHARED;
    let Some(state) = read_pointer(emu, lock) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let Some(next) = released(state, shared) else {
        return Ok(ApiExit::Unsupported);
    };
    if read_pointer(emu, condition) != Some(0) {
        return Ok(ApiExit::Unsupported);
    }
    let timeout = (millis != INFINITE).then_some(millis as u64);
    // Without a runnable peer no guest instruction can observe an unlocked SRW.
    // Only release it when the scheduler actually accepts the pending wait.
    match wait::sleep_condition(emu, condition, lock, shared, timeout) {
        Ok(None) => {
            if !write_pointer(emu, lock, next) {
                emu.current_thread_mut().windows.pending_wait = None;
                return Ok(ApiExit::bad_address(emu));
            }
            Ok(ApiExit::Void)
        }
        Ok(Some(_)) => {
            emu.set_last_error(ERROR_TIMEOUT);
            Ok(ApiExit::Return(0))
        }
        Err(_) => Ok(ApiExit::Unsupported),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomicOperation {
    CompareExchange,
    Exchange,
    ExchangeAdd,
    CompareExchange64,
    Decrement,
    Increment,
}

fn atomic_operation(emu: &mut Emu, call: WindowsAbi, operation: AtomicOperation) -> ApiResult {
    let address = call.arg(emu, 0)?;
    if operation == AtomicOperation::CompareExchange64 {
        let exchange = call.arg_u64(emu, 1)?;
        let comparand = call.arg_u64(emu, if emu.cfg.is_x64() { 2 } else { 3 })?;
        log_api!(
            emu,
            "destination={address:#x} exchange={exchange:#x} comparand={comparand:#x}"
        );
        let Some(value) = emu.maps.read_qword(address) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if !emu.maps.validate_write_range(address, 8)
            || (value == comparand && !emu.maps.write_qword(address, exchange))
        {
            return Ok(ApiExit::bad_address(emu));
        }
        Ok(ApiExit::Return64(value))
    } else {
        let Some(original) = emu.maps.read_dword(address) else {
            return Ok(ApiExit::bad_address(emu));
        };
        let (next, returned) = match operation {
            AtomicOperation::CompareExchange => {
                let exchange = call.arg_u32(emu, 1)?;
                let comparand = call.arg_u32(emu, 2)?;
                log_api!(
                    emu,
                    "destination={address:#x} exchange={exchange:#x} comparand={comparand:#x}"
                );
                (
                    if original == comparand {
                        exchange
                    } else {
                        original
                    },
                    original,
                )
            }
            AtomicOperation::Exchange | AtomicOperation::ExchangeAdd => {
                let value = call.arg_u32(emu, 1)?;
                log_api!(emu, "target={address:#x} value={value:#x}");
                (
                    if operation == AtomicOperation::Exchange {
                        value
                    } else {
                        original.wrapping_add(value)
                    },
                    original,
                )
            }
            _ => {
                log_api!(emu, "addend={address:#x}");
                let result = if operation == AtomicOperation::Increment {
                    original.wrapping_add(1)
                } else {
                    original.wrapping_sub(1)
                };
                (result, result)
            }
        };
        if !emu.maps.write_dword(address, next) {
            return Ok(ApiExit::bad_address(emu));
        }
        Ok(ApiExit::Return(u64::from(returned)))
    }
}

fn switch_to_thread(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The threaded loop selects the next runnable thread after the caller's ABI frame is complete.
    let ready = if emu.cfg.enable_threading {
        wait::poll(emu);
        emu.threads
            .iter()
            .enumerate()
            .any(|(index, thread)| index != emu.current_thread_id && thread.is_runnable(emu.tick))
    } else {
        false
    };
    log_api!(emu, "runnable_peer={ready}");
    Ok(ApiExit::Return(ready.into()))
}

fn sleep_thread(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let millis = call.arg_u32(emu, 0)?;

    let alertable = extended && call.arg_u32(emu, 1)? != 0;
    log_api!(emu, "milliseconds={millis} alertable={alertable}");
    if alertable {
        let timeout = (millis != INFINITE).then_some(millis as u64);
        match wait::alertable_delay(emu, timeout) {
            Ok(Some(value)) => return Ok(ApiExit::Return(value)),
            Ok(None) => {}
            Err(wait::WaitError::Interrupted) => return Ok(ApiExit::Stopped),
            Err(_) => {
                return Ok(ApiExit::Unsupported);
            }
        }
        return Ok(ApiExit::Void);
    }
    if millis == INFINITE && !emu.cfg.short_circuit_sleep {
        return Ok(ApiExit::Unsupported);
    }
    if emu.cfg.short_circuit_sleep || millis == 0 {
        emu.advance_guest_time(Duration::from_millis(1));
    } else {
        emu.sleep_guest_thread(Duration::from_millis(millis as u64));
    }
    if extended {
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Void)
}

pub(crate) fn stack_probe(emu: &mut Emu, _library: Library) {
    // This compiler helper receives its byte count in EAX/RAX. The x86 entry
    // also reserves the probed stack space; the x64 caller does that itself.
    let wide = emu.cfg.is_x64();
    let size = if wide {
        emu.regs().rax
    } else {
        emu.regs().get_eax()
    };
    log_api!(emu, "size={size}");
    let Some(target) = emu.sp().checked_sub(size) else {
        emu.exception(ExceptionType::BadAddressDereferencing);
        return;
    };
    if size != 0 && !emu.maps.validate_write_range(target, size) {
        emu.exception(ExceptionType::BadAddressDereferencing);
    } else if !wide {
        emu.set_sp(target);
    }
}

windows_exports! {
    Kernel32, SYSTEM, {
        InterlockedCompareExchange => atomic_operation(AtomicOperation::CompareExchange),
        InterlockedExchange => atomic_operation(AtomicOperation::Exchange),
        InterlockedExchangeAdd => atomic_operation(AtomicOperation::ExchangeAdd),
        FlushProcessWriteBuffers => flush_write_buffers(),
        InterlockedCompareExchange64 => atomic_operation(AtomicOperation::CompareExchange64),
        InterlockedDecrement => atomic_operation(AtomicOperation::Decrement),
        InterlockedIncrement => atomic_operation(AtomicOperation::Increment),
        SwitchToThread => switch_to_thread(),
        Sleep => sleep_thread(false),
        SleepEx => sleep_thread(true),
    }
}

fn flush_write_buffers(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Void)
}
