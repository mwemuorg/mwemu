//! pthread lifecycle on top of the emulator thread scheduler: create, join,
//! exit, self, detach. Threads are interleaved by the multi-threaded run loop.

use super::libc_extra::trace;
use super::{THREAD_RETURN, sentinel_addr};
use crate::api::abi::unix::UnixApi;
use crate::api::dispatch::ApiExit;
use crate::api::unix::ApiResult;
use crate::api::unix::unix_exports;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::threading::context::ThreadContext;

const THREAD_STACK_SIZE: u64 = 0x80000; // macOS default for secondary threads
const EAGAIN: u64 = 35;
const ESRCH: u64 = 3;
const EDEADLK: u64 = 11;

unix_exports! {
    LibSystem, |_name| {
        pthread_create => api_pthread_create,
        pthread_join => api_pthread_join,
        pthread_exit => api_pthread_exit,
        pthread_self => api_pthread_self,
        pthread_detach => api_pthread_detach,
        pthread_equal => api_pthread_equal,
    }
}

fn api_pthread_create(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let thread_ptr = call.arg(emu, 0)?;
    let start = call.arg(emu, 2)?;
    let param = call.arg(emu, 3)?;

    let Some(thread_return) = sentinel_addr(emu, THREAD_RETURN) else {
        trace(emu, "pthread_create() -> EAGAIN (aarch64 only)");
        return Ok(ApiExit::Return(EAGAIN));
    };

    let id = 0x1000 + emu.threads.len() as u64;
    let stack = emu.maps.map(
        &format!("pthread_stack_{:x}", id),
        THREAD_STACK_SIZE,
        Permission::READ_WRITE,
    );

    let mut thread = ThreadContext::new(id, emu.cfg.arch);
    {
        let regs = thread.regs_aarch64_mut();
        *regs = *emu.regs_aarch64();
        regs.pc = start;
        regs.x[0] = param;
        regs.x[29] = 0;
        regs.x[30] = thread_return;
        regs.sp = (stack + THREAD_STACK_SIZE) & !0xf;
    }
    emu.threads.push(thread);
    emu.cfg.enable_threading = true;

    if thread_ptr != 0 {
        emu.maps.write_qword(thread_ptr, id);
    }
    trace(
        emu,
        &format!(
            "pthread_create(start=0x{:x}, arg=0x{:x}) -> 0 tid=0x{:x}",
            start, param, id
        ),
    );
    Ok(ApiExit::Return(0))
}

fn api_pthread_join(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let target = call.arg(emu, 0)?;
    let retval_ptr = call.arg(emu, 1)?;

    let Some(idx) = emu.threads.iter().position(|t| t.id == target) else {
        trace(emu, &format!("pthread_join(0x{:x}) -> ESRCH", target));
        return Ok(ApiExit::Return(ESRCH));
    };
    if idx == emu.current_thread_id {
        trace(emu, &format!("pthread_join(0x{:x}) -> EDEADLK", target));
        return Ok(ApiExit::Return(EDEADLK));
    }

    if let Some(value) = emu.threads[idx].exit_value {
        if retval_ptr != 0 {
            emu.maps.write_qword(retval_ptr, value);
        }
        trace(
            emu,
            &format!("pthread_join(0x{:x}) -> 0 retval=0x{:x}", target, value),
        );
        return Ok(ApiExit::Return(0));
    }

    // Block until the target exits; thread_exit() completes the call.
    trace(emu, &format!("pthread_join(0x{:x}) -> blocking", target));
    let cur = emu.current_thread_id;
    emu.threads[cur].joining = Some((target, retval_ptr));
    Ok(ApiExit::ControlTransferred)
}

fn api_pthread_exit(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let value = call.arg(emu, 0)?;
    thread_exit(emu, value);
    Ok(if emu.process_terminated {
        ApiExit::Stopped
    } else {
        ApiExit::ControlTransferred
    })
}

fn api_pthread_self(emu: &mut Emu, _call: UnixApi) -> ApiResult {
    let id = emu.threads[emu.current_thread_id].id;
    trace(emu, &format!("pthread_self() -> 0x{:x}", id));
    Ok(ApiExit::Return(id))
}

fn api_pthread_detach(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let target = call.arg(emu, 0)?;
    trace(emu, &format!("pthread_detach(0x{:x}) -> 0", target));
    Ok(ApiExit::Return(0))
}

fn api_pthread_equal(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let equal = (call.arg(emu, 0)? == call.arg(emu, 1)?) as u64;
    trace(emu, &format!("pthread_equal() -> {}", equal));
    Ok(ApiExit::Return(equal))
}

/// Finish the current thread with `value`, completing any pending joins on
/// it. Stops the emulator once no thread is left to run.
fn thread_exit(emu: &mut Emu, value: u64) {
    let cur = emu.current_thread_id;
    let tid = emu.threads[cur].id;
    emu.threads[cur].exit_value = Some(value);
    trace(
        emu,
        &format!("pthread_exit(0x{:x}) tid=0x{:x} finished", value, tid),
    );

    for i in 0..emu.threads.len() {
        let Some((target, retval_ptr)) = emu.threads[i].joining else {
            continue;
        };
        if target != tid {
            continue;
        }
        if retval_ptr != 0 {
            emu.maps.write_qword(retval_ptr, value);
        }
        emu.threads[i].joining = None;
        emu.threads[i].regs_aarch64_mut().x[0] = 0;
    }

    if emu.threads.iter().all(|t| t.exit_value.is_some()) {
        emu.stop();
    }
}
