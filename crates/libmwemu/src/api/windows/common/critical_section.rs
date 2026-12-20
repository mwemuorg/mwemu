use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::windows::constants::errors::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Initialize,
    InitializeSpin,
    InitializeEx,
    SetSpin,
    Delete,
    Enter,
    TryEnter,
    Leave,
}

pub(crate) fn section(emu: &mut Emu, call: WindowsAbi, action: Action, native: bool) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let initialize = matches!(
        action,
        Action::Initialize | Action::InitializeSpin | Action::InitializeEx
    );
    let with_spin = matches!(
        action,
        Action::InitializeSpin | Action::InitializeEx | Action::SetSpin
    );
    let spin = if with_spin { call.arg_u32(emu, 1)? } else { 0 };
    let flags = if action == Action::InitializeEx {
        call.arg_u32(emu, 2)?
    } else {
        0
    };
    let width = pointer_size(emu);
    let size = 4 * width + 8;
    log_api!(emu, "section={ptr:#x} spin={spin} flags={flags:#x}");
    let mut result = None;
    let status = if ptr == 0 || !emu.maps.validate_write_range(ptr, size) {
        if !native {
            return Ok(ApiExit::bad_address(emu));
        }
        STATUS_ACCESS_VIOLATION
    } else if action == Action::SetSpin {
        let spin_address = ptr + size - width;
        result = read_pointer(emu, spin_address);
        write_pointer(emu, spin_address, u64::from(spin));
        STATUS_SUCCESS
    } else if initialize {
        if flags & !RTL_CRITICAL_SECTION_MODELED_FLAGS != 0 {
            return Ok(ApiExit::Unsupported);
        } else {
            emu.global_locks.crit_map.remove(&ptr);
            emu.maps.fill_range(ptr, 0, size as usize);
            write_pointer(emu, ptr, u64::MAX);
            emu.maps.write_dword(ptr + width, u32::MAX);
            write_pointer(emu, ptr + size - width, u64::from(spin));
            STATUS_SUCCESS
        }
    } else if action == Action::Delete {
        emu.global_locks.crit_map.remove(&ptr);
        emu.maps.fill_range(ptr, 0, size as usize);
        STATUS_SUCCESS
    } else {
        let tid = emu.current_thread().id;
        if action == Action::TryEnter {
            let available = emu
                .global_locks
                .crit_map
                .get(&ptr)
                .and_then(|cs| cs.owner_tid)
                .is_none_or(|owner| owner == tid);
            result = Some(u64::from(available && emu.global_locks.enter(ptr, tid)));
        } else if action == Action::Enter {
            if !emu.global_locks.enter(ptr, tid) {
                emu.current_thread_mut().blocked_on_cs = Some(ptr);
            }
        } else if let Some(next) = emu.global_locks.leave(ptr, tid)
            && let Some(thread) = emu.threads.iter_mut().find(|t| t.id == next)
        {
            thread.blocked_on_cs = None;
            thread.wake_tick = 0;
        }
        if let Some(state) = emu.global_locks.crit_map.get(&ptr) {
            let recursion = state.recursion_count as u32;
            let owner = state.owner_tid.unwrap_or(0);
            emu.maps.write_dword(ptr + width + 4, recursion);
            write_pointer(emu, ptr + width + 8, owner);
        }
        STATUS_SUCCESS
    };
    if native {
        return Ok(ApiExit::Return(status));
    } else if let Some(value) = result {
        return Ok(ApiExit::Return(value));
    } else if initialize && with_spin {
        return Ok(ApiExit::Return(u64::from(status == STATUS_SUCCESS)));
    }
    Ok(ApiExit::Void)
}

const RTL_CRITICAL_SECTION_FLAG_NO_DEBUG_INFO: u32 = 0x0100_0000;
const RTL_CRITICAL_SECTION_FLAG_DYNAMIC_SPIN: u32 = 0x0200_0000;
const RTL_CRITICAL_SECTION_MODELED_FLAGS: u32 =
    RTL_CRITICAL_SECTION_FLAG_NO_DEBUG_INFO | RTL_CRITICAL_SECTION_FLAG_DYNAMIC_SPIN;
