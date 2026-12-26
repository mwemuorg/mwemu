use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::exception::{unwind_arm64, unwind64};
use crate::winapi::catalog::windows_exports;
use crate::windows::constants::errors::{STATUS_INVALID_PARAMETER, STATUS_SUCCESS};

fn RtlVirtualUnwind(emu: &mut Emu, call: WindowsAbi, library: &str) -> ApiResult {
    if emu.cfg.is_aarch64() {
        unwind_arm64::virtual_unwind(emu, call, library)
    } else {
        unwind64::virtual_unwind(emu, call, library)
    }
}

fn RtlAddGrowableFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [output, table, count, capacity, base, end] = call.args(emu)?;
    let count = count as u32;
    let capacity = capacity as u32;
    log_api!(
        emu,
        "output={output:#x} table={table:#x} count={count} capacity={capacity} base={base:#x} end={end:#x}"
    );
    if !emu
        .maps
        .validate_write_range(output, size_of::<u64>() as u64)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    if !emu.register_growable_functions(table, count, capacity, base, end) {
        return Ok(ApiExit::Return(STATUS_INVALID_PARAMETER));
    }
    // Use the guest table address as the opaque key for growth and deletion.
    if !emu.maps.write_qword(output, table) {
        emu.unregister_runtime_functions(table, true);
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(STATUS_SUCCESS))
}

fn RtlGrowFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    let count = call.arg_u32(emu, 1)?;
    log_api!(emu, "table={table:#x} count={count}");
    emu.grow_runtime_functions(table, count);
    Ok(ApiExit::Void)
}

fn RtlDeleteGrowableFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    log_api!(emu, "table={table:#x}");
    emu.unregister_runtime_functions(table, true);
    Ok(ApiExit::Void)
}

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

fn RtlInstallFunctionTableCallback(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [identifier, base, length, callback, context, _debugger_dll] = call.args(emu)?;
    let length = length as u32;
    let registered = emu.register_function_callback(identifier, base, length, callback, context);
    log_api!(
        emu,
        "identifier={identifier:#x} base={base:#x} length={length:#x} callback={callback:#x} context={context:#x} => {registered}"
    );
    Ok(ApiExit::Return(registered.into()))
}

fn RtlDeleteFunctionTable(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    let removed = emu.unregister_runtime_functions(table, false);
    log_api!(emu, "table={table:#x} => {removed}");
    Ok(ApiExit::Return(removed.into()))
}

fn RtlLookupFunctionEntry(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [pc, image_base, _history] = call.args(emu)?;
    let Ok(found) = emu.lookup_runtime_function(pc) else {
        return Ok(ApiExit::Stopped);
    };
    log_api!(emu, "pc=0x{:x}", pc);
    let result = found
        .and_then(|(base, entry)| emu.maps.write_qword(image_base, base).then_some(entry))
        .unwrap_or(0);
    Ok(ApiExit::Return(result))
}

windows_exports! {
    Ntdll, DYNAMIC_TABLES, |library, api| {
        RtlAddFunctionTable => RtlAddFunctionTable(),
        RtlInstallFunctionTableCallback => RtlInstallFunctionTableCallback(),
        RtlDeleteFunctionTable => RtlDeleteFunctionTable(),
        RtlLookupFunctionEntry => RtlLookupFunctionEntry(),
        RtlVirtualUnwind => RtlVirtualUnwind(library.name()),
    }
}

windows_exports! {
    Ntdll, GROWABLE_TABLES, {
        RtlAddGrowableFunctionTable => RtlAddGrowableFunctionTable(),
        RtlGrowFunctionTable => RtlGrowFunctionTable(),
        RtlDeleteGrowableFunctionTable => RtlDeleteGrowableFunctionTable(),
    }
}

windows_exports! {
    Ntdll, X64, |library, api| {
        RtlUnwind => unwind64::unwind(library.name(), api, false),
        RtlUnwindEx => unwind64::unwind(library.name(), api, true),
        __C_specific_handler => unwind64::c_specific_handler(library.name()),
        RtlDispatchException => unwind64::dispatch_exception_api(library.name()),
        RtlRaiseException => unwind64::raise_exception_api(library.name()),
    }
}
