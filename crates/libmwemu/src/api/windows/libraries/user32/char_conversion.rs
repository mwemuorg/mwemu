use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_guest_bytes;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::{ERROR_INVALID_ADDRESS, ERROR_NOACCESS};

const MAX_CONVERSION_UNITS: usize = 1 << 20;

pub(crate) fn convert(
    emu: &mut Emu,
    call: WindowsAbi,
    from: Encoding,
    to: Encoding,
    counted: bool,
) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let destination = call.arg(emu, 1)?;
    let length = if counted {
        Some(call.arg_u32(emu, 2)? as usize)
    } else {
        None
    };
    if length.is_some_and(|n| n > MAX_CONVERSION_UNITS) {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "source={source:#x} destination={destination:#x}");
    let result = (|| {
        if source == 0 || destination == 0 {
            return Err(ERROR_NOACCESS);
        }
        if source == destination && from.width() != to.width() {
            return Err(ERROR_INVALID_ADDRESS);
        }
        let units = if let Some(n) = length {
            let size = n * from.width();
            let bytes = read_guest_bytes(emu, source, size).ok_or(ERROR_NOACCESS)?;
            if matches!(from, Encoding::Wide) {
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect()
            } else {
                bytes.iter().map(|b| from.decode_byte(*b)).collect()
            }
        } else {
            let mut units = from.read(emu, source)?;
            units.push(0);
            units
        };
        let bytes = to.encode(&units);
        if !bytes.is_empty()
            && (!emu
                .maps
                .validate_write_range(destination, bytes.len() as u64)
                || !emu.maps.write_bytes(destination, &bytes))
        {
            return Err(ERROR_NOACCESS);
        }
        Ok(())
    })();
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok().into()))
}
