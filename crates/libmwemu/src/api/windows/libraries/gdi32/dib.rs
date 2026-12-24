//! Uncompressed RGB DIB sections have guest-visible, DWORD-aligned scan lines.

use serde::{Deserialize, Serialize};

use super::objects::{self, GraphicObject};
use super::{CLR_INVALID, MM_TEXT, RGB_WHITE, context};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::{heap, memory};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::ERROR_INVALID_HANDLE;
use crate::windows::constants::memory::HEAP_ZERO_MEMORY;

const DIBSECTION32_SIZE: usize = 84;
const DIBSECTION64_SIZE: usize = 104;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Dib {
    pub(super) bits: u64,
    pub(super) stride: i32,
    top_down: bool,
}

impl Dib {
    pub(super) fn append_info(
        self,
        data: &mut Vec<u8>,
        capacity: usize,
        is64: bool,
        width: i32,
        height: i32,
        depth: u16,
    ) -> Option<()> {
        let size = if is64 {
            DIBSECTION64_SIZE
        } else {
            DIBSECTION32_SIZE
        };
        if capacity < size {
            return Some(());
        }
        // GetObject reports a positive height for both scan line orders.
        data.extend(BITMAPINFOHEADER.to_le_bytes());
        data.extend(width.to_le_bytes());
        data.extend(height.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(depth.to_le_bytes());
        data.extend(BI_RGB.to_le_bytes());
        data.extend(self.stride.checked_mul(height)?.to_le_bytes());
        data.resize(size, 0);
        Some(())
    }
}

pub(crate) fn create(
    emu: &mut Emu,
    width: i32,
    signed_height: i32,
    depth: u16,
    pixels: Option<&[u8]>,
) -> Option<(u64, u64)> {
    let height = signed_height.checked_abs()?;
    if width <= 0 || height == 0 || !matches!(depth, 24 | 32) {
        return None;
    }
    let row_bits = (width as u32).checked_mul(depth.into())?;
    let stride = i32::try_from(row_bits.div_ceil(u32::BITS).checked_mul(4)?).ok()?;
    let size = stride.checked_mul(height)? as u64;
    let bits = heap::allocate(emu, 0, size, HEAP_ZERO_MEMORY)?;
    if let Some(bytes) = pixels
        && (bytes.len() as u64 != size || !emu.maps.write_bytes(bits, bytes))
    {
        heap::heap_free(emu, 0, bits);
        return None;
    }
    let object = GraphicObject::Bitmap {
        width,
        height,
        depth,
        dib: Some(Dib {
            bits,
            stride,
            top_down: signed_height < 0,
        }),
    };
    Some((objects::create(emu, Some(object)), bits))
}

pub(crate) fn create_section(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dc, info, usage, output, section, offset] = call.args(emu)?;
    log_api!(
        emu,
        "dc={dc:#x} info={info:#x} usage={usage} bits={output:#x} section={section:#x} offset={offset}"
    );
    if output == 0 || !memory::writable_pointer(emu, output) {
        return Ok(ApiExit::Return(0));
    }
    let Some(header) = memory::read_array::<{ BITMAPINFOHEADER as usize }>(emu, info) else {
        return Ok(ApiExit::Return(0));
    };
    let [
        size,
        width,
        height,
        planes_and_depth,
        compression,
        _,
        _,
        _,
        used,
        _,
    ] = header.as_chunks::<4>().0
    else {
        return Ok(ApiExit::Return(0));
    };
    if u32::from_le_bytes(*size) != BITMAPINFOHEADER
        || usage as u32 != DIB_RGB_COLORS
        || section != 0
        || u32::from_le_bytes(*compression) != BI_RGB
        || u32::from_le_bytes(*used) != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    let [planes_lo, planes_hi, depth_lo, depth_hi] = *planes_and_depth;
    if u16::from_le_bytes([planes_lo, planes_hi]) != 1 {
        return Ok(ApiExit::Return(0));
    }
    let depth = u16::from_le_bytes([depth_lo, depth_hi]);
    if !matches!(depth, 24 | 32) {
        return Ok(ApiExit::Unsupported);
    }
    let width = i32::from_le_bytes(*width);
    let height = i32::from_le_bytes(*height);
    let Some((handle, bits)) = create(emu, width, height, depth, None) else {
        return Ok(ApiExit::Return(0));
    };
    if !memory::write_pointer(emu, output, bits) {
        objects::delete(emu, handle);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return(handle))
}

