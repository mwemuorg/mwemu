use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::unwind64;
use crate::winapi::catalog::windows_exports;

fn RtlAddFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    let count = call.arg_u32(emu, 1)?;
    let base = call.arg(emu, 2)?;
    let registered = emu.register_runtime_functions(table, count, base);
    log_api!(
        emu,
        "table={table:#x} count={count} base={base:#x} => {registered}"
    );
    Ok(ApiExit::Return(registered.into()))
}

fn RtlDeleteFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    let removed = emu.unregister_runtime_functions(table);
    log_api!(emu, "table={table:#x} => {removed}");
    Ok(ApiExit::Return(removed.into()))
}

fn RtlLookupFunctionEntry(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [pc, image_base, _history] = call.args(emu)?;
    let found = emu.runtime_function_entry(pc);
    log_api!(emu, "pc=0x{:x}", pc);
    let result = found
        .and_then(|(base, entry)| emu.maps.write_qword(image_base, base).then_some(entry))
        .unwrap_or(0);
    Ok(ApiExit::Return(result))
}

windows_exports! {
    Ntdll, X64, |library, api| {
        RtlAddFunctionTable => RtlAddFunctionTable(),
        RtlDeleteFunctionTable => RtlDeleteFunctionTable(),
        RtlLookupFunctionEntry => RtlLookupFunctionEntry(),
        RtlUnwind => unwind64::unwind(library.name(), api, false),
        RtlUnwindEx => unwind64::unwind(library.name(), api, true),
        RtlVirtualUnwind => unwind64::virtual_unwind(library.name()),
        __C_specific_handler => unwind64::c_specific_handler(library.name()),
        RtlDispatchException => unwind64::dispatch_exception_api(library.name()),
        RtlRaiseException => unwind64::raise_exception_api(library.name()),
    }
}
