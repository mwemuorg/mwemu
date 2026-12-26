use super::TA_UPDATECP;
use super::objects::{self, GraphicObject};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::windows::constants::controls::{ETO_CLIPPED, ETO_OPAQUE};

// The guest uses a fixed-cell font scaled to the requested LOGFONT dimensions.
const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 16;
const TEXTMETRICA_BYTES: usize = 56;
const TEXTMETRICW_BYTES: usize = 60;

pub(crate) fn cell(emu: &mut Emu, dc: u64) -> Option<(u32, u32)> {
    let current = objects::current_font(emu, dc)?;
    let GraphicObject::Font { header, .. } = &emu.handle_management.graphic(current)?.object else {
        return None;
    };
    let (fields, _) = header.as_chunks::<4>();
    let height = i32::from_le_bytes(fields[0]).unsigned_abs();
    let width = i32::from_le_bytes(fields[1]).unsigned_abs();
    let height = if height == 0 { CELL_HEIGHT } else { height };
    let width = if width == 0 {
        height.div_ceil(CELL_HEIGHT / CELL_WIDTH)
    } else {
        width
    };
    Some((width, height))
}

pub(crate) fn metrics(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [dc, output] = call.args(emu)?;
    let Some((cell_width, cell_height)) = cell(emu, dc) else {
        return Ok(ApiExit::Return(0));
    };
    let mut data = vec![
        0;
        if wide {
            TEXTMETRICW_BYTES
        } else {
            TEXTMETRICA_BYTES
        }
    ];
    let descent = cell_height.saturating_mul(3) / CELL_HEIGHT;
    let fields = [
        cell_height,
        cell_height - descent,
        descent,
        0,
        0,
        cell_width,
        cell_width,
        400,
        0,
        96,
        96,
    ];
    for (dest, value) in data.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        dest.copy_from_slice(&value.to_le_bytes());
    }
    let characters = [0x20u16, 0xff, b'?' as u16, 0x20];
    let at = fields.len() * 4;
    if wide {
        for (dest, c) in data[at..].as_chunks_mut::<2>().0.iter_mut().zip(characters) {
            dest.copy_from_slice(&c.to_le_bytes());
        }
    } else {
        data[at..at + 4].copy_from_slice(&characters.map(|c| c as u8));
    }
    let success = emu.maps.write_bytes(output, &data);
    log_api!(emu, "dc={dc:#x} metrics={output:#x} success={success}");
    Ok(ApiExit::Return(success.into()))
}

fn dimensions(emu: &mut Emu, dc: u64, text: u64, count: i32, wide: bool) -> Option<(i32, u32)> {
    let count = u32::try_from(count).ok()?;
    let (cell_width, height) = cell(emu, dc)?;
    let width = i32::try_from(count.checked_mul(cell_width)?).ok()?;
    let bytes = (count as usize).checked_mul(if wide { 2 } else { 1 })?;
    if bytes != 0 {
        emu.maps.try_read_bytes(text, bytes)?;
    }
    Some((width, height))
}

pub(super) fn output(emu: &mut Emu, call: WindowsAbi, wide: bool, extended: bool) -> ApiResult {
    let [dc, x, y, text, count] = if extended {
        let [dc, x, y, options, rect, text, count, advances] = call.args(emu)?;
        let flags = options as u32;
        if flags & !(ETO_OPAQUE | ETO_CLIPPED) != 0 || advances != 0 {
            return Ok(ApiExit::Unsupported);
        }
        if flags != 0
            && emu
                .maps
                .try_read_bytes(rect, size_of::<[i32; 4]>())
                .is_none()
        {
            return Ok(ApiExit::Return(0));
        }
        [dc, x, y, text, count]
    } else {
        call.args(emu)?
    };
    let count = count as i32;
    log_api!(emu, "dc={dc:#x} x={x} y={y} text={text:#x} count={count}");
    let Some((width, _)) = dimensions(emu, dc, text, count, wide) else {
        return Ok(ApiExit::Return(0));
    };
    let Some(dc) = emu.handle_management.dc(dc) else {
        return Ok(ApiExit::Return(0));
    };
    // A display has no guest-readable framebuffer. A memory DC needs real pixels.
    if dc.memory {
        return Ok(ApiExit::Unsupported);
    }
    if dc.colors.alignment & TA_UPDATECP != 0 {
        dc.colors.position[0] = dc.colors.position[0].saturating_add(width);
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn extent(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [dc, text, count, output] = call.args(emu)?;
    let count = count as i32;
    let success = dimensions(emu, dc, text, count, wide).is_some_and(|(width, cell_height)| {
        let mut size = [0; 8];
        size[..4].copy_from_slice(&width.to_le_bytes());
        size[4..].copy_from_slice(&cell_height.to_le_bytes());
        emu.maps.write_bytes(output, &size)
    });
    log_api!(
        emu,
        "dc={dc:#x} text={text:#x} count={count} size={output:#x} success={success}"
    );
    Ok(ApiExit::Return(success.into()))
}

pub(super) enum Width {
    Integer,
    Abc,
    FloatAbc,
}

fn write_widths(emu: &mut Emu, cell_width: u32, format: Width, count: usize, output: u64) -> bool {
    let width = cell_width.to_le_bytes();
    let mut abc = [0; 3 * size_of::<f32>()];
    let record = match format {
        Width::Integer => width.as_slice(),
        // Integer ABC widths require a TrueType font. ABCFLOAT also supports raster fonts.
        Width::Abc => return false,
        Width::FloatAbc => {
            abc[size_of::<f32>()..2 * size_of::<f32>()]
                .copy_from_slice(&(cell_width as f32).to_le_bytes());
            abc.as_slice()
        }
    };
    count > 0
        && count <= u16::MAX as usize + 1
        && emu
            .maps
            .validate_write_range(output, (count * record.len()) as u64)
        && emu.maps.write_bytes(output, &record.repeat(count))
}

pub(super) fn widths(emu: &mut Emu, call: WindowsAbi, format: Width) -> ApiResult {
    let [dc, first, last, output] = call.args(emu)?;
    let first = first as u32;
    let last = last as u32;
    let Some((cell_width, _)) = cell(emu, dc) else {
        return Ok(ApiExit::Return(0));
    };
    let success = last <= u16::MAX as u32
        && first <= last
        && write_widths(emu, cell_width, format, (last - first + 1) as usize, output);
    log_api!(
        emu,
        "dc={dc:#x} first_character={first} last_character={last} widths={output:#x} success={success}"
    );
    Ok(ApiExit::Return(success.into()))
}

pub(super) fn glyph_widths(emu: &mut Emu, call: WindowsAbi, abc: bool) -> ApiResult {
    let [dc, first, count, indices, output] = call.args(emu)?;
    let count = count as u32 as usize;
    let Some((cell_width, _)) = cell(emu, dc) else {
        return Ok(ApiExit::Return(0));
    };
    let glyph_limit = u16::MAX as usize + 1;
    let valid = if indices == 0 {
        count <= glyph_limit && first as u32 as usize <= glyph_limit - count
    } else {
        count <= glyph_limit
            && emu
                .maps
                .try_read_bytes(indices, count * size_of::<u16>())
                .is_some()
    };
    let success = !abc && valid && write_widths(emu, cell_width, Width::Integer, count, output);
    log_api!(
        emu,
        "dc={dc:#x} first_glyph={first} count={count} indices={indices:#x} widths={output:#x} success={success}"
    );
    Ok(ApiExit::Return(success.into()))
}
