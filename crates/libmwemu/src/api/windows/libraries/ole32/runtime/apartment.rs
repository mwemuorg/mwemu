use std::collections::btree_map::Entry;

use serde::{Deserialize, Serialize};

use super::context::{self, Owner};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::windows::constants::errors::{
    CO_E_NOTINITIALIZED, E_OUTOFMEMORY, E_POINTER, HRESULT_E_INVALID_ARG, RPC_E_CALL_COMPLETE,
    RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Apartment {
    mode: u32,
    references: u32,
    ole_references: u32,
}

const RO_INIT_SINGLETHREADED: u32 = 0;
const RO_INIT_MULTITHREADED: u32 = 1;
const COINIT_MULTITHREADED: u32 = 0;
const COINIT_APARTMENTTHREADED: u32 = 2;
const COINIT_DISABLE_OLE1DDE: u32 = 4;
const COINIT_SPEED_OVER_MEMORY: u32 = 8;
const OLE_MAJOR_VERSION: u64 = 23;
const OLE_BUILD: u64 = 639;

pub(crate) fn initialize(emu: &mut Emu, call: WindowsAbi, extended: bool, ole: bool) -> ApiResult {
    let reserved = call.arg(emu, 0)?;
    let flags = if extended {
        call.arg_u32(emu, 1)?
    } else {
        COINIT_APARTMENTTHREADED
    };
    let status = if reserved != 0
        || flags & !(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE | COINIT_SPEED_OVER_MEMORY)
            != 0
    {
        HRESULT_E_INVALID_ARG
    } else {
        enter(emu, flags & COINIT_APARTMENTTHREADED, ole)
    };
    log_api!(
        emu,
        "reserved={reserved:#x} flags={flags:#x} thread={} status={status:#x}",
        emu.current_thread().id
    );
    Ok(ApiExit::Return(status))
}

pub(crate) fn initialize_winrt(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let kind = call.arg_u32(emu, 0)?;
    let status = match kind {
        RO_INIT_SINGLETHREADED => enter(emu, COINIT_APARTMENTTHREADED, false),
        RO_INIT_MULTITHREADED => enter(emu, COINIT_MULTITHREADED, false),
        _ => HRESULT_E_INVALID_ARG,
    };
    log_api!(
        emu,
        "init_type={kind} thread={} status={status:#x}",
        emu.current_thread().id
    );
    Ok(ApiExit::Return(status))
}

fn enter(emu: &mut Emu, mode: u32, ole: bool) -> u64 {
    let thread = emu.current_thread().id;
    match emu.com_apartments.entry(thread) {
        Entry::Vacant(slot) => {
            slot.insert(Apartment {
                mode,
                references: 1,
                ole_references: u32::from(ole),
            });
            S_OK
        }
        Entry::Occupied(mut slot) => {
            let apartment = slot.get_mut();
            if apartment.mode != mode {
                RPC_E_CHANGED_MODE
            } else if let Some(n) = apartment.references.checked_add(1) {
                apartment.references = n;
                let first_ole = ole && apartment.ole_references == 0;
                if ole {
                    apartment.ole_references += 1;
                }
                if first_ole { S_OK } else { S_FALSE }
            } else {
                E_OUTOFMEMORY
            }
        }
    }
}

pub(crate) fn context_token(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let thread = emu.current_thread().id;
    log_api!(emu, "token={output:#x} thread={thread}");
    if output == 0 || !writable_pointer(emu, output) {
        return Ok(ApiExit::Return(E_POINTER));
    }
    let owner = if emu
        .com_apartments
        .get(&thread)
        .is_some_and(|apt| apt.mode == COINIT_APARTMENTTHREADED)
    {
        Owner::Sta(thread)
    } else if has_mta(emu) {
        // A thread without an explicit apartment can implicitly join the process MTA.
        Owner::Mta
    } else {
        return Ok(ApiExit::Return(CO_E_NOTINITIALIZED));
    };
    let Some(token) = context::token(emu, owner) else {
        return Ok(ApiExit::Return(E_OUTOFMEMORY));
    };
    if !write_pointer(emu, output, token) {
        return Ok(ApiExit::Return(E_POINTER));
    }
    Ok(ApiExit::Return(S_OK))
}

fn has_mta(emu: &Emu) -> bool {
    emu.com_apartments
        .values()
        .any(|apt| apt.mode == COINIT_MULTITHREADED)
}

pub(crate) fn uninitialize(emu: &mut Emu, _call: WindowsAbi, ole: bool) -> ApiResult {
    let thread = emu.current_thread().id;
    if let Entry::Occupied(mut slot) = emu.com_apartments.entry(thread)
        && (!ole || slot.get().ole_references != 0)
    {
        if ole {
            slot.get_mut().ole_references -= 1;
        }
        if slot.get().references <= 1 {
            let apartment = slot.remove();
            if apartment.mode == COINIT_APARTMENTTHREADED {
                context::detach(emu, Owner::Sta(thread));
            } else if !has_mta(emu) {
                context::detach(emu, Owner::Mta);
            }
        } else {
            slot.get_mut().references -= 1;
        }
    }
    log_api!(emu, "thread={thread}");
    Ok(ApiExit::Void)
}

pub fn OleBuildVersion(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return((OLE_MAJOR_VERSION << 16) | OLE_BUILD))
}

pub fn CoTestCancel(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu);
    Ok(ApiExit::Return(RPC_E_CALL_COMPLETE))
}
