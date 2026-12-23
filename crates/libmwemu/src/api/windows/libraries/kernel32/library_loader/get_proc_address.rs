use std::path::Path;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::windows::common::modules;
use crate::api::windows::export_index::{ExportIndexRegistry, IndexedExport};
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
    let resolve = |registry: &ExportIndexRegistry| {
        if ordinal {
            registry.resolve_ordinal_by_base(module, symbol as u32)
        } else {
            registry.resolve_name_by_base(module, &name)
        }
    };
    let mut result = resolve(&emu.export_indexes);
    if result == 0 {
        let target = emu.export_indexes.get_by_base(module).and_then(|exports| {
            if ordinal {
                exports.resolve_ordinal(symbol as u32)
            } else {
                exports.resolve_name_exact(&name)
            }
        });
        if let Some(host) = target.and_then(local_api_set_host)
            && emu.export_indexes.get_by_name(host).is_none()
            && Path::new(&emu.cfg.maps_folder).join(host).is_file()
            && emu.link_library(host) != 0
        {
            result = resolve(&emu.export_indexes);
        }
    }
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

// A delay-loaded DLL may forward an export before its API set host is mapped.
// Only load hosts from the emulator's own contract table.
fn local_api_set_host(target: &IndexedExport) -> Option<&'static str> {
    let IndexedExport::Forwarder { value } = target else {
        return None;
    };
    let (contract, symbol) = value.split_once('.')?;
    if symbol.is_empty() || !modules::is_api_set_contract(contract) {
        return None;
    }
    modules::api_set_hosts(contract).first().copied()
}
