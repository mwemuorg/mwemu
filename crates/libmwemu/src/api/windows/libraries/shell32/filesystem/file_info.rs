use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::files;
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::winapi::common::trace::input_string;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::MAX_PATH;
use crate::windows::constants::shell::{SHGFI_DISPLAYNAME, SHGFI_USEFILEATTRIBUTES};

const TYPE_NAME_CAPACITY: u64 = 80;

pub(super) fn query(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [path, attributes, output, size, flags] = call.args(emu)?;
    let flags = flags as u32;
    if flags & !(SHGFI_USEFILEATTRIBUTES | SHGFI_DISPLAYNAME) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(
        emu,
        "path={} attributes={attributes:#x} file_info={output:#x} size={size} flags={flags:#x}",
        input_string(emu, path, Encoding::from_wide(wide))
    );
    let result = query_path(emu, wide, path, output, size as u32, flags);
    if let Err(error) = result {
        emu.set_last_error(error);
    }
    Ok(ApiExit::Return(result.is_ok() as u64))
}

fn query_path(
    emu: &mut Emu,
    wide: bool,
    path: u64,
    output: u64,
    size: u32,
    flags: u32,
) -> Result<(), u64> {
    // SHFILEINFO starts with HICON, iIcon and dwAttributes. Windows clears only
    // the icon and the two string terminators before resolving the path.
    let encoding = Encoding::from_wide(wide);
    let width = encoding.width() as u64;
    let display = pointer_size(emu) + 2 * size_of::<u32>() as u64;
    let kind = display + MAX_PATH as u64 * width;
    let required = kind + TYPE_NAME_CAPACITY * width;
    if path == 0 || output == 0 || (size as u64) < required {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let terminator = &0u16.to_le_bytes()[..width as usize];
    if !emu.maps.validate_write_range(output, required)
        || !write_pointer(emu, output, 0)
        || !emu.maps.write_bytes(output + display, terminator)
        || !emu.maps.write_bytes(output + kind, terminator)
    {
        return Err(ERROR_NOACCESS);
    }
    if flags & SHGFI_USEFILEATTRIBUTES == 0 {
        files::query_metadata(emu, path, wide)?;
        if flags & SHGFI_DISPLAYNAME == 0 {
            return Ok(());
        }
    }
    let name = encoding.read(emu, path)?;
    if name.is_empty() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    if flags & SHGFI_DISPLAYNAME != 0 {
        let leaf = name
            .rsplit(|&c| c == b'\\' as u16 || c == b'/' as u16)
            .next()
            .unwrap_or_default();
        let mut bytes = encoding.encode(leaf);
        bytes.truncate((MAX_PATH - 1) * width as usize);
        bytes.extend_from_slice(terminator);
        if !emu.maps.write_bytes(output + display, &bytes) {
            return Err(ERROR_NOACCESS);
        }
    }
    Ok(())
}
