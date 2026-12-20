use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;

#[derive(Clone, Copy)]
enum Operation {
    Copy,
    Fill,
    Zero,
    SecureZero,
    Compare,
}

pub(crate) fn matching_prefix(emu: &Emu, left: u64, right: u64, length: u64) -> Option<u64> {
    for offset in 0..length {
        let a = emu.maps.read_byte(left.checked_add(offset)?)?;
        let b = emu.maps.read_byte(right.checked_add(offset)?)?;
        if a != b {
            return Some(offset);
        }
    }
    Some(length)
}

fn memory_operation(emu: &mut Emu, call: WindowsAbi, operation: Operation) -> ApiResult {
    let dest = call.arg(emu, 0)?;
    let result = match operation {
        Operation::Copy => {
            let source = call.arg(emu, 1)?;
            let size = call.arg(emu, 2)?;
            emu.maps
                .copy_range(dest, source, size as usize)
                .then_some(0)
        }
        Operation::Fill => {
            let size = call.arg(emu, 1)?;
            let value = call.arg_u8(emu, 2)?;
            emu.maps.fill_range(dest, value, size as usize).then_some(0)
        }
        Operation::Zero | Operation::SecureZero => {
            let size = call.arg(emu, 1)?;
            let result = if matches!(operation, Operation::SecureZero) {
                dest
            } else {
                0
            };
            emu.maps
                .fill_range(dest, 0, size as usize)
                .then_some(result)
        }
        Operation::Compare => {
            let other = call.arg(emu, 1)?;
            let size = call.arg(emu, 2)?;
            matching_prefix(emu, dest, other, size)
        }
    };
    if let Some(result) = result {
        return Ok(ApiExit::Return(result));
    }
    Ok(ApiExit::bad_address(emu))
}

windows_exports! {
    Ntdll, EXPORTS, {
        CopyMemoryNonTemporal => memory_operation(Operation::Copy) trace("destination source size", false),
        RtlCopyMemory => memory_operation(Operation::Copy) trace("destination source size", false),
        RtlMoveMemory => memory_operation(Operation::Copy) trace("destination source size", false),
        CopyMemory => memory_operation(Operation::Copy) trace("destination source size", false),
        MoveMemory => memory_operation(Operation::Copy) trace("destination source size", false),
        RtlFillMemory => memory_operation(Operation::Fill) trace("destination size value", false),
        FillMemory => memory_operation(Operation::Fill) trace("destination size value", false),
        RtlZeroMemory => memory_operation(Operation::Zero) trace("destination size", false),
        ZeroMemory => memory_operation(Operation::Zero) trace("destination size", false),
        RtlSecureZeroMemory => memory_operation(Operation::SecureZero) trace("destination size", true),
        RtlCompareMemory => memory_operation(Operation::Compare) trace("source1 source2 size", true),
    }
}
