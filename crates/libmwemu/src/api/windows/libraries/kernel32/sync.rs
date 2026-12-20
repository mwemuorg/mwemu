use std::time::Duration;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::types::ExceptionType;
use crate::winapi::catalog::{Library, windows_exports};
use crate::winapi::common::memory::{read_pointer, writable_pointer, write_pointer};
use crate::winapi::common::wait;
use crate::windows::constants::process::INFINITE;

// An SRW lock with no waiters stores the owned bit and the count of shared owners.
const SRW_OWNED: u64 = 1;
const SRW_SHARED_OWNER: u64 = 1 << 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockAction {
    Initialize,
    Wake,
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
    if action == LockAction::Wake && state == 0 {
        // An initialized condition variable with no waiters needs no wakeup.
        return Ok(ApiExit::Void);
    }
    let exclusive = matches!(
        action,
        LockAction::AcquireExclusive | LockAction::TryExclusive
    );
    let shared = state & (SRW_SHARED_OWNER - 1) == SRW_OWNED && state >= SRW_SHARED_OWNER;
    let try_lock = matches!(action, LockAction::TryExclusive | LockAction::TryShared);
    let acquire = try_lock
        || matches!(
            action,
            LockAction::AcquireExclusive | LockAction::AcquireShared
        );
    let mut acquired = false;
    let next = if acquire && (state == 0 || (!exclusive && shared)) {
        acquired = true;
        if exclusive {
            Some(SRW_OWNED)
        } else {
            (state | SRW_OWNED).checked_add(SRW_SHARED_OWNER)
        }
    } else if try_lock {
        Some(state)
    } else if action == LockAction::ReleaseExclusive && state == SRW_OWNED {
        Some(0)
    } else if action == LockAction::ReleaseShared && shared {
        Some(if state == SRW_SHARED_OWNER | SRW_OWNED {
            0
        } else {
            state - SRW_SHARED_OWNER
        })
    } else {
        None
    };
    let Some(next) = next.filter(|next| emu.cfg.is_x64() || *next <= u32::MAX as u64) else {
        return Ok(ApiExit::Unsupported);
    };
    if next != state {
        write_pointer(emu, address, next);
    }
    if try_lock {
        return Ok(ApiExit::Return(u64::from(acquired)));
    }
    Ok(ApiExit::Void)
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
        Sleep => sleep_thread(false),
        SleepEx => sleep_thread(true),
    }
}

fn flush_write_buffers(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Void)
}
