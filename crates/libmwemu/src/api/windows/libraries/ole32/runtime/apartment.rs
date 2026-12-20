use std::collections::btree_map::Entry;

use serde::{Deserialize, Serialize};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::errors::{
    E_OUTOFMEMORY, HRESULT_E_INVALID_ARG, RPC_E_CALL_COMPLETE, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Apartment {
    mode: u32,
    references: u32,
    ole_references: u32,
}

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
    let mode = flags & COINIT_APARTMENTTHREADED;
    let thread = emu.current_thread().id;
    let status = if reserved != 0
        || flags & !(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE | COINIT_SPEED_OVER_MEMORY)
            != 0
    {
        HRESULT_E_INVALID_ARG
    } else {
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
    };
    log_api!(
        emu,
        "reserved={reserved:#x} flags={flags:#x} thread={thread} status={status:#x}"
    );

    Ok(ApiExit::Return(status))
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
            slot.remove();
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
