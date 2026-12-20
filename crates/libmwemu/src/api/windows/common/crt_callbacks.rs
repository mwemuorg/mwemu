use crate::api::abi::windows::WindowsAbi;
use crate::api::abi::windows::call_guest;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{
    buffers,
    crt::Runtime,
    crt_stdio,
    memory::{pointer_size, read_pointer, write_pointer},
    threads,
};

fn invoke(emu: &mut Emu, callback: u64) -> Result<u32, ()> {
    let result = call_guest(emu, callback, []).map(|value| value as u32);
    result.map_err(|error| {
        log::warn!("CRT callback {callback:#x}: {error}");
        emu.stop();
    })
}

fn initializers(emu: &mut Emu, call: WindowsAbi, with_result: bool) -> ApiResult {
    let mut slot = call.arg(emu, 0)?;
    let end = call.arg(emu, 1)?;
    let width = pointer_size(emu);
    while slot < end {
        let Some(callback) = read_pointer(emu, slot) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if callback != 0 {
            let result = invoke(emu, callback);
            match result {
                Ok(value) if with_result && value != 0 => {
                    return Ok(ApiExit::Return(value.into()));
                }
                Ok(_) => {}
                Err(()) => return Ok(ApiExit::Stopped),
            }
        }
        let Some(next) = slot.checked_add(width) else {
            return Ok(ApiExit::bad_address(emu));
        };
        slot = next;
    }
    Ok(if with_result {
        ApiExit::Return(0)
    } else {
        ApiExit::Void
    })
}

const ONEXIT_FIELDS: u64 = 3;
const INITIAL_ONEXIT_CAPACITY: u64 = 32;

fn initialize_onexit(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    let width = pointer_size(emu);
    let size = (ONEXIT_FIELDS * width) as usize;
    if table == 0 {
        return Ok(ApiExit::Return(u32::MAX as u64));
    }
    let (Some(first), Some(end)) = (
        read_pointer(emu, table),
        table
            .checked_add(2 * width)
            .and_then(|p| read_pointer(emu, p)),
    ) else {
        return Ok(ApiExit::bad_address(emu));
    };
    if first != end {
        return Ok(ApiExit::Return(0));
    }
    if !emu.maps.write_bytes(
        table,
        &[0; ONEXIT_FIELDS as usize * size_of::<u64>()][..size],
    ) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(0))
}

fn append(emu: &mut Emu, table: u64, callback: u64) -> Result<bool, ()> {
    let width = pointer_size(emu);
    if table == 0 {
        return Ok(false);
    }
    if !emu.maps.validate_write_range(table, ONEXIT_FIELDS * width) {
        return Err(());
    }
    let (Some(mut first), Some(mut last), Some(mut end)) = (
        read_pointer(emu, table),
        read_pointer(emu, table + width),
        read_pointer(emu, table + 2 * width),
    ) else {
        return Err(());
    };
    if first > last
        || last > end
        || !(last - first).is_multiple_of(width)
        || !(end - first).is_multiple_of(width)
    {
        return Ok(false);
    }
    if last == end {
        let used = last - first;
        let Some(capacity) = used.max(INITIAL_ONEXIT_CAPACITY * width / 2).checked_mul(2) else {
            return Ok(false);
        };
        let allocation = if first == 0 {
            buffers::allocate(emu, capacity, width, 0, BufferKind::Crt)
        } else {
            buffers::reallocate(emu, first, capacity, BufferKind::Crt)
        };
        let Some(base) = allocation else {
            return Ok(false);
        };
        first = base;
        last = base + used;
        end = base + capacity;
    }
    if !write_pointer(emu, last, callback)
        || !write_pointer(emu, table, first)
        || !write_pointer(emu, table + width, last + width)
        || !write_pointer(emu, table + 2 * width, end)
    {
        return Err(());
    }
    Ok(true)
}