pub(super) fn color_table(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dc, start, count, entries] = call.args(emu)?;
    log_api!(
        emu,
        "dc={dc:#x} start={start} count={count} entries={entries:#x}"
    );
    let selected =
        objects::current_bitmap(emu, dc).and_then(|bitmap| emu.handle_management.graphic(bitmap));
    if let Some(entry) = selected
        && let GraphicObject::Bitmap { depth, .. } = entry.object
        && depth <= 8
    {
        return Ok(ApiExit::Unsupported);
    }
    // A true-color RGB section with biClrUsed == 0 has no palette to copy.
    Ok(ApiExit::Return(0))
}

pub(super) fn pixel(emu: &mut Emu, call: WindowsAbi, write: bool) -> ApiResult {
    let dc = call.arg(emu, 0)?;
    let x = call.arg_i32(emu, 1)?;
    let y = call.arg_i32(emu, 2)?;
    let color = if write {
        Some(call.arg_u32(emu, 3)?)
    } else {
        None
    };
    if let Some(color) = color {
        log_api!(emu, "dc={dc:#x} x={x} y={y} color={color:#x}");
    } else {
        log_api!(emu, "dc={dc:#x} x={x} y={y}");
    }
    let Some(state) = emu.handle_management.dc(dc) else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(CLR_INVALID.into()));
    };
    if !state.memory || state.colors.mapping != MM_TEXT || state.colors.layout != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let [dx, dy] = state.colors.viewport;
    let [ox, oy] = state.colors.origin;
    let x = x as i64 + dx as i64 - ox as i64;
    let y = y as i64 + dy as i64 - oy as i64;
    let Some(selected) =
        objects::current_bitmap(emu, dc).and_then(|handle| emu.handle_management.graphic(handle))
    else {
        return Ok(ApiExit::Unsupported);
    };
    let GraphicObject::Bitmap {
        height,
        depth,
        dib: Some(section),
        ..
    } = selected.object
    else {
        return Ok(ApiExit::Unsupported);
    };
    let Some([left, top, right, bottom]) = context::clip_box(emu, dc) else {
        return Ok(ApiExit::Return(CLR_INVALID.into()));
    };
    if !(left as i64..right as i64).contains(&x) || !(top as i64..bottom as i64).contains(&y) {
        return Ok(ApiExit::Return(CLR_INVALID.into()));
    }
    let row = if section.top_down {
        y
    } else {
        height as i64 - 1 - y
    };
    let bytes = match depth {
        24 => 3,
        32 => 4,
        _ => return Ok(ApiExit::Unsupported),
    };
    let offset = row * section.stride as i64 + x * bytes as i64;
    let Some(address) = section.bits.checked_add_signed(offset) else {
        return Ok(ApiExit::Return(CLR_INVALID.into()));
    };
    // COLORREF has red in the low byte. RGB DIBs store blue first.
    let result = if let Some(color) = color {
        if color > RGB_WHITE {
            return Ok(ApiExit::Unsupported);
        }
        let [red, green, blue, _] = color.to_le_bytes();
        let data = [blue, green, red, 0];
        emu.maps
            .write_bytes(address, &data[..bytes])
            .then_some(color)
    } else {
        memory::read_array(emu, address)
            .map(|[blue, green, red]| u32::from_le_bytes([red, green, blue, 0]))
    };
    Ok(ApiExit::Return(result.unwrap_or(CLR_INVALID).into()))
}
