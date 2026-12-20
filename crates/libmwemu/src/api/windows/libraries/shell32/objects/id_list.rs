use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::maps::mem64::Permission;
use crate::winapi::common::{buffers, memory};

const TERMINATOR: usize = size_of::<u16>();

fn item_size(emu: &Emu, at: u64) -> Option<usize> {
    if at == 0 {
        return None;
    }
    let size = u16::from_le_bytes(memory::read_array(emu, at)?) as usize;
    (size == 0 || (size >= TERMINATOR && emu.maps.can_access_range(at, size, Permission::READ)))
        .then_some(size)
}

struct List {
    last: u64,
    end: u64,
}

fn list(emu: &Emu, start: u64) -> Option<List> {
    let mut last = start;
    let mut end = start;
    loop {
        let size = item_size(emu, end)?;
        if size == 0 {
            return Some(List { last, end });
        }
        last = end;
        end = end.checked_add(size as u64)?;
    }
}

fn payload(emu: &Emu, pidl: u64) -> Option<Vec<u8>> {
    if pidl == 0 {
        return Some(Vec::new());
    }
    let length = usize::try_from(list(emu, pidl)?.end - pidl).ok()?;
    if length as u64 > emu.maps.max_alloc_size {
        return None;
    }
    memory::read_guest_bytes(emu, pidl, length)
}

fn store(emu: &mut Emu, first: &[u8], second: &[u8]) -> Option<u64> {
    let size = first
        .len()
        .checked_add(second.len())?
        .checked_add(TERMINATOR)?;
    let address = buffers::allocate(emu, size as u64, 16, 0, BufferKind::Task)?;
    let second_at = address + first.len() as u64;
    if (first.is_empty() || emu.maps.write_bytes(address, first))
        && (second.is_empty() || emu.maps.write_bytes(second_at, second))
        && emu.maps.write_word(second_at + second.len() as u64, 0)
    {
        Some(address)
    } else {
        buffers::free(emu, address, BufferKind::Task);
        None
    }
}

pub fn ILGetSize(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let pidl = call.arg(emu, 0)?;
    let size =
        list(emu, pidl).and_then(|value| u32::try_from(value.end - pidl + TERMINATOR as u64).ok());
    log_api!(emu, "pidl={pidl:#x}");
    Ok(ApiExit::Return(u64::from(size.unwrap_or(0))))
}

pub fn ILGetNext(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let pidl = call.arg(emu, 0)?;
    let next = item_size(emu, pidl)
        .filter(|&size| size != 0)
        .and_then(|size| pidl.checked_add(size as u64));
    log_api!(emu, "pidl={pidl:#x}");
    Ok(ApiExit::Return(next.unwrap_or(0)))
}

pub fn ILFindLastID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let pidl = call.arg(emu, 0)?;
    let last = list(emu, pidl).map_or(0, |list| list.last);
    log_api!(emu, "pidl={pidl:#x}");
    Ok(ApiExit::Return(last))
}

pub fn ILRemoveLastID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let pidl = call.arg(emu, 0)?;
    let removed = list(emu, pidl)
        .is_some_and(|list| list.last != list.end && emu.maps.write_word(list.last, 0));
    log_api!(emu, "pidl={pidl:#x}");
    Ok(ApiExit::Return(removed.into()))
}

pub(crate) fn clone_list(emu: &mut Emu, call: WindowsAbi, first_only: bool) -> ApiResult {
    let pidl = call.arg(emu, 0)?;
    let data = if pidl == 0 {
        None
    } else if first_only {
        item_size(emu, pidl).and_then(|size| memory::read_guest_bytes(emu, pidl, size))
    } else {
        payload(emu, pidl)
    };
    let result = data.and_then(|bytes| store(emu, &bytes, &[]));
    log_api!(emu, "pidl={pidl:#x}");
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

pub fn ILCombine(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [parent, child] = call.args(emu)?;
    let result = (|| {
        if parent == 0 && child == 0 {
            return None;
        }
        let parent = payload(emu, parent)?;
        let child = payload(emu, child)?;
        store(emu, &parent, &child)
    })();
    log_api!(emu, "parent={parent:#x} child={child:#x}");
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

pub fn ILAppendID(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [pidl, item, append] = call.args(emu)?;
    let result = (|| {
        if item == 0 {
            return Some(pidl);
        }
        let before = payload(emu, pidl)?;
        let size = item_size(emu, item)?;
        let added = memory::read_guest_bytes(emu, item, size)?;
        let result = if append as u32 != 0 {
            store(emu, &before, &added)
        } else {
            store(emu, &added, &before)
        }?;
        buffers::free(emu, pidl, BufferKind::Task);
        Some(result)
    })();
    log_api!(
        emu,
        "pidl={pidl:#x} item={item:#x} append={append:#x}",
        append = append as u32
    );
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

pub fn SHAlloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let result = buffers::allocate(emu, size, 16, 0, BufferKind::Task);
    log_api!(emu, "size={size}");
    Ok(ApiExit::Return(result.unwrap_or(0)))
}

pub(crate) fn free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "address={address:#x}");
    buffers::free(emu, address, BufferKind::Task);
    Ok(ApiExit::Void)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Comparison {
    FindChild,
    Equal,
    IsParent,
}

pub(crate) fn compare(emu: &mut Emu, call: WindowsAbi, operation: Comparison) -> ApiResult {
    let [parent, child] = call.args(emu)?;
    let immediate = operation == Comparison::IsParent && call.arg_u32(emu, 2)? != 0;
    log_api!(emu, "first_pidl={parent:#x} second_pidl={child:#x}");
    let result = (|| {
        if parent == 0 || child == 0 {
            return Some(0);
        }
        let prefix = payload(emu, parent)?;
        let contents = payload(emu, child)?;
        if !contents.starts_with(&prefix) {
            // Different binary identifiers can refer to the same namespace item.
            return None;
        }
        let suffix = &contents[prefix.len()..];
        Some(match operation {
            Comparison::Equal => u64::from(suffix.is_empty()),
            Comparison::FindChild => child + prefix.len() as u64,
            _ if immediate => u64::from(
                !suffix.is_empty()
                    && usize::from(u16::from_le_bytes([suffix[0], suffix[1]])) == suffix.len(),
            ),
            Comparison::IsParent => 1,
        })
    })();
    if let Some(value) = result {
        return Ok(ApiExit::Return(value));
    }
    Ok(ApiExit::Unsupported)
}
