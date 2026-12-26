use std::mem::replace;

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::winapi::catalog::windows_exports;

const BITS_PER_PIXEL: u16 = 32;

mod context;
pub(crate) mod dib;
mod objects;
mod text;
pub(crate) use text::cell as font_cell;

use text::Width;

pub use context::{
    GetClipBox, GetDeviceCaps, GetNearestColor, GetWorldTransform, SelectClipRgn, SetWorldTransform,
};

pub(crate) use objects::{
    CreateBrushIndirect, CreateCompatibleBitmap, CreateHatchBrush, CreatePatternBrush, CreatePen,
    CreatePenIndirect, CreateSolidBrush, DeleteObject, GetCurrentObject, GetObjectType,
    GetStockObject, GraphicHandle, SelectObject, create_display_bitmap, delete, stock_objects,
};

use crate::emu::Emu;
use crate::winapi::common::memory::read_pointer;
use crate::winapi::common::{strings, trace};
use crate::windows::constants::controls::DESKTOP_WINDOW;
use crate::windows::constants::errors::ERROR_INVALID_HANDLE;
use serde::{Deserialize, Serialize};

const MM_TEXT: u32 = 1;
const MM_ANISOTROPIC: u32 = 8;
const ALTERNATE: u32 = 1;
const WINDING: u32 = 2;
const R2_BLACK: u32 = 1;
const R2_COPYPEN: u32 = 13;
const R2_WHITE: u32 = 16;
pub(crate) const TA_UPDATECP: u32 = 1;
const TA_MASK: u32 = 0x11f;
const LAYOUT_MASK: u32 = 0xf;

