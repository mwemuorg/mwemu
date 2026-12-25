//! Lazy, unexpanded CRT startup arguments. Guest maps retain the pointer cells in snapshots.

use std::iter::repeat_n;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt::Runtime;
use crate::winapi::common::memory::{
    pointer_size, read_array, read_pointer, writable_pointer, write_pointer,
};
use crate::winapi::common::{crt, crt_environment};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::crt::*;
use crate::windows::peb::{command_line, peb32, peb64};
use crate::windows::structures::{
    RtlUserProcessParameters32, RtlUserProcessParameters64, UnicodeString, UnicodeString64,
};

const TAB: u16 = b'\t' as u16;
const SPACE: u16 = b' ' as u16;
const ARGUMENT_CELL_COUNT: usize = 3;
pub(crate) const MAX_COMMAND_LINE_UNITS: usize = 32767;

// The executable is configured separately; only the remaining arguments use these quote rules.
pub(crate) fn parse_arguments(text: &str) -> Vec<Vec<u16>> {
    let input: Vec<_> = text.encode_utf16().take_while(|&unit| unit != 0).collect();
    let mut result = Vec::new();
    let mut index = 0;
    while index < input.len() {
        while index < input.len() && matches!(input[index], TAB | SPACE) {
            index += 1;
        }
        if index == input.len() {
            break;
        }
        let mut argument = Vec::new();
        let mut quoted = false;
        while index < input.len() && (quoted || !matches!(input[index], TAB | SPACE)) {
            let start = index;
            while index < input.len() && input[index] == b'\\' as u16 {
                index += 1;
            }
            let slashes = index - start;
            if input.get(index) == Some(&(b'"' as u16)) {
                argument.extend(repeat_n(b'\\' as u16, slashes / 2));
                if !slashes.is_multiple_of(2) {
                    argument.push(b'"' as u16);
                } else if quoted && input.get(index + 1) == Some(&(b'"' as u16)) {
                    argument.push(b'"' as u16);
                    index += 1;
                } else {
                    quoted = !quoted;
                }
                index += 1;
            } else {
                argument.extend(repeat_n(b'\\' as u16, slashes));
                if index < input.len() && (quoted || !matches!(input[index], TAB | SPACE)) {
                    argument.push(input[index]);
                    index += 1;
                }
            }
        }
        result.push(argument);
    }
    result
}

fn startup_arguments(emu: &Emu) -> Result<Vec<Vec<u16>>, i32> {
    let name = if emu.cfg.filename.is_empty() {
        &emu.filename
    } else {
        &emu.cfg.filename
    };
    let name = if name.is_empty() {
        "program.exe"
    } else {
        name.as_str()
    };
    if name.encode_utf16().count() + emu.cfg.arguments.encode_utf16().count()
        >= MAX_COMMAND_LINE_UNITS
    {
        return Err(EINVAL);
    }
    let mut arguments = vec![name.encode_utf16().take_while(|&unit| unit != 0).collect()];
    arguments.extend(parse_arguments(&emu.cfg.arguments));
    Ok(arguments)
}

fn ensure_arguments(emu: &mut Emu, runtime: Runtime) -> Result<u64, i32> {
    let name = format!("crt_arguments_{}", runtime.library());
    if let Some(map) = emu.maps.get_map_by_name(&name) {
        return Ok(map.get_base());
    }
    let arguments = startup_arguments(emu)?;
    let width = pointer_size(emu) as usize;
    let mut bytes = vec![0; ARGUMENT_CELL_COUNT * width];
    bytes[..size_of::<u32>()].copy_from_slice(&(arguments.len() as u32).to_le_bytes());
    let mut pointers = Vec::new();
    for (index, encoding) in [Encoding::Ansi, Encoding::Wide].into_iter().enumerate() {
        bytes.resize(bytes.len().next_multiple_of(width), 0);
        let table = bytes.len();
        pointers.push(((index + 1) * width, table));
        bytes.resize(table + (arguments.len() + 1) * width, 0);
        for (argument, units) in arguments.iter().enumerate() {
            pointers.push((table + argument * width, bytes.len()));
            bytes.extend(encoding.terminated(units));
        }
    }
    let map = emu
        .maps
        .alloc_rw_pages(&name, bytes.len() as u64)
        .ok_or(ENOMEM)?;
    let base = map.get_base();
    for (cell, offset) in pointers {
        bytes[cell..cell + width].copy_from_slice(&(base + offset as u64).to_le_bytes()[..width]);
    }
    map.write_bytes(base, &bytes);
    Ok(base)
}

fn report_error(emu: &mut Emu, runtime: Runtime, error: i32, result: u64) -> ApiResult {
    let Some(address) = crt::errno_address(emu, runtime) else {
        return Ok(ApiExit::Return(result));
    };
    if !emu.maps.write_bytes(address, &error.to_le_bytes()) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(result))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgumentCell {
    Count,
    Narrow,
    Wide,
}

