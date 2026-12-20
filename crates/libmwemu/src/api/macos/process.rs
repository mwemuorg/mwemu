//! Process APIs: fork family, wait family and pid identity. The process model
//! itself (snapshot/restore, zombies) lives in `threading::process`.

use super::libc_extra::trace;
use crate::api::abi::unix::UnixApi;
use crate::api::dispatch::ApiExit;
use crate::api::unix;
use crate::api::unix::ApiResult;
use crate::api::unix::unix_exports;
use crate::emu::Emu;
use crate::threading::process::AtFork;

const RUSAGE_SIZE: u64 = 144;

unix_exports! {
    LibSystem, |_name| {
        fork => api_fork(_name),
        vfork => api_fork(_name),
        waitpid => api_waitpid,
        wait => api_wait,
        wait4 => api_wait4,
        getpid => unix::getpid,
        getppid => unix::getppid,
        pthread_atfork => api_pthread_atfork,
    }
}

fn api_fork(emu: &mut Emu, _call: UnixApi, name: &str) -> ApiResult {
    if !run_atfork(emu, AtForkPhase::Prepare) {
        return Ok(ApiExit::Stopped);
    }
    let parent = emu.processes.pid;
    let Ok(child) = emu.fork_begin() else {
        return Ok(ApiExit::Stopped);
    };
    if !run_atfork(emu, AtForkPhase::Child) {
        return Ok(ApiExit::Stopped);
    }
    trace(
        emu,
        &format!(
            "{}() pid {} -> running child pid {} to completion",
            name, parent, child
        ),
    );
    Ok(ApiExit::Return(0))
}

/// Shared by the wait family: reap a child, store its status, return its pid
/// (or -1 when there is no matching child).
fn reap_into(emu: &mut Emu, name: &str, pid: i64, status_ptr: u64) -> u64 {
    match emu.reap_child(pid) {
        Some((child, status)) => {
            if status_ptr != 0 {
                emu.maps.write_dword(status_ptr, status as u32);
            }
            trace(
                emu,
                &format!("{}({}) -> {} status=0x{:x}", name, pid, child, status),
            );
            child
        }
        None => {
            trace(emu, &format!("{}({}) -> -1 (no child)", name, pid));
            -1i64 as u64
        }
    }
}

fn api_waitpid(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let pid = call.arg_i32(emu, 0)? as i64;
    let status_ptr = call.arg(emu, 1)?;
    let ret = reap_into(emu, "waitpid", pid, status_ptr);
    Ok(ApiExit::Return(ret))
}

fn api_wait(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let status_ptr = call.arg(emu, 0)?;
    let ret = reap_into(emu, "wait", -1, status_ptr);
    Ok(ApiExit::Return(ret))
}

fn api_wait4(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let pid = call.arg_i32(emu, 0)? as i64;
    let status_ptr = call.arg(emu, 1)?;
    let rusage = call.arg(emu, 3)?;
    let ret = reap_into(emu, "wait4", pid, status_ptr);
    if rusage != 0 && ret != -1i64 as u64 {
        emu.maps.memset(rusage, 0, RUSAGE_SIZE as usize);
    }
    Ok(ApiExit::Return(ret))
}

fn api_pthread_atfork(emu: &mut Emu, call: UnixApi) -> ApiResult {
    let handlers = AtFork {
        prepare: call.arg(emu, 0)?,
        parent: call.arg(emu, 1)?,
        child: call.arg(emu, 2)?,
    };
    emu.processes.atfork.push(handlers);
    trace(
        emu,
        &format!(
            "pthread_atfork(prepare=0x{:x}, parent=0x{:x}, child=0x{:x}) -> 0",
            handlers.prepare, handlers.parent, handlers.child
        ),
    );
    Ok(ApiExit::Return(0))
}

pub(super) enum AtForkPhase {
    Prepare,
    Parent,
    Child,
}

/// Run the registered atfork handlers for `phase` on the calling thread:
/// prepare in reverse registration order, parent and child in order.
pub(super) fn run_atfork(emu: &mut Emu, phase: AtForkPhase) -> bool {
    let mut handlers: Vec<u64> = emu
        .processes
        .atfork
        .iter()
        .map(|h| match phase {
            AtForkPhase::Prepare => h.prepare,
            AtForkPhase::Parent => h.parent,
            AtForkPhase::Child => h.child,
        })
        .filter(|addr| *addr != 0)
        .collect();
    if matches!(phase, AtForkPhase::Prepare) {
        handlers.reverse();
    }
    if !handlers.is_empty() && !emu.cfg.arch.is_aarch64() {
        log::warn!("pthread_atfork handlers are only run on aarch64");
        return true;
    }
    for addr in handlers {
        trace(emu, &format!("atfork handler 0x{:x}", addr));
        if let Err(e) = emu.aarch64_call64(addr, &[]) {
            log::warn!("atfork handler {addr:#x} failed: {e}");
            if !emu.process_terminated && !emu.execution_stopped() {
                emu.stop();
            }
            return false;
        }
    }
    true
}
