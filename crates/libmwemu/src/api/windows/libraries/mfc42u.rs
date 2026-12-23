//! MFC 4.2 Unicode exports on x86.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;

windows_exports! {
    Mfc42u, EXPORTS, {
        AfxGetModuleState as "#1165" => module_state(),
    }
}

fn module_state(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // Only the default EXE module is modeled. Reserve the x86 AFX_MODULE_STATE
    // through m_dwVersion so the CRT can initialize it before AfxWinInit.
    const STATE: &str = "mfc42u_module_state";
    const VERSION_OFFSET: u64 = 0x2040;
    const STATE_SIZE: u64 = VERSION_OFFSET + size_of::<u32>() as u64;
    let address = if let Some(map) = emu.maps.get_map_by_name(STATE) {
        map.get_base()
    } else if let Some(map) = emu.maps.alloc_rw_pages(STATE, STATE_SIZE) {
        map.get_base()
    } else {
        return Ok(ApiExit::Unsupported);
    };
    log_api!(emu, "module_state={address:#x}");
    Ok(ApiExit::Return(address))
}
