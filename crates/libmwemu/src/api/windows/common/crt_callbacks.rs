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
    memory::{pointer_size, read_guest_bytes, read_pointer, write_pointer},
    threads,
};

use crate::windows::constants::process::DLL_PROCESS_DETACH;

const TLS_DESTRUCTOR: &str = "ucrt_exe_tls_destructor";

fn invoke<const N: usize>(emu: &mut Emu, callback: u64, args: [u64; N]) -> Result<u32, ()> {
    let result = call_guest(emu, callback, args).map(|value| value as u32);
    result.map_err(|error| {
        log::warn!("CRT callback {callback:#x}: {error}");
        emu.stop();
    })
}

struct GuestArray {
    base: u64,
    width: u64,
    compare: u64,
}

impl GuestArray {
    fn address(&self, index: u64) -> u64 {
        // qsort checks the span before passing indices to the heap operations.
        self.base + index * self.width
    }

    fn less(&self, emu: &mut Emu, left: u64, right: u64) -> Result<bool, ApiExit> {
        let args = [self.address(left), self.address(right)];
        let order = invoke(emu, self.compare, args).map_err(|()| ApiExit::Stopped)?;
        Ok((order as i32) < 0)
    }

    fn swap(&self, emu: &mut Emu, left: u64, right: u64) -> Result<(), ApiExit> {
        const CHUNK: u64 = 4096;
        let mut offset = 0;
        while offset < self.width {
            let size = (self.width - offset).min(CHUNK);
            let a = self.address(left) + offset;
            let b = self.address(right) + offset;
            let (Some(first), Some(second)) = (
                read_guest_bytes(emu, a, size as usize),
                read_guest_bytes(emu, b, size as usize),
            ) else {
                return Err(ApiExit::bad_address(emu));
            };
            if !emu.maps.write_bytes(a, &second) || !emu.maps.write_bytes(b, &first) {
                return Err(ApiExit::bad_address(emu));
            }
            offset += size;
        }
        Ok(())
    }

    fn sift_down(&self, emu: &mut Emu, mut root: u64, count: u64) -> Result<(), ApiExit> {
        while root < count / 2 {
            let mut child = 2 * root + 1;
            if child + 1 < count && self.less(emu, child, child + 1)? {
                child += 1;
            }
            if !self.less(emu, root, child)? {
                break;
            }
            self.swap(emu, root, child)?;
            root = child;
        }
        Ok(())
    }

    // Sort in guest memory so callbacks see real addresses. Heap indices progress
    // even if the guest comparator gives inconsistent answers.
    fn sort(&self, emu: &mut Emu, count: u64) -> Result<(), ApiExit> {
        for root in (0..count / 2).rev() {
            self.sift_down(emu, root, count)?;
        }
        for last in (1..count).rev() {
            self.swap(emu, 0, last)?;
            self.sift_down(emu, 0, last)?;
        }
        Ok(())
    }
}

fn qsort(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [base, count, width, compare] = call.args(emu)?;
    log_api!(
        emu,
        "base={base:#x} count={count} width={width} compare={compare:#x}"
    );
    if (base == 0 && count != 0) || width == 0 || compare == 0 {
        return Ok(ApiExit::Unsupported);
    }
    if count < 2 {
        return Ok(ApiExit::Void);
    }
    let Some(span) = width
        .checked_mul(count)
        .and_then(|n| usize::try_from(n).ok())
    else {
        return Ok(ApiExit::bad_address(emu));
    };
    if !emu
        .maps
        .can_access_range(base, span, Permission::READ_WRITE)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    let array = GuestArray {
        base,
        width,
        compare,
    };
    Ok(match array.sort(emu, count) {
        Ok(()) => ApiExit::Void,
        Err(exit) => exit,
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
            let result = invoke(emu, callback, []);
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
        if callback != 0 && invoke(emu, callback, []).is_err() {
            return Err(ApiExit::Stopped);
        }
    }
}

fn register_tls_destructor(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let callback = call.arg(emu, 0)?;
    if !matches!(runtime, Runtime::Ucrt)
        || callback == 0
        || emu.maps.get_map_by_name(TLS_DESTRUCTOR).is_some()
    {
        return Ok(ApiExit::Unsupported);
    }
    let size = pointer_size(emu);
    let Some(slot) = emu.maps.alloc(size) else {
        return Ok(ApiExit::Unsupported);
    };
    if emu
        .maps
        .create_map(TLS_DESTRUCTOR, slot, size, Permission::READ_WRITE)
        .is_err()
        || !write_pointer(emu, slot, callback)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Void)
}

fn run_tls_destructor(emu: &mut Emu) -> Result<(), ApiExit> {
    let Some(slot) = emu
        .maps
        .get_map_by_name(TLS_DESTRUCTOR)
        .map(|map| map.get_base())
    else {
        return Ok(());
    };
    let Some(callback) = read_pointer(emu, slot) else {
        return Err(ApiExit::bad_address(emu));
    };
    if callback != 0 {
        // Consume before calling the guest, which can re-enter CRT shutdown.
        if !write_pointer(emu, slot, 0) {
            return Err(ApiExit::bad_address(emu));
        }
        invoke(emu, callback, [0, DLL_PROCESS_DETACH as u64, 0]).map_err(|()| ApiExit::Stopped)?;
    }
    Ok(())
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
        if matches!(runtime, Runtime::Ucrt)
            && let Err(exit) = run_tls_destructor(emu)
        {
            return Ok(exit);
        }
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
        qsort => qsort(),
        _initterm => initializers(false),
        _initterm_e => initializers(true),
        _initialize_onexit_table => initialize_onexit(),
        _register_thread_local_exe_atexit_callback => register_tls_destructor(Runtime::from(library)),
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