const CLR_INVALID: u32 = u32::MAX;
const RGB_WHITE: u32 = 0x00ff_ffff;
const TRANSPARENT: u32 = 1;
const OPAQUE: u32 = 2;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Attributes {
    background: u32,
    text: u32,
    mode: u32,
    mapping: u32,
    fill: u32,
    raster_op: u32,
    alignment: u32,
    layout: u32,
    position: [i32; 2],
    viewport: [i32; 2],
    origin: [i32; 2],
    selected: [u64; 5],
    clip: Option<[i32; 4]>,
    brush: u32,
    pen: u32,
    stretch: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DeviceContext {
    pub(crate) window: Option<u64>,
    pub(crate) memory: bool,
    colors: Attributes,
    saved: Vec<Attributes>,
}

impl DeviceContext {
    fn new(window: Option<u64>, memory: bool) -> Self {
        Self {
            window,
            memory,
            colors: Attributes {
                background: RGB_WHITE,
                text: 0,
                mode: OPAQUE,
                mapping: MM_TEXT,
                fill: ALTERNATE,
                raster_op: R2_COPYPEN,
                alignment: 0,
                layout: 0,
                position: [0; 2],
                viewport: [0; 2],
                origin: [0; 2],
                selected: [0; 5],
                clip: None,
                brush: RGB_WHITE,
                pen: 0,
                stretch: 1,
            },
            saved: Vec::new(),
        }
    }
}

impl DeviceContext {
    pub(crate) fn holds_graphic(&self, object: u64) -> bool {
        self.colors.selected.contains(&object)
            || self
                .saved
                .iter()
                .any(|state| state.selected.contains(&object))
    }
}

fn window_dc(emu: &mut Emu, window: u64) -> u64 {
    if window == 0 || emu.guest_windows.contains(window) || window == DESKTOP_WINDOW {
        emu.handle_management
            .insert_dc(DeviceContext::new(Some(window), false))
    } else {
        0
    }
}

pub(crate) fn acquire_window_dc(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let window = call.arg(emu, 0)?;
    if extended {
        let region = call.arg(emu, 1)?;
        let flags = call.arg_u32(emu, 2)?;
        if region != 0 || flags != 0 {
            return Ok(ApiExit::Unsupported);
        }
    }
    let dc = window_dc(emu, window);
    log_api!(emu, "window={window:#x}");
    Ok(ApiExit::Return(dc))
}

pub(crate) fn region_bounds(emu: &Emu, handle: u64) -> Option<[i32; 4]> {
    match emu.handle_management.graphic(handle)?.object {
        objects::GraphicObject::Region(bounds) => Some(bounds),
        _ => None,
    }
}

pub(crate) fn paint_dc(emu: &mut Emu, window: u64, clip: [i32; 4]) -> u64 {
    let mut dc = DeviceContext::new(Some(window), false);
    dc.colors.clip = Some(clip);
    emu.handle_management.insert_dc(dc)
}

pub fn EndPaint(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let window = call.arg(emu, 0)?;
    let ps = call.arg(emu, 1)?;
    let ok = read_pointer(emu, ps)
        .is_some_and(|dc_handle| emu.handle_management.release_dc(dc_handle, Some(window)));
    log_api!(emu, "window={window:#x}");
    Ok(ApiExit::Return(ok.into()))
}

fn create_display_dc(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let driver = call.arg(emu, 0)?;
    let device = call.arg(emu, 1)?;
    let mode = call.arg(emu, 3)?;
    let display = |p| p != 0 && strings::read_text(emu, p, wide).eq_ignore_ascii_case("DISPLAY");
    if mode != 0 || !display(driver) && !display(device) {
        return Ok(ApiExit::Unsupported);
    }
    let dc = emu
        .handle_management
        .insert_dc(DeviceContext::new(None, false));
    log_api!(emu, "display");
    Ok(ApiExit::Return(dc))
}

pub fn ReleaseDC(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [window, dc] = call.args(emu)?;
    let released = emu.handle_management.release_dc(dc, Some(window));
    log_api!(emu, "dc={dc:#x}");
    Ok(ApiExit::Return(released.into()))
}

fn CreateCompatibleDC(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let source = call.arg(emu, 0)?;
    let dc = if source == 0 || emu.handle_management.dc(source).is_some() {
        emu.handle_management
            .insert_dc(DeviceContext::new(None, true))
    } else {
        0
    };
    log_api!(emu, "source={source:#x}");
    Ok(ApiExit::Return(dc))
}

fn DeleteDC(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let dc_handle = call.arg(emu, 0)?;
    let released = emu.handle_management.release_dc(dc_handle, None);
    log_api!(emu, "dc={dc_handle:#x}");
    Ok(ApiExit::Return(released.into()))
}

#[derive(Clone, Copy)]
enum Attribute {
    Brush,
    Pen,
    Stretch,
    Background,
    Text,
    Mode,
    Mapping,
    Fill,
    RasterOp,
    Alignment,
    Layout,
}

impl Attribute {
    fn accepts(self, value: u32) -> bool {
        match self {
            Self::Mode => matches!(value, TRANSPARENT | OPAQUE),
            Self::Mapping => (MM_TEXT..=MM_ANISOTROPIC).contains(&value),
            Self::Fill => matches!(value, ALTERNATE | WINDING),
            Self::RasterOp => (R2_BLACK..=R2_WHITE).contains(&value),
            Self::Alignment => value & !TA_MASK == 0,
            Self::Layout => value & !LAYOUT_MASK == 0,
            Self::Stretch => (1..=4).contains(&value),
            Self::Brush | Self::Pen | Self::Text | Self::Background => true,
        }
    }

    fn failure(self) -> u32 {
        match self {
            Self::Brush
            | Self::Pen
            | Self::Text
            | Self::Background
            | Self::Alignment
            | Self::Layout => CLR_INVALID,
            _ => 0,
        }
    }
}

fn attribute(emu: &mut Emu, call: WindowsAbi, attribute: Attribute, setter: bool) -> ApiResult {
    let dc_handle = call.arg(emu, 0)?;
    let value = if setter {
        Some(call.arg_u32(emu, 1)?)
    } else {
        None
    };
    let result = if let Some(dc) = emu.handle_management.dc(dc_handle) {
        let slot = match attribute {
            Attribute::Mapping => &mut dc.colors.mapping,
            Attribute::Fill => &mut dc.colors.fill,
            Attribute::RasterOp => &mut dc.colors.raster_op,
            Attribute::Alignment => &mut dc.colors.alignment,
            Attribute::Layout => &mut dc.colors.layout,
            Attribute::Brush => &mut dc.colors.brush,
            Attribute::Pen => &mut dc.colors.pen,
            Attribute::Stretch => &mut dc.colors.stretch,
            Attribute::Mode => &mut dc.colors.mode,
            Attribute::Text => &mut dc.colors.text,
            Attribute::Background => &mut dc.colors.background,
        };
        match value {
            Some(v) if !attribute.accepts(v) => attribute.failure(),
            Some(v) => replace(slot, v),
            None => *slot,
        }
    } else {
        attribute.failure()
    };
    log_api!(emu, "dc={dc_handle:#x}");
    Ok(ApiExit::Return(result.into()))
}

fn SaveDC(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let dc_handle = call.arg(emu, 0)?;
    let result = emu.handle_management.dc(dc_handle).map_or(0, |dc| {
        dc.saved.push(dc.colors);
        dc.saved.len()
    });
    log_api!(emu, "dc={dc_handle:#x}");
    Ok(ApiExit::Return(result as u64))
}

fn RestoreDC(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let dc_handle = call.arg(emu, 0)?;
    let level = call.arg_i32(emu, 1)?;
    let ok = emu.handle_management.dc(dc_handle).is_some_and(|dc| {
        let idx = if level < 0 {
            dc.saved.len().checked_sub(level.unsigned_abs() as usize)
        } else {
            (level as usize).checked_sub(1)
        };
        let Some((i, colors)) = idx.and_then(|i| dc.saved.get(i).copied().map(|c| (i, c))) else {
            return false;
        };
        dc.colors = colors;
        dc.saved.truncate(i);
        true
    });
    log_api!(emu, "dc={dc_handle:#x} level={level}");
    Ok(ApiExit::Return(ok.into()))
}

fn raster(emu: &mut Emu, call: WindowsAbi, failure: u32) -> ApiResult {
    let dc = call.arg(emu, 0)?;
    if emu.handle_management.dc(dc).is_none() {
        trace::export(emu, call);
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(failure.into()));
    }
    // Device contexts track drawing attributes. Rendering requires a pixel surface.
    Ok(ApiExit::Unsupported)
}

