use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::buffers;
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::{self, Encoding, Environment, MAX_ENVIRONMENT_STRING};
use crate::windows::constants::errors::*;

fn environment_result(emu: &mut Emu, result: Result<u64, u64>) -> ApiExit {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    ApiExit::Return(value)
}

fn get_variable(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let name = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)? as usize;
    log_api!(
        emu,
        "name={} output={output:#x} capacity={capacity}",
        input_string(emu, name, Encoding::from_wide(wide))
    );
    let result = get_value(emu, name, output, capacity, Encoding::from_wide(wide));

    Ok(environment_result(emu, result))
}

fn get_value(
    emu: &mut Emu,
    name: u64,
    output: u64,
    capacity: usize,
    encoding: Encoding,
) -> Result<u64, u64> {
    if name == 0 {
        return Err(ERROR_ENVVAR_NOT_FOUND);
    }
    let name = encoding.read(emu, name)?;
    let value = environment_store::process(emu)
        .get(&name)
        .ok_or(ERROR_ENVVAR_NOT_FOUND)?;
    let bytes = encoding.terminated(value);
    let required = bytes.len() / encoding.width();
    if capacity < required {
        return Ok(required as u64);
    }
    if output == 0
        || !emu.maps.validate_write_range(output, bytes.len() as u64)
        || !emu.maps.write_bytes(output, &bytes)
    {
        return Err(ERROR_NOACCESS);
    }
    Ok((required - 1) as u64)
}

fn set_variable(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let name = call.arg(emu, 0)?;
    let value = call.arg(emu, 1)?;
    log_api!(
        emu,
        "name={} value={}",
        input_string(emu, name, Encoding::from_wide(wide)),
        input_string(emu, value, Encoding::from_wide(wide))
    );
    let result = set_value(emu, name, value, Encoding::from_wide(wide));

    Ok(environment_result(emu, result))
}

fn set_value(emu: &mut Emu, name: u64, value: u64, encoding: Encoding) -> Result<u64, u64> {
    if name == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let name = encoding.read(emu, name)?;
    if !environment_store::valid_name(&name) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let value = if value == 0 {
        None
    } else {
        Some(encoding.read(emu, value)?)
    };
    let mut environment = environment_store::process(emu).clone();
    environment.set(name, value);
    environment_store::replace(emu, environment)?;
    Ok(1)
}

fn expand(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let capacity = call.arg_u32(emu, 2)? as usize;
    log_api!(
        emu,
        "source={} output={output:#x} capacity={capacity}",
        input_string(emu, source, Encoding::from_wide(wide))
    );
    let result = expand_value(emu, source, output, capacity, Encoding::from_wide(wide));

    Ok(environment_result(emu, result))
}

fn expand_value(
    emu: &mut Emu,
    source: u64,
    output: u64,
    capacity: usize,
    encoding: Encoding,
) -> Result<u64, u64> {
    let source = encoding.read(emu, source)?;
    let limit = emu.maps.max_alloc_size as usize / size_of::<u16>();
    let value = environment_store::process(emu)
        .expand(&source, limit)
        .ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    let bytes = encoding.terminated(&value);
    let required = bytes.len() / encoding.width();
    if required <= capacity
        && (output == 0
            || !emu.maps.validate_write_range(output, bytes.len() as u64)
            || !emu.maps.write_bytes(output, &bytes))
    {
        return Err(ERROR_NOACCESS);
    }
    Ok(required as u64)
}

fn get_strings(emu: &mut Emu, _call: WindowsAbi, encoding: Encoding) -> ApiResult {
    log_api!(emu);
    let bytes = environment_store::process(emu).block(encoding);
    let result = allocate_block(emu, &bytes);
    Ok(environment_result(emu, result))
}

fn allocate_block(emu: &mut Emu, bytes: &[u8]) -> Result<u64, u64> {
    let block = buffers::allocate(
        emu,
        bytes.len() as u64,
        size_of::<u16>() as u64,
        0,
        BufferKind::Environment,
    )
    .ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    if !emu.maps.write_bytes(block, bytes) {
        buffers::free(emu, block, BufferKind::Environment);
        return Err(ERROR_NOACCESS);
    }
    Ok(block)
}

fn free_strings(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let block = call.arg(emu, 0)?;
    log_api!(emu, "block={block:#x}");
    let freed = block != 0 && buffers::free(emu, block, BufferKind::Environment);

    Ok(environment_result(
        emu,
        if freed {
            Ok(1)
        } else {
            Err(ERROR_INVALID_PARAMETER)
        },
    ))
}

fn set_strings(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let block = call.arg(emu, 0)?;
    log_api!(emu, "block={block:#x}");
    let result = read_block(emu, block, encoding)
        .and_then(|environment| environment_store::replace(emu, environment))
        .map(|()| 1);

    Ok(environment_result(emu, result))
}

fn read_block(emu: &Emu, mut address: u64, encoding: Encoding) -> Result<Environment, u64> {
    let start = address;
    let mut environment = Environment::default();
    loop {
        let line = encoding.read(emu, address)?;
        if line.is_empty() {
            return Ok(environment);
        }
        // Drive-current-directory entries may begin with '='.
        let separator = line
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, unit)| **unit == b'=' as u16)
            .map(|(index, _)| index)
            .ok_or(ERROR_INVALID_PARAMETER)?;
        let (name, value) = (&line[..separator], &line[separator + 1..]);
        environment.set(name.to_vec(), Some(value.to_vec()));
        address = address
            .checked_add(((line.len() + 1) * encoding.width()) as u64)
            .ok_or(ERROR_NOACCESS)?;
        if address - start > emu.maps.max_alloc_size || line.len() > MAX_ENVIRONMENT_STRING {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
    }
}

windows_exports! {
    Kernel32, EXPORTS, {
        GetEnvironmentVariableA => get_variable(false),
        GetEnvironmentVariableW => get_variable(true),
        SetEnvironmentVariableA => set_variable(false),
        SetEnvironmentVariableW => set_variable(true),
        ExpandEnvironmentStringsA => expand(false),
        ExpandEnvironmentStringsW => expand(true),
        GetEnvironmentStrings => get_strings(Encoding::Ansi),
        GetEnvironmentStringsA => get_strings(Encoding::Ansi),
        GetEnvironmentStringsW => get_strings(Encoding::Wide),
        FreeEnvironmentStringsA => free_strings(),
        FreeEnvironmentStringsW => free_strings(),
        SetEnvironmentStringsW => set_strings(Encoding::Wide),
    }
}
