use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::errors::{ERROR_MOD_NOT_FOUND, ERROR_PROC_NOT_FOUND};

pub(crate) fn GetProcAddress(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let module = call.arg(emu, 0)?;
    let symbol = call.arg(emu, 1)?;
    let ordinal = symbol <= u16::MAX as u64;
    let name = if ordinal {
        format!("#{symbol}")
    } else {
        emu.maps.read_string(symbol)
    };
    let result = if ordinal {
        emu.export_indexes
            .resolve_ordinal_by_base(module, symbol as u32)
    } else {
        emu.export_indexes.resolve_name_by_base(module, &name)
    };
    if result == 0 {
        let error = if emu.export_indexes.get_by_base(module).is_some() {
            ERROR_PROC_NOT_FOUND
        } else {
            ERROR_MOD_NOT_FOUND
        };
        emu.set_last_error(error);
    }
    log_api!(emu, "module=0x{:x} name={} => 0x{:x}", module, name, result);

    Ok(ApiExit::Return(result))
}
