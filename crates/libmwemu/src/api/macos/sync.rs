//! Thread synchronisation: pthread mutexes (normal / errorcheck / recursive),
//! condition variables and `os_unfair_lock`.
//!
//! Lock state lives in the guest's own lock object, so `fork()` copies it
//! with the rest of memory. A thread that has to wait is parked with
//! `blocked_on_lock` / `cond_wait`; whoever releases the lock completes the
//! waiter's call (sets its return value and hands it ownership).

use super::libc_extra::trace;
use crate::api::abi::unix::UnixApi;
use crate::api::unix::{MemoryError, api_try, memory};
use crate::api::{HandlerRegistry, api_handlers};
use crate::emu::Emu;

// pthread_mutex_t: sig at +0 (from <pthread/pthread_impl.h>), then our state.
const SIG_MUTEX: u64 = 0x32AA_ABA7;
const SIG_ERRORCHECK: u64 = 0x32AA_ABA1;
const SIG_RECURSIVE: u64 = 0x32AA_ABA2;
const OWNER: u64 = 8; // u64 thread id, 0 = unlocked
const COUNT: u64 = 16; // u32 recursion depth
const KIND: u64 = 20; // u32 type set by pthread_mutex_init
const ATTR_KIND: u64 = 8; // pthread_mutexattr_t: u32 type after the sig

const NORMAL: u32 = 0;
const ERRORCHECK: u32 = 1;
const RECURSIVE: u32 = 2;

const EPERM: u64 = 1;
const EDEADLK: u64 = 11;
const EBUSY: u64 = 16;
const EINVAL: u64 = 22;
const EAGAIN: u64 = 35;
const ETIMEDOUT: u64 = 60;

pub(super) const HANDLERS: HandlerRegistry = api_handlers!(|emu, _name| {
    "pthread_mutex_init" => api_mutex_init(emu),
    "pthread_mutex_lock" => api_mutex_lock(emu, false),
    "pthread_mutex_trylock" => api_mutex_lock(emu, true),
    "pthread_mutex_unlock" => api_mutex_unlock(emu),
    "pthread_mutex_destroy" => api_mutex_destroy(emu),
    "pthread_mutexattr_init" => api_mutexattr_init(emu),
    "pthread_mutexattr_settype" => api_mutexattr_settype(emu),
    "pthread_mutexattr_gettype" => api_mutexattr_gettype(emu),
    "pthread_mutexattr_destroy" | "pthread_cond_init" | "pthread_cond_destroy" => sync_noop(emu, _name),
    "pthread_cond_wait" => api_cond_wait(emu),
    "pthread_cond_timedwait" => api_cond_timedwait(emu),
    "pthread_cond_signal" => api_cond_wake(emu, false),
    "pthread_cond_broadcast" => api_cond_wake(emu, true),
    "os_unfair_lock_lock" | "os_unfair_lock_lock_with_options" => api_unfair_lock(emu),
    "os_unfair_lock_trylock" => api_unfair_trylock(emu),
    "os_unfair_lock_unlock" => api_unfair_unlock(emu),
    "os_unfair_lock_assert_owner" | "os_unfair_lock_assert_not_owner" => lock_assertion_stub(emu),
});

fn current_tid(emu: &Emu) -> u64 {
    emu.threads[emu.current_thread_id].id
}

/// Next thread (round-robin after the current one) waiting to own `addr`.
fn next_waiter(emu: &Emu, addr: u64) -> Option<usize> {
    let n = emu.threads.len();
    (1..=n)
        .map(|i| (emu.current_thread_id + i) % n)
        .find(|&i| emu.threads[i].blocked_on_lock == Some(addr))
}

/// Park the current thread until a release hands it `addr`.
fn block_on_lock(emu: &mut Emu, name: &str, addr: u64) {
    trace(emu, &format!("{}(0x{:x}) -> blocking", name, addr));
    let cur = emu.current_thread_id;
    emu.threads[cur].blocked_on_lock = Some(addr);
}

/// Complete a parked thread's lock call: it now runs with return value 0.
fn wake(emu: &mut Emu, idx: usize) {
    emu.threads[idx].blocked_on_lock = None;
    emu.threads[idx].regs_aarch64_mut().x[0] = 0;
}