fn pointer(emu: &mut Emu, _call: WindowsAbi, runtime: Runtime, cell: ArgumentCell) -> ApiResult {
    let cell = match cell {
        ArgumentCell::Count => 0,
        ArgumentCell::Narrow => 1,
        ArgumentCell::Wide => 2,
    };
    match ensure_arguments(emu, runtime) {
        Ok(base) => Ok(ApiExit::Return(base + cell * pointer_size(emu))),
        Err(error) => report_error(emu, runtime, error, 0),
    }
}

fn configure(emu: &mut Emu, call: WindowsAbi, runtime: Runtime) -> ApiResult {
    let mode = call.arg_i32(emu, 0)?;
    let error = match mode {
        CRT_ARGV_NO_ARGUMENTS => {
            return Ok(ApiExit::Return(0));
        }
        CRT_ARGV_UNEXPANDED_ARGUMENTS => None,
        CRT_ARGV_EXPANDED_ARGUMENTS if !emu.cfg.arguments.contains(['*', '?']) => None,
        CRT_ARGV_EXPANDED_ARGUMENTS => Some(ENOSYS),
        _ => Some(EINVAL),
    };
    let result = error.map_or_else(|| ensure_arguments(emu, runtime).map(|_| ()), Err);
    match result {
        Ok(()) => Ok(ApiExit::Return(0)),
        Err(error) => report_error(emu, runtime, error, error as u64),
    }
}

fn getmainargs(emu: &mut Emu, call: WindowsAbi, runtime: Runtime, wide: bool) -> ApiResult {
    let argc = call.arg(emu, 0)?;
    let argv = call.arg(emu, 1)?;
    let environment = call.arg(emu, 2)?;
    let wildcard = call.arg_i32(emu, 3)?;
    let startup = call.arg(emu, 4)?;
    if argc == 0 || argv == 0 || environment == 0 {
        return report_error(emu, runtime, EINVAL, u32::MAX as u64);
    }
    let width = pointer_size(emu);
    if !emu.maps.validate_write_range(argc, size_of::<u32>() as u64)
        || !emu.maps.validate_write_range(argv, width)
        || !emu.maps.validate_write_range(environment, width)
        || (startup != 0 && read_array::<4>(emu, startup).is_none())
    {
        return Ok(ApiExit::bad_address(emu));
    }
    if wildcard != 0 && emu.cfg.arguments.contains(['*', '?']) {
        return report_error(emu, runtime, ENOSYS, u32::MAX as u64);
    }
    let base = match ensure_arguments(emu, runtime) {
        Ok(base) => base,
        Err(error) => {
            return report_error(emu, runtime, error, u32::MAX as u64);
        }
    };
    let Some(count) = read_array::<4>(emu, base) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let Some(arguments) = read_pointer(emu, base + width * (1 + wide as u64)) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let env = match crt_environment::initial_array(emu, runtime, wide) {
        Ok(env) => env,
        Err(error) => return crt_environment::report_error(emu, runtime, error, u32::MAX as u64),
    };
    if !emu.maps.write_bytes(argc, &count)
        || !write_pointer(emu, argv, arguments)
        || !write_pointer(emu, environment, env)
    {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(0))
}

pub(crate) fn command_string(emu: &mut Emu, wide: bool) -> Option<u64> {
    let guest_wide = if emu.cfg.arch.is_64bits() {
        peb64::current_parameters(&emu.maps)
            .and_then(|params| {
                params.checked_add(
                    RtlUserProcessParameters64::COMMAND_LINE_OFFSET
                        + UnicodeString64::BUFFER_OFFSET,
                )
            })
            .and_then(|slot| emu.maps.read_qword(slot))
            .filter(|pointer| *pointer != 0)
    } else {
        peb32::current_parameters(&emu.maps)
            .and_then(|params| {
                params.checked_add(
                    RtlUserProcessParameters32::COMMAND_LINE_OFFSET + UnicodeString::BUFFER_OFFSET,
                )
            })
            .and_then(|slot| emu.maps.read_dword(slot))
            .filter(|&ptr| ptr != 0)
            .map(u64::from)
    };
    if wide && let Some(pointer) = guest_wide {
        return Some(pointer);
    }
    let name = if wide {
        "command_line"
    } else {
        "command_line_ansi"
    };
    if let Some(map) = emu.maps.get_map_by_name(name) {
        return Some(map.get_base());
    }
    let mut units = if let Some(pointer) = guest_wide {
        Encoding::Wide.read(emu, pointer).ok()?
    } else {
        let image = if emu.cfg.filename.is_empty() {
            &emu.cfg.exe_name
        } else {
            &emu.cfg.filename
        };
        command_line(emu, image).encode_utf16().collect()
    };
    if units.len() >= MAX_COMMAND_LINE_UNITS {
        return None;
    }
    units.push(0);
    let bytes = if wide { Encoding::Wide } else { Encoding::Ansi }.encode(&units);
    let map = emu.maps.alloc_rw_pages(name, bytes.len() as u64)?;
    let base = map.get_base();
    map.write_bytes(base, &bytes);
    Some(base)
}

