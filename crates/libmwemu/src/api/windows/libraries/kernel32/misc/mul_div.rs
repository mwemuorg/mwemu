use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;

pub(crate) fn MulDiv(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let product = i64::from(call.arg_i32(emu, 0)?) * i64::from(call.arg_i32(emu, 1)?);
    let divisor = i64::from(call.arg_i32(emu, 2)?);
    let value = if divisor == 0 {
        -1
    } else {
        let magnitude = (product.abs() + divisor.abs() / 2) / divisor.abs();
        i32::try_from(magnitude)
            .map(|v| {
                if (product < 0) != (divisor < 0) {
                    -v
                } else {
                    v
                }
            })
            .unwrap_or(-1)
    };
    log_api!(emu, "product={} divisor={} = {}", product, divisor, value);
    Ok(ApiExit::Return(u64::from(value as u32)))
}
