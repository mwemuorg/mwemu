use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{heap, trace};

fn GdipAlloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let address = heap::heap_allocate(emu, 0, size).unwrap_or(0);
    log_api!(emu, "size={size} => {address:#x}");
    Ok(ApiExit::Return(address))
}

fn GdipFree(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "address={address:#x}");
    if address != 0 && !heap::heap_free(emu, 0, address) {
        trace::warning(emu, format_args!("unknown allocation {address:#x}"));
    }
    Ok(ApiExit::Void)
}

windows_exports! {
    GdiPlus, EXPORTS, {
        GdipAlloc => GdipAlloc(),
        GdipFree => GdipFree(),
    }
}