pub(crate) fn get_command_line(emu: &mut Emu, _call: WindowsAbi, wide: bool) -> ApiResult {
    log_api!(emu);
    let value = command_string(emu, wide).unwrap_or(0);
    Ok(ApiExit::Return(value))
}

fn exported_command_cell(emu: &Emu, runtime: Runtime, wide: bool) -> Option<u64> {
    let name = if wide { "_wcmdln" } else { "_acmdln" };
    let cell = emu
        .export_indexes
        .resolve_name_in_module(runtime.library(), name);
    // Stub images can export a code thunk in place of a data cell.
    (cell != 0 && writable_pointer(emu, cell)).then_some(cell)
}

/// System DLL startup normally publishes these pointers before user TLS callbacks.
pub(crate) fn init_command_cells(emu: &mut Emu) -> Result<(), MwemuError> {
    for runtime in [Runtime::Msvcrt, Runtime::Ucrt] {
        for wide in [false, true] {
            let Some(cell) = exported_command_cell(emu, runtime, wide) else {
                continue;
            };
            if read_pointer(emu, cell).is_some_and(|value| value != 0) {
                continue;
            }
            let value = command_string(emu, wide)
                .ok_or_else(|| MwemuError::new("cannot allocate CRT command line"))?;
            if !write_pointer(emu, cell, value) {
                return Err(MwemuError::new(
                    "cannot initialize CRT command line pointer",
                ));
            }
        }
    }
    Ok(())
}

fn winmain_command_line(
    emu: &mut Emu,
    _call: WindowsAbi,
    runtime: Runtime,
    wide: bool,
) -> ApiResult {
    let exported = exported_command_cell(emu, runtime, wide)
        .and_then(|cell| read_pointer(emu, cell))
        .filter(|&ptr| ptr != 0);
    let Some(base) = exported.or_else(|| command_string(emu, wide)) else {
        return report_error(emu, runtime, ENOMEM, 0);
    };
    let encoding = Encoding::from_wide(wide);
    let Ok(units) = encoding.read(emu, base) else {
        return Ok(ApiExit::bad_address(emu));
    };
    // WinMain takes a pointer into the original buffer, with quoting intact.
    let mut quoted = false;
    let mut tail = units
        .iter()
        .position(|&unit| {
            if unit == b'"' as u16 {
                quoted = !quoted;
            }
            !quoted && unit <= SPACE
        })
        .unwrap_or(units.len());
    while units.get(tail).is_some_and(|&unit| unit <= SPACE) {
        tail += 1;
    }
    let pointer = base + (tail * encoding.width()) as u64;
    log_api!(emu, "command_line={pointer:#x}");
    Ok(ApiExit::Return(pointer))
}

fn command_cell(emu: &mut Emu, _call: WindowsAbi, runtime: Runtime, wide: bool) -> ApiResult {
    if let Some(cell) = exported_command_cell(emu, runtime, wide) {
        return Ok(ApiExit::Return(cell));
    }
    let cell = if wide { "__p__wcmdln" } else { "__p__acmdln" };
    let key = format!("{}_{}", runtime.library(), cell);
    if let Some(map) = emu.maps.get_map_by_name(&key) {
        return Ok(ApiExit::Return(map.get_base()));
    }
    let Some(value) = command_string(emu, wide) else {
        return report_error(emu, runtime, ENOMEM, 0);
    };
    let width = pointer_size(emu);
    let Some(base) = emu.maps.alloc(width) else {
        return report_error(emu, runtime, ENOMEM, 0);
    };
    if emu
        .maps
        .create_map(&key, base, width, Permission::READ_WRITE)
        .is_err()
        || !write_pointer(emu, base, value)
    {
        return report_error(emu, runtime, ENOMEM, 0);
    }
    Ok(ApiExit::Return(base))
}

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        _get_narrow_winmain_command_line => winmain_command_line(Runtime::from(library), false),
        _get_wide_winmain_command_line => winmain_command_line(Runtime::from(library), true),
        __p__acmdln => command_cell(Runtime::from(library), false) trace(),
        __p__wcmdln => command_cell(Runtime::from(library), true) trace(),
        __p___argc => pointer(Runtime::from(library), ArgumentCell::Count) trace(),
        __p___argv => pointer(Runtime::from(library), ArgumentCell::Narrow) trace(),
        __p___wargv => pointer(Runtime::from(library), ArgumentCell::Wide) trace(),
        _configure_narrow_argv => configure(Runtime::from(library)) trace(),
        _configure_wide_argv => configure(Runtime::from(library)) trace(),
        __getmainargs => getmainargs(Runtime::from(library), false) trace(),
        __wgetmainargs => getmainargs(Runtime::from(library), true) trace(),
    }
}