fn global_table(emu: &mut Emu, runtime: Runtime) -> Option<u64> {
    let name = match runtime {
        Runtime::Msvcrt => "msvcrt_onexit_table",
        Runtime::Ucrt => "ucrt_onexit_table",
    };
    if let Some(map) = emu.maps.get_map_by_name(name) {
        return Some(map.get_base());
    }
    let size = ONEXIT_FIELDS * pointer_size(emu);
    let address = emu.maps.alloc(size)?;
    emu.maps
        .create_map(name, address, size, Permission::READ_WRITE)
        .ok()?;
    Some(address)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Registration {
    Table,
    AtExit,
    OnExit,
}

fn register(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    operation: Registration,
) -> ApiResult {
    let arg = call.arg(emu, 0)?;
    let (table, callback) = if operation == Registration::Table {
        (arg, call.arg(emu, 1)?)
    } else {
        (global_table(emu, runtime).unwrap_or(0), arg)
    };
    let result = match append(emu, table, callback) {
        Ok(true) if operation == Registration::OnExit => callback,
        Ok(false) if operation != Registration::OnExit => u32::MAX.into(),
        Ok(_) => 0,
        Err(()) => {
            return Ok(ApiExit::bad_address(emu));
        }
    };
    Ok(ApiExit::Return(result))
}

fn dll_onexit(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let callback = call.arg(emu, 0)?;
    let first_ptr = call.arg(emu, 1)?;
    let end_ptr = call.arg(emu, 2)?;
    let width = pointer_size(emu);
    if first_ptr == 0 || end_ptr == 0 {
        return Ok(ApiExit::Return(0));
    }
    if !emu.maps.validate_write_range(first_ptr, width)
        || !emu.maps.validate_write_range(end_ptr, width)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    let (Some(first), Some(end)) = (read_pointer(emu, first_ptr), read_pointer(emu, end_ptr))
    else {
        return Ok(ApiExit::bad_address(emu));
    };
    let Some(used) = end
        .checked_sub(first)
        .filter(|used| used.is_multiple_of(width))
    else {
        return Ok(ApiExit::Return(0));
    };
    let Some(size) = used.checked_add(width) else {
        return Ok(ApiExit::Return(0));
    };
    if first == 0 && end != 0 {
        return Ok(ApiExit::Return(0));
    }
    let base = if first == 0 {
        buffers::allocate(emu, size, width, 0, BufferKind::Crt)
    } else {
        buffers::reallocate(emu, first, size, BufferKind::Crt)
    };
    let Some(base) = base else {
        return Ok(ApiExit::Return(0));
    };
    if !write_pointer(emu, base + used, callback)
        || !write_pointer(emu, first_ptr, base)
        || !write_pointer(emu, end_ptr, base + size)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(callback))
}

fn execute_table(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let table = call.arg(emu, 0)?;
    if table == 0 {
        return Ok(ApiExit::Return(u32::MAX.into()));
    }
    Ok(match drain(emu, table) {
        Ok(()) => ApiExit::Return(0),
        Err(exit) => exit,
    })
}

fn drain(emu: &mut Emu, table: u64) -> Result<(), ApiExit> {
    let width = pointer_size(emu);
    if !emu.maps.validate_write_range(table, ONEXIT_FIELDS * width) {
        return Err(ApiExit::bad_address(emu));
    }
    // A callback can append entries, reallocate the table, or drain it recursively.
    loop {
        let (Some(first), Some(last), Some(end)) = (
            read_pointer(emu, table),
            read_pointer(emu, table + width),
            read_pointer(emu, table + 2 * width),
        ) else {
            return Err(ApiExit::bad_address(emu));
        };
        if first > last || last > end || !(last - first).is_multiple_of(width) {
            return Err(ApiExit::bad_address(emu));
        }
        if first == last {
            if first != 0 {
                buffers::free(emu, first, BufferKind::Crt);
            }
            if !emu.maps.write_bytes(
                table,
                &[0; 3 * size_of::<u64>()][..(ONEXIT_FIELDS * width) as usize],
            ) {
                return Err(ApiExit::bad_address(emu));
            }
            return Ok(());
        }
        let slot = last - width;
        let Some(callback) = read_pointer(emu, slot) else {
            return Err(ApiExit::bad_address(emu));
        };
        if !write_pointer(emu, table + width, slot) {
            return Err(ApiExit::bad_address(emu));
        }
        if callback != 0 && invoke(emu, callback).is_err() {
            return Err(ApiExit::Stopped);
        }
    }
}

fn terminate(
    emu: &mut Emu,
    call: WindowsAbi,
    runtime: Runtime,
    exit_process: bool,
    run_callbacks: bool,
) -> ApiResult {
    let code = if exit_process {
        Some(call.arg_u32(emu, 0)?)
    } else {
        None
    };
    if run_callbacks {
        if let Some(table) = global_table(emu, runtime)
            && let Err(exit) = drain(emu, table)
        {
            return Ok(exit);
        }
        crt_stdio::close_streams(emu, runtime);
    }
    if let Some(code) = code {
        threads::exit_with_code(emu, code);
        return Ok(ApiExit::Stopped);
    }
    Ok(ApiExit::Void)
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        _initterm => initializers(false),
        _initterm_e => initializers(true),
        _initialize_onexit_table => initialize_onexit(),
        _register_onexit_function => register(Runtime::from(library), Registration::Table),
        atexit => register(Runtime::from(library), Registration::AtExit),
        _crt_atexit => register(Runtime::from(library), Registration::AtExit),
        _onexit => register(Runtime::from(library), Registration::OnExit),
        _execute_onexit_table => execute_table(),
        __dllonexit => dll_onexit(),
        exit => terminate(Runtime::from(library), true, true),
        _exit => terminate(Runtime::from(library), true, false),
        _Exit => terminate(Runtime::from(library), true, false),
        _cexit => terminate(Runtime::from(library), false, true),
        _c_exit => terminate(Runtime::from(library), false, false),
    }
}