enum Origin {
    Pen,
    Window,
    Viewport,
}

fn set_origin(emu: &mut Emu, call: WindowsAbi, which: Origin) -> ApiResult {
    let dc_handle = call.arg(emu, 0)?;
    let x = call.arg_i32(emu, 1)?;
    let y = call.arg_i32(emu, 2)?;
    let previous = call.arg(emu, 3)?;
    log_api!(emu, "dc={dc_handle:#x} x={x} y={y} previous={previous:#x}");
    let success = emu.handle_management.dc(dc_handle).is_some_and(|dc| {
        let position = match which {
            Origin::Pen => &mut dc.colors.position,
            Origin::Window => &mut dc.colors.origin,
            Origin::Viewport => &mut dc.colors.viewport,
        };
        if previous != 0 {
            let [old_x, old_y] = *position;
            if !emu
                .maps
                .validate_write_range(previous, size_of::<[i32; 2]>() as u64)
            {
                return false;
            }
            emu.maps.write_dword(previous, old_x as u32);
            emu.maps
                .write_dword(previous + size_of::<i32>() as u64, old_y as u32);
        }
        *position = [x, y];
        true
    });
    Ok(ApiExit::Return(success.into()))
}

windows_exports! {
    Gdi32, EXPORTS, {
        CreateBrushIndirect => CreateBrushIndirect(),
        CreateHatchBrush => CreateHatchBrush(),
        CreatePatternBrush => CreatePatternBrush(),
        CreatePenIndirect => CreatePenIndirect(),
        GetClipBox => GetClipBox(),
        GetCurrentObject => GetCurrentObject(),
        GetDeviceCaps => GetDeviceCaps(),
        GetNearestColor => GetNearestColor(),
        GetPixel => dib::pixel(false),
        GetWorldTransform => GetWorldTransform(),
        SelectClipRgn => SelectClipRgn(),
        SetWorldTransform => SetWorldTransform(),
        BitBlt => raster(0),
        CreateCompatibleBitmap => self::CreateCompatibleBitmap(),
        CreateDIBSection => dib::create_section(),
        CreateCompatibleDC => self::CreateCompatibleDC(),
        CreateDCA => create_display_dc(false),
        CreateDCW => create_display_dc(true),
        CreateFontA => objects::create_font(false, false),
        CreateFontIndirectA => objects::create_font(false, true),
        CreateFontIndirectW => objects::create_font(true, true),
        CreateFontW => objects::create_font(true, false),
        CreatePalette => objects::create_palette(),
        CreatePen => self::CreatePen(),
        CreateRectRgn => objects::rectangle(false),
        CreateRectRgnIndirect => objects::rectangle(true),
        CreateSolidBrush => self::CreateSolidBrush(),
        DeleteDC => self::DeleteDC(),
        DeleteObject => self::DeleteObject(),
        ExcludeClipRect => context::clip_rect(true),
        GetBkColor => attribute(Attribute::Background, false),
        GetBkMode => attribute(Attribute::Mode, false),
        GetCharABCWidthsA => text::widths(Width::Abc),
        GetCharABCWidthsW => text::widths(Width::Abc),
        GetCharABCWidthsFloatA => text::widths(Width::FloatAbc),
        GetCharABCWidthsFloatW => text::widths(Width::FloatAbc),
        GetCharABCWidthsI => text::glyph_widths(true),
        GetCharWidthI => text::glyph_widths(false),
        GetCharWidth32A => text::widths(Width::Integer),
        GetCharWidth32W => text::widths(Width::Integer),
        GetDIBColorTable => dib::color_table(),
        GetDCBrushColor => attribute(Attribute::Brush, false),
        GetDCPenColor => attribute(Attribute::Pen, false),
        GetLayout => attribute(Attribute::Layout, false),
        GetMapMode => attribute(Attribute::Mapping, false),
        GetObjectA => objects::get_object(false),
        GetObjectType => self::GetObjectType(),
        GetObjectW => objects::get_object(true),
        GetPolyFillMode => attribute(Attribute::Fill, false),
        GetROP2 => attribute(Attribute::RasterOp, false),
        GetStockObject => self::GetStockObject(),
        GetStretchBltMode => attribute(Attribute::Stretch, false),
        GetTextAlign => attribute(Attribute::Alignment, false),
        GetTextColor => attribute(Attribute::Text, false),
        GetTextExtentPoint32A => text::extent(false),
        GetTextExtentPoint32W => text::extent(true),
        GetTextFaceA => objects::text_face(false),
        GetTextFaceW => objects::text_face(true),
        GetTextMetricsA => text::metrics(false),
        GetTextMetricsW => text::metrics(true),
        IntersectClipRect => context::clip_rect(false),
        MoveToEx => set_origin(Origin::Pen),
        RestoreDC => self::RestoreDC(),
        SaveDC => self::SaveDC(),
        SelectObject => self::SelectObject(),
        SetBkColor => attribute(Attribute::Background, true),
        SetBkMode => attribute(Attribute::Mode, true),
        SetDCBrushColor => attribute(Attribute::Brush, true),
        SetDCPenColor => attribute(Attribute::Pen, true),
        SetLayout => attribute(Attribute::Layout, true),
        SetMapMode => attribute(Attribute::Mapping, true),
        SetPixel => dib::pixel(true),
        SetPolyFillMode => attribute(Attribute::Fill, true),
        SetROP2 => attribute(Attribute::RasterOp, true),
        SetStretchBltMode => attribute(Attribute::Stretch, true),
        SetTextAlign => attribute(Attribute::Alignment, true),
        SetTextColor => attribute(Attribute::Text, true),
        SetViewportOrgEx => set_origin(Origin::Viewport),
        SetWindowOrgEx => set_origin(Origin::Window),
        ExtTextOutA => text::output(false, true),
        ExtTextOutW => text::output(true, true),
        TextOutA => text::output(false, false),
        TextOutW => text::output(true, false),
    } unsupported {
        "AddFontResourceExA",
        "AddFontResourceExW",
        "Arc",
        "Chord",
        "CombineRgn",
        "Ellipse",
        "EndDoc",
        "EndPage",
        "EnumFontFamiliesExA",
        "EnumFontFamiliesExW",
        "GetDIBits",
        "GetSystemPaletteEntries",
        "LineTo",
        "PatBlt",
        "Pie",
        "PolyBezier",
        "Polygon",
        "Polyline",
        "Rectangle",
        "RemoveFontResourceExA",
        "RemoveFontResourceExW",
        "SetDIBits",
        "StartDocA",
        "StartDocW",
        "StartPage",
        "StretchBlt",
    }
}
