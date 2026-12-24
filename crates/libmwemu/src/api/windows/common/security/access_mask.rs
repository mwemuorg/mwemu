use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE,
};

const GENERIC_RIGHTS: [u32; 4] = [GENERIC_READ, GENERIC_WRITE, GENERIC_EXECUTE, GENERIC_ALL];

pub(crate) fn granted(emu: &mut Emu, call: WindowsAbi, all: bool) -> ApiResult {
    let granted = call.arg_u32(emu, 0)?;
    let desired = call.arg_u32(emu, 1)?;
    let overlap = granted & desired;
    log_api!(emu, "granted={granted:#x} desired={desired:#x}");
    let result = if all {
        overlap == desired
    } else {
        overlap != 0
    };
    Ok(ApiExit::Return(result.into()))
}

pub(crate) fn map_generic_mask(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let destination = call.arg(emu, 0)?;
    let mapping = call.arg(emu, 1)?;
    let size = size_of::<u32>();
    log_api!(emu, "mask={destination:#x} mapping={mapping:#x}");
    let Some(mut mask) = emu.maps.read_dword(destination) else {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            destination,
            size,
            MemoryAccess::Read,
        );
        return Ok(ApiExit::after_exception(emu));
    };
    for (i, flag) in GENERIC_RIGHTS.into_iter().enumerate() {
        if mask & flag != 0 {
            let address = mapping.saturating_add((i * size) as u64);
            let Some(specific) = emu.maps.read_dword(address) else {
                emu.memory_exception(
                    ExceptionType::BadAddressDereferencing,
                    address,
                    size,
                    MemoryAccess::Read,
                );
                return Ok(ApiExit::after_exception(emu));
            };
            mask |= specific;
        }
    }
    mask &= !(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE | GENERIC_ALL);
    if !emu.maps.write_dword(destination, mask) {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            destination,
            size,
            MemoryAccess::Write,
        );
        return Ok(ApiExit::after_exception(emu));
    }
    Ok(ApiExit::Void)
}