// --- pthread_mutex -------------------------------------------------------

fn mutex_kind(emu: &Emu, mutex: u64) -> Result<u32, MemoryError> {
    match memory::read_u64(emu, mutex, 0)? & u32::MAX as u64 {
        SIG_RECURSIVE => Ok(RECURSIVE),
        SIG_ERRORCHECK => Ok(ERRORCHECK),
        _ => memory::read_u32(emu, mutex, KIND),
    }
}

fn mutex_owner(emu: &Emu, mutex: u64) -> Result<u64, MemoryError> {
    memory::read_u64(emu, mutex, OWNER)
}

// Publish the owner and recursion depth together before waking a waiter.
fn set_owner(emu: &mut Emu, mutex: u64, tid: u64) -> Result<(), MemoryError> {
    let mut fields = [0; (KIND - OWNER) as usize];
    fields[..size_of::<u64>()].copy_from_slice(&tid.to_le_bytes());
    fields[(COUNT - OWNER) as usize..].copy_from_slice(&u32::from(tid != 0).to_le_bytes());
    memory::write_field(emu, mutex, OWNER, &fields)
}

fn mutex_release(emu: &mut Emu, mutex: u64) -> Result<(), MemoryError> {
    if let Some(idx) = next_waiter(emu, mutex) {
        let tid = emu.threads[idx].id;
        set_owner(emu, mutex, tid)?;
        wake(emu, idx);
    } else {
        set_owner(emu, mutex, 0)?;
    }
    Ok(())
}

fn api_mutex_init(emu: &mut Emu) {
    let call = UnixApi;
    let m = api_try!(emu, call.arg(emu, 0));
    let attr = api_try!(emu, call.arg(emu, 1));
    let kind = if attr == 0 {
        NORMAL
    } else {
        api_try!(emu, memory::read_u32(emu, attr, ATTR_KIND))
    };
    let mut fields = [0; KIND as usize + size_of::<u32>()];
    fields[..size_of::<u64>()].copy_from_slice(&SIG_MUTEX.to_le_bytes());
    fields[KIND as usize..].copy_from_slice(&kind.to_le_bytes());
    api_try!(emu, memory::write(emu, m, &fields));
    trace(
        emu,
        &format!("pthread_mutex_init(0x{:x}, type={}) -> 0", m, kind),
    );
    call.set_return(emu, 0);
}

fn api_mutex_lock(emu: &mut Emu, try_only: bool) {
    let call = UnixApi;
    let mutex = api_try!(emu, call.arg(emu, 0));
    let tid = current_tid(emu);
    let owner = api_try!(emu, mutex_owner(emu, mutex));
    let name = if try_only {
        "pthread_mutex_trylock"
    } else {
        "pthread_mutex_lock"
    };
    let kind = api_try!(emu, mutex_kind(emu, mutex));
    let result = if owner == 0 {
        api_try!(emu, set_owner(emu, mutex, tid));
        0
    } else if owner == tid && kind == RECURSIVE {
        let count = api_try!(emu, memory::read_u32(emu, mutex, COUNT));
        if let Some(depth) = count.checked_add(1) {
            api_try!(
                emu,
                memory::write_field(emu, mutex, COUNT, &depth.to_le_bytes())
            );
            0
        } else {
            EAGAIN
        }
    } else if try_only {
        EBUSY
    } else if owner == tid && kind == ERRORCHECK {
        EDEADLK
    } else {
        block_on_lock(emu, name, mutex);
        return;
    };
    trace(emu, &format!("{name} mutex={mutex:#x} => {result}"));
    call.set_return(emu, result);
}

fn api_mutex_unlock(emu: &mut Emu) {
    let call = UnixApi;
    let m = api_try!(emu, call.arg(emu, 0));
    let tid = current_tid(emu);

    if api_try!(emu, mutex_owner(emu, m)) != tid && api_try!(emu, mutex_kind(emu, m)) != NORMAL {
        trace(emu, &format!("pthread_mutex_unlock(0x{:x}) -> EPERM", m));
        call.set_return(emu, EPERM);
        return;
    }
    let count = api_try!(emu, memory::read_u32(emu, m, COUNT));
    if count > 1 {
        api_try!(
            emu,
            memory::write_field(emu, m, COUNT, &(count - 1).to_le_bytes())
        );
    } else {
        api_try!(emu, mutex_release(emu, m));
    }
    trace(emu, &format!("pthread_mutex_unlock(0x{:x}) -> 0", m));
    call.set_return(emu, 0);
}

