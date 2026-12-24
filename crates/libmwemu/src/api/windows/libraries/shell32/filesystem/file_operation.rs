use std::mem;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::files::cleanup::remove_created_tree;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::winapi::common::strings::{encode_text, read_text_checked, string_bytes};
use crate::windows::constants::shell::{
    DE_OPCANCELLED, FO_DELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
};

pub(super) fn perform(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let request = call.arg(emu, 0)?;
    let width = pointer_size(emu);
    let Some(flags_address) = request.checked_add(4 * width) else {
        return Ok(ApiExit::Unsupported);
    };
    // SHFILEOPSTRUCT uses one-byte packing on Win32 and natural alignment on Win64.
    let Some(aborted) = flags_address.checked_add(if width == 4 { 2 } else { 4 }) else {
        return Ok(ApiExit::Unsupported);
    };
    if request == 0
        || !emu.maps.validate_write_range(aborted, 4)
        || emu.maps.read_dword(request + width) != Some(FO_DELETE)
    {
        return Ok(ApiExit::Unsupported);
    }
    let Some(flags) = emu.maps.read_word(flags_address) else {
        return Ok(ApiExit::Unsupported);
    };
    if flags & FOF_NOCONFIRMATION == 0
        || flags & !(FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI) != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    // pFrom is a double-NUL-terminated list. Never act on just its first entry.
    let Some(name) =
        read_pointer(emu, request + 2 * width).and_then(|p| single_source(emu, p, wide))
    else {
        return Ok(ApiExit::Unsupported);
    };
    log_api!(emu, "delete={name:?} flags={flags:#x}");
    let Some(fs) = emu.windows_file_system.as_mut() else {
        return Ok(ApiExit::Unsupported);
    };
    let mut created = mem::take(&mut fs.created_entries);
    let result = remove_created_tree(emu, &mut created, name, true);
    if let Some(fs) = emu.windows_file_system.as_mut() {
        fs.created_entries = created;
    }
    emu.maps.write_dword(aborted, result.is_err() as u32);
    Ok(ApiExit::Return(if result.is_ok() {
        0
    } else {
        DE_OPCANCELLED
    }))
}

fn single_source(emu: &Emu, address: u64, wide: bool) -> Option<String> {
    let name = read_text_checked(emu, address, wide)?;
    if name.is_empty() || name.contains(['*', '?']) {
        return None;
    }
    let bytes = encode_text(&name, wide);
    if string_bytes(emu, address, wide, None)? != bytes {
        return None;
    }
    let next = address
        .checked_add(bytes.len() as u64)?
        .checked_add(if wide { 2 } else { 1 })?;
    let end = if wide {
        emu.maps.read_word(next)? == 0
    } else {
        emu.maps.read_byte(next)? == 0
    };
    end.then_some(name)
}
