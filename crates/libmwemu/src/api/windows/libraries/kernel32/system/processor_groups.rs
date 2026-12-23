use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::pointer_size;
use crate::windows::constants::errors::*;
use crate::windows::constants::system::*;
use crate::windows::structures::{ACTIVE_PROCESSOR_MASK, PROCESSORS};

pub(crate) fn GetActiveProcessorGroupCount(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    log_api!(emu, "processor group count: 1");
    Ok(ApiExit::Return(1))
}
pub(crate) use GetActiveProcessorGroupCount as GetMaximumProcessorGroupCount;

// One package and one NUMA node, with one logical processor per core.
fn topology(width: usize, filter: Option<u32>) -> Vec<u8> {
    const RELATION_HEADER: usize = 2 * size_of::<u32>();
    const GROUP_DATA: usize = 24;
    const GROUP_MASK_OFFSET: usize = 40;
    const CLASSIC_UNION: usize = 16;
    let active = ACTIVE_PROCESSOR_MASK as u64;
    let mut result = Vec::new();
    let mut append = |relation: u32, mask: u64| {
        if let Some(request) = filter {
            if request != RELATION_ALL && request != relation {
                return;
            }
            let group = relation == RELATION_GROUP;
            let size =
                RELATION_HEADER + GROUP_DATA + width + if group { GROUP_MASK_OFFSET } else { 8 };
            result.extend(relation.to_le_bytes());
            result.extend((size as u32).to_le_bytes());
            let mut payload = [0u8; GROUP_DATA];
            if group {
                payload[..2].copy_from_slice(&1u16.to_le_bytes());
                payload[2..4].copy_from_slice(&1u16.to_le_bytes());
            } else {
                payload[GROUP_DATA - 2..].copy_from_slice(&1u16.to_le_bytes());
            }
            result.extend(payload);
            if group {
                let mut info = [0u8; GROUP_MASK_OFFSET];
                info[..2].fill(PROCESSORS as u8);
                result.extend(info);
            }
            result.extend_from_slice(&mask.to_le_bytes()[..width]);
            if !group {
                // GROUP_AFFINITY has one group number and three reserved words.
                result.extend([0; 8]);
            }
        } else {
            result.extend_from_slice(&mask.to_le_bytes()[..width]);
            result.extend(relation.to_le_bytes());
            result.resize(
                result.len().next_multiple_of(size_of::<u64>()) + CLASSIC_UNION,
                0,
            );
        }
    };
    for index in 0..PROCESSORS {
        append(RELATION_PROCESSOR_CORE, 1 << index);
    }
    append(RELATION_NUMA_NODE, active);
    append(RELATION_PROCESSOR_PACKAGE, active);
    if filter.is_some() {
        append(RELATION_GROUP, active);
    }
    result
}

pub(crate) fn logical_processors(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let (filter, buffer, length) = if extended {
        let [kind, buffer, length] = call.args(emu)?;
        (Some(kind as u32), buffer, length)
    } else {
        let [buffer, length] = call.args(emu)?;
        (None, buffer, length)
    };
    let bytes = topology(pointer_size(emu) as usize, filter);
    if bytes.is_empty() {
        return Ok(ApiExit::Unsupported);
    }
    let result = (|| {
        if length == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let capacity = emu.maps.read_dword(length).ok_or(ERROR_NOACCESS)? as usize;
        if !emu.maps.write_dword(length, bytes.len() as u32) {
            return Err(ERROR_NOACCESS);
        }
        if capacity < bytes.len() {
            return Err(ERROR_INSUFFICIENT_BUFFER);
        }
        if buffer == 0 || !emu.maps.write_bytes(buffer, &bytes) {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    log_api!(
        emu,
        "relationship={filter:?} buffer={buffer:#x} length={length:#x} result={result:?}"
    );
    if let Err(code) = result {
        emu.set_last_error(code);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}