fn api_mutex_destroy(emu: &mut Emu) {
    let call = UnixApi;
    let m = api_try!(emu, call.arg(emu, 0));
    let ret = if api_try!(emu, mutex_owner(emu, m)) == 0 {
        0
    } else {
        EBUSY
    };
    trace(emu, &format!("pthread_mutex_destroy(0x{:x}) -> {}", m, ret));
    call.set_return(emu, ret);
}

fn api_mutexattr_init(emu: &mut Emu) {
    let call = UnixApi;
    let attr = api_try!(emu, call.arg(emu, 0));
    api_try!(
        emu,
        memory::write_field(emu, attr, ATTR_KIND, &NORMAL.to_le_bytes())
    );
    trace(emu, &format!("pthread_mutexattr_init(0x{:x}) -> 0", attr));
    call.set_return(emu, 0);
}

fn api_mutexattr_settype(emu: &mut Emu) {
    let call = UnixApi;
    let attr = api_try!(emu, call.arg(emu, 0));
    let kind = api_try!(emu, call.arg_u32(emu, 1));
    api_try!(
        emu,
        memory::write_field(emu, attr, ATTR_KIND, &kind.to_le_bytes())
    );
    trace(
        emu,
        &format!("pthread_mutexattr_settype(0x{:x}, {}) -> 0", attr, kind),
    );
    call.set_return(emu, 0);
}

fn api_mutexattr_gettype(emu: &mut Emu) {
    let call = UnixApi;
    let attr = api_try!(emu, call.arg(emu, 0));
    let out = api_try!(emu, call.arg(emu, 1));
    let kind = api_try!(emu, memory::read_u32(emu, attr, ATTR_KIND));
    api_try!(emu, memory::write(emu, out, &kind.to_le_bytes()));
    call.set_return(emu, 0);
}

// --- pthread_cond --------------------------------------------------------

/// Release the caller's mutex for a condition wait. False if it is not held
/// by the caller (EPERM, nothing released).
fn release_for_wait(emu: &mut Emu, name: &str, m: u64) -> Result<bool, MemoryError> {
    let call = UnixApi;
    if mutex_owner(emu, m)? != current_tid(emu) {
        trace(emu, &format!("{}(mutex=0x{:x}) -> EPERM", name, m));
        call.set_return(emu, EPERM);
        return Ok(false);
    }
    mutex_release(emu, m)?;
    Ok(true)
}

fn api_cond_wait(emu: &mut Emu) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg(emu, 0));
    let m = api_try!(emu, call.arg(emu, 1));
    if !api_try!(emu, release_for_wait(emu, "pthread_cond_wait", m)) {
        return;
    }
    trace(emu, &format!("pthread_cond_wait(0x{:x}) -> blocking", c));
    let cur = emu.current_thread_id;
    emu.threads[cur].cond_wait = Some((c, m));
}

/// Timed wait: release, then retake the mutex. Returns ETIMEDOUT once the
/// guest clock passes `abstime`, otherwise 0 (a spurious wakeup, which
/// callers must already handle), so it can never deadlock.
fn api_cond_timedwait(emu: &mut Emu) {
    let call = UnixApi;
    let m = api_try!(emu, call.arg(emu, 1));
    let abstime = api_try!(emu, call.arg(emu, 2));
    const NANOS_PER_SECOND: u64 = 1_000_000_000;
    let seconds = api_try!(emu, memory::read_u64(emu, abstime, 0)) as i64;
    let nanos = api_try!(emu, memory::read_u64(emu, abstime, size_of::<u64>() as u64));
    if nanos >= NANOS_PER_SECOND {
        call.set_return(emu, EINVAL);
        return;
    }
    if !api_try!(emu, release_for_wait(emu, "pthread_cond_timedwait", m)) {
        return;
    }
    let deadline = seconds.max(0) as u128 * NANOS_PER_SECOND as u128 + nanos as u128;
    let now = emu.guest_unix_time().as_nanos();
    let ret = if now >= deadline { ETIMEDOUT } else { 0 };
    trace(emu, &format!("pthread_cond_timedwait() -> {}", ret));

    let tid = current_tid(emu);
    if api_try!(emu, mutex_owner(emu, m)) == 0 {
        api_try!(emu, set_owner(emu, m, tid));
        call.set_return(emu, ret);
    } else {
        // ETIMEDOUT is lost if we have to wait for the mutex; 0 is still valid.
        block_on_lock(emu, "pthread_cond_timedwait", m);
    }
}

