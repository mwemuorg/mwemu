//! Anonymous jobs for child processes managed by this guest.

use super::{can_query_process, query_current_process};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::maps::mem64::Permission;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::*;

fn fail(emu: &mut Emu, error: u64) -> ApiResult {
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

pub(super) fn create(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [attributes, name] = call.args(emu)?;
    log_api!(emu, "attributes={attributes:#x} name={name:#x}");
    if attributes != 0 || name != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let job = emu
        .handle_management
        .insert_native_object(NativeObject::Job);
    emu.handle_management
        .completions
        .jobs
        .entry(job)
        .or_default();
    Ok(ApiExit::Return(job))
}

pub(super) fn configure(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let job = call.arg(emu, 0)?;
    let class = call.arg_u32(emu, 1)? as u64;
    let info = call.arg(emu, 2)?;
    let length = call.arg_u32(emu, 3)?;
    log_api!(
        emu,
        "job={job:#x} class={class} information={info:#x} length={length}"
    );
    let width = pointer_size(emu);
    let Some(state) = emu.handle_management.completions.jobs.get(&job) else {
        return fail(emu, ERROR_INVALID_HANDLE);
    };
    match class {
        JOB_OBJECT_ASSOCIATE_COMPLETION_PORT_INFORMATION => {
            if length as u64 != 2 * width {
                return fail(emu, ERROR_BAD_LENGTH);
            }
            if state.port.is_some() {
                return fail(emu, ERROR_INVALID_PARAMETER);
            }
            let Some(key) = read_pointer(emu, info) else {
                return fail(emu, ERROR_NOACCESS);
            };
            let Some(port) = info.checked_add(width).and_then(|at| read_pointer(emu, at)) else {
                return fail(emu, ERROR_NOACCESS);
            };
            if emu.handle_management.native_object(port) != Some(NativeObject::IoCompletion) {
                return fail(emu, ERROR_INVALID_HANDLE);
            }
            let members: Vec<_> = state.members.iter().copied().collect();
            let completions = &mut emu.handle_management.completions;
            if let Some(state) = completions.jobs.get_mut(&job) {
                state.port = Some((port, key));
            }
            for pid in members {
                completions.child_added(job, pid);
            }
        }
        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION => {
            let size = if emu.cfg.arch.is_64bits() {
                JOB_OBJECT_EXTENDED_LIMIT_SIZE64
            } else {
                JOB_OBJECT_EXTENDED_LIMIT_SIZE32
            };
            if length != size {
                return fail(emu, ERROR_BAD_LENGTH);
            }
            if !emu
                .maps
                .can_access_range(info, size as usize, Permission::READ)
            {
                return fail(emu, ERROR_NOACCESS);
            }
            let Some(flags) = emu.maps.read_dword(info + JOB_OBJECT_LIMIT_FLAGS_OFFSET) else {
                return fail(emu, ERROR_NOACCESS);
            };
            if flags & !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0 {
                return Ok(ApiExit::Unsupported);
            }
            if let Some(state) = emu.handle_management.completions.jobs.get_mut(&job) {
                state.kill_on_close = flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0;
            }
        }
        _ => return Ok(ApiExit::Unsupported),
    }
    Ok(ApiExit::Return(1))
}

pub(super) fn assign(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [job, process] = call.args(emu)?;
    log_api!(emu, "job={job:#x} process={process:#x}");
    if !emu.handle_management.completions.jobs.contains_key(&job) {
        return fail(emu, ERROR_INVALID_HANDLE);
    }
    if query_current_process(emu, process) {
        return Ok(ApiExit::Unsupported);
    }
    let Some(child) = emu.handle_management.child_for_handle(process, false) else {
        return fail(emu, ERROR_INVALID_HANDLE);
    };
    let pid = child.pid;
    const REQUIRED: u32 = PROCESS_SET_QUOTA | PROCESS_TERMINATE;
    if child.exit_code.is_some()
        || emu
            .handle_management
            .process_access(process)
            .is_none_or(|access| access & REQUIRED != REQUIRED)
        || emu
            .handle_management
            .completions
            .jobs
            .values()
            .any(|state| state.members.contains(&pid))
    {
        return fail(emu, ERROR_ACCESS_DENIED);
    }
    let completions = &mut emu.handle_management.completions;
    if let Some(state) = completions.jobs.get_mut(&job) {
        state.members.insert(pid);
        completions.child_added(job, pid);
    }
    Ok(ApiExit::Return(1))
}

pub(super) fn membership(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [process, job, output] = call.args(emu)?;
    log_api!(emu, "process={process:#x} job={job:#x} output={output:#x}");
    let jobs = &emu.handle_management.completions.jobs;
    if job != 0 && !jobs.contains_key(&job) {
        return fail(emu, ERROR_INVALID_HANDLE);
    }
    let member = if let Some(child) = emu.handle_management.child_for_handle(process, false) {
        jobs.iter()
            .any(|(&id, state)| (job == 0 || id == job) && state.members.contains(&child.pid))
    } else if query_current_process(emu, process) {
        false
    } else {
        return fail(emu, ERROR_INVALID_HANDLE);
    };
    if !can_query_process(emu, process) {
        return fail(emu, ERROR_ACCESS_DENIED);
    }
    if output == 0 || !emu.maps.write_dword(output, member as u32) {
        return fail(emu, ERROR_NOACCESS);
    }
    Ok(ApiExit::Return(1))
}
