use super::bounded::{read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::winapi::common::crt::{Runtime, record_errno};
use crate::windows::constants::crt::{EILSEQ, EINVAL};

pub(crate) fn convert(
    emu: &mut Emu,
    call: WindowsAbi,
    localized: bool,
    runtime: Runtime,
    to_wide: bool,
) -> ApiResult {
    let [destination, source, capacity] = call.args(emu)?;
    if localized {
        let _locale = call.arg(emu, 3)?;
    }
    log_api!(
        emu,
        "destination={destination:#x} source={source:#x} capacity={capacity}"
    );
    if source == 0 || (destination != 0 && capacity > i32::MAX as u64) {
        return Ok(conversion_error(emu, runtime, EINVAL));
    }
    // In the C locale one input unit produces one output unit. A null destination only counts.
    let (input_width, output_width) = if to_wide { (1, 2) } else { (2, 1) };
    let mut count = 0;
    while destination == 0 || count < capacity {
        let address = unit_address(source, count, input_width);
        let unit = match address.and_then(|ptr| read(emu, ptr, input_width).ok()) {
            Some(unit) => unit,
            None => {
                return Ok(fault(
                    emu,
                    address.unwrap_or(source),
                    input_width,
                    MemoryAccess::Read,
                ));
            }
        };
        if !to_wide && unit > u8::MAX as u16 {
            return Ok(conversion_error(emu, runtime, EILSEQ));
        }
        if destination != 0 {
            let address = unit_address(destination, count, output_width);
            if address.is_none_or(|ptr| write(emu, ptr, unit, output_width).is_err()) {
                return Ok(fault(
                    emu,
                    address.unwrap_or(destination),
                    output_width,
                    MemoryAccess::Write,
                ));
            }
        }
        if unit == 0 {
            break;
        }
        count += 1;
    }
    Ok(ApiExit::Return(count))
}

fn unit_address(base: u64, index: u64, width: usize) -> Option<u64> {
    base.checked_add(index.checked_mul(width as u64)?)
}

fn fault(emu: &mut Emu, address: u64, width: usize, access: MemoryAccess) -> ApiExit {
    emu.memory_exception(
        ExceptionType::BadAddressDereferencing,
        address,
        width,
        access,
    );
    ApiExit::after_exception(emu)
}

fn conversion_error(emu: &mut Emu, runtime: Runtime, error: i32) -> ApiExit {
    if record_errno(emu, runtime, error) {
        ApiExit::Return(u64::MAX)
    } else {
        ApiExit::after_exception(emu)
    }
}