fn api_cond_wake(emu: &mut Emu, all: bool) {
    let call = UnixApi;
    let c = api_try!(emu, call.arg(emu, 0));
    let mut woken = 0;
    while let Some(idx) = cond_waiter(emu, c) {
        api_try!(emu, resume_cond_waiter(emu, idx));
        woken += 1;
        if !all {
            break;
        }
    }
    let name = if all {
        "pthread_cond_broadcast"
    } else {
        "pthread_cond_signal"
    };
    trace(emu, &format!("{}(0x{:x}) -> 0 woke {}", name, c, woken));
    call.set_return(emu, 0);
}

fn cond_waiter(emu: &Emu, c: u64) -> Option<usize> {
    let n = emu.threads.len();
    (1..=n)
        .map(|i| (emu.current_thread_id + i) % n)
        .find(|&i| emu.threads[i].cond_wait.is_some_and(|(cond, _)| cond == c))
}

/// A signalled waiter must retake its mutex before its wait returns.
fn resume_cond_waiter(emu: &mut Emu, idx: usize) -> Result<(), MemoryError> {
    let Some((_, mutex)) = emu.threads[idx].cond_wait else {
        return Ok(());
    };
    if mutex_owner(emu, mutex)? == 0 {
        let tid = emu.threads[idx].id;
        set_owner(emu, mutex, tid)?;
        wake(emu, idx);
    } else {
        emu.threads[idx].blocked_on_lock = Some(mutex);
    }
    emu.threads[idx].cond_wait = None;
    Ok(())
}

// --- os_unfair_lock (u32 owner, 0 = unlocked) ----------------------------

fn api_unfair_lock(emu: &mut Emu) {
    let call = UnixApi;
    let lock = api_try!(emu, call.arg(emu, 0));
    let tid = current_tid(emu) as u32;
    if api_try!(emu, memory::read_u32(emu, lock, 0)) == 0 {
        api_try!(emu, memory::write(emu, lock, &tid.to_le_bytes()));
        trace(emu, &format!("os_unfair_lock_lock(0x{:x})", lock));
        return;
    }
    // Relocking by the owner aborts natively; blocking surfaces it as a deadlock.
    block_on_lock(emu, "os_unfair_lock_lock", lock);
}

fn api_unfair_trylock(emu: &mut Emu) {
    let call = UnixApi;
    let lock = api_try!(emu, call.arg(emu, 0));
    let free = api_try!(emu, memory::read_u32(emu, lock, 0)) == 0;
    if free {
        let tid = current_tid(emu) as u32;
        api_try!(emu, memory::write(emu, lock, &tid.to_le_bytes()));
    }
    trace(
        emu,
        &format!("os_unfair_lock_trylock(0x{:x}) -> {}", lock, free),
    );
    call.set_return(emu, free as u64);
}

fn api_unfair_unlock(emu: &mut Emu) {
    let call = UnixApi;
    let lock = api_try!(emu, call.arg(emu, 0));
    match next_waiter(emu, lock) {
        Some(idx) => {
            let tid = emu.threads[idx].id as u32;
            api_try!(emu, memory::write(emu, lock, &tid.to_le_bytes()));
            wake(emu, idx);
        }
        None => {
            api_try!(emu, memory::write(emu, lock, &0u32.to_le_bytes()));
        }
    }
    trace(emu, &format!("os_unfair_lock_unlock(0x{:x})", lock));
}

fn sync_noop(emu: &mut Emu, name: &str) {
    let call = UnixApi;
    trace(emu, &format!("{}() -> 0", name));
    call.set_return(emu, 0);
}

fn lock_assertion_stub(_emu: &mut Emu) {}
