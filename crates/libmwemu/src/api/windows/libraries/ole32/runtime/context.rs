//! CoGetContextToken borrows the apartment's default IObjContext.
//! QueryInterface and AddRef give the caller a separate reference.

use serde::{Deserialize, Serialize};

use super::interface::{IID_IUNKNOWN, Interface, Method};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::{heap, memory};
use crate::windows::constants::errors::{E_NOINTERFACE, E_POINTER, S_OK};

pub(crate) const HOOK_MAP: &str = "ole32.IObjContext";
const IID_ICONTEXT: [u8; 16] = [0xc0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
const IID_IOBJCONTEXT: [u8; 16] = [0xc6, 1, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];

const CONTEXT: Interface = Interface::new(
    HOOK_MAP,
    &[
        Method::new("IObjContext::QueryInterface", 3, query_interface),
        Method::new("IObjContext::AddRef", 1, add_ref),
        Method::new("IObjContext::Release", 1, release),
        Method::new("IContext::SetProperty", 4, unsupported),
        Method::new("IContext::RemoveProperty", 2, unsupported),
        Method::new("IContext::GetProperty", 4, unsupported),
        Method::new("IContext::EnumContextProps", 2, unsupported),
        Method::new("IObjContext::Reserved1", 1, unsupported),
        Method::new("IObjContext::Reserved2", 1, unsupported),
        Method::new("IObjContext::Reserved3", 1, unsupported),
        Method::new("IObjContext::Reserved4", 1, unsupported),
        Method::new("IObjContext::Reserved5", 1, unsupported),
        Method::new("IObjContext::Reserved6", 1, unsupported),
        Method::new("IObjContext::Reserved7", 1, unsupported),
    ],
);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Owner {
    Mta,
    Sta(u64),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ObjectContext {
    owner: Option<Owner>,
    references: u32,
}

fn find(emu: &Emu, owner: Owner) -> Option<u64> {
    emu.com_contexts
        .iter()
        .find_map(|(&address, object)| (object.owner == Some(owner)).then_some(address))
}

pub(super) fn token(emu: &mut Emu, owner: Owner) -> Option<u64> {
    if let Some(address) = find(emu, owner) {
        return Some(address);
    }
    let base = CONTEXT.instance(emu)?;
    let width = memory::pointer_size(emu);
    let this = heap::heap_allocate(emu, 0, width)?;
    if !memory::write_pointer(emu, this, base + width) {
        heap::heap_free(emu, 0, this);
        return None;
    }
    emu.com_contexts.insert(
        this,
        ObjectContext {
            owner: Some(owner),
            references: 0,
        },
    );
    Some(this)
}

pub(super) fn detach(emu: &mut Emu, owner: Owner) {
    if let Some(address) = find(emu, owner)
        && let Some(object) = emu.com_contexts.get_mut(&address)
    {
        object.owner = None;
        collect(emu, address);
    }
}

fn collect(emu: &mut Emu, address: u64) {
    if emu
        .com_contexts
        .get(&address)
        .is_some_and(|object| object.owner.is_none() && object.references == 0)
    {
        emu.com_contexts.remove(&address);
        heap::heap_free(emu, 0, address);
    }
}

pub(crate) fn invoke(emu: &mut Emu, address: u64) {
    CONTEXT.invoke(emu, address, |emu, _, this| {
        emu.com_contexts.contains_key(&this)
    });
}

fn query_interface(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [this, iid, output] = call.args(emu)?;
    let Some(guid) = memory::read_array(emu, iid) else {
        return Ok(ApiExit::Return(E_POINTER));
    };
    let supported = matches!(guid, IID_IUNKNOWN | IID_ICONTEXT | IID_IOBJCONTEXT);
    if output == 0 || !memory::write_pointer(emu, output, if supported { this } else { 0 }) {
        return Ok(ApiExit::Return(E_POINTER));
    }
    if !supported {
        return Ok(ApiExit::Return(E_NOINTERFACE));
    }
    if let Some(object) = emu.com_contexts.get_mut(&this) {
        object.references = object.references.saturating_add(1);
    }
    Ok(ApiExit::Return(S_OK))
}

fn add_ref(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let Some(object) = emu.com_contexts.get_mut(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    object.references = object.references.saturating_add(1);
    Ok(ApiExit::Return(object.references as u64))
}

fn release(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let this = call.arg(emu, 0)?;
    let Some(object) = emu.com_contexts.get_mut(&this) else {
        return Ok(ApiExit::bad_address(emu));
    };
    object.references = object.references.saturating_sub(1);
    let remaining = object.references;
    collect(emu, this);
    Ok(ApiExit::Return(remaining as u64))
}

fn unsupported(_emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    Ok(ApiExit::Unsupported)
}
