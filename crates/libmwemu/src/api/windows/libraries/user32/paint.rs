use std::mem::take;

use serde::{Deserialize, Serialize};

use super::rectangles::Rect;
use super::timers::deliver;
use super::window_state::{geometry, visible};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::pointer_size;
use crate::winapi::common::strings::{decode_wide, string_bytes};
use crate::winapi::libraries::gdi32::{font_cell, paint_dc, region_bounds};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::{
    ERROR_INVALID_HANDLE, ERROR_INVALID_WINDOW_HANDLE, ERROR_NOACCESS,
};

const PAINTSTRUCT32_BYTES: usize = 64;
const PAINTSTRUCT64_BYTES: usize = 72;
const MAX_UPDATE_RECTS: usize = 256;
const ENTIRE_WINDOW: u64 = 1;

// Measure using the same fixed-width font as GetTextExtentPoint32.
fn text_cells(text: &str, columns: usize, flags: u32) -> (usize, usize) {
    const TAB_WIDTH: usize = 8;
    let wrap = flags & DT_SINGLELINE == 0 && flags & DT_WORDBREAK != 0;
    let mut width = 0;
    let mut lines = 0;
    for line in text.lines() {
        let mut used = 0;
        let mut gap = 0;
        for part in line.split_inclusive([' ', '\t']) {
            let word = part.trim_end_matches([' ', '\t']).encode_utf16().count();
            if wrap && used != 0 && word != 0 && used + gap + word > columns {
                width = width.max(used);
                used = 0;
                gap = 0;
                lines += 1;
            }
            if word != 0 {
                used += gap + word;
                gap = 0;
            }
            if part.ends_with('\t') && flags & DT_EXPANDTABS != 0 {
                gap += TAB_WIDTH - (used + gap) % TAB_WIDTH;
            } else if part.ends_with([' ', '\t']) {
                gap += 1;
            }
        }
        width = width.max(used + gap);
        lines += 1;
    }
    (width, lines)
}

pub(crate) fn draw_text(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [dc, address, count, output, format] = call.args(emu)?;
    let flags = format as u32;
    let count = count as i32;
    log_api!(
        emu,
        "dc={dc:#x} text={address:#x} count={count} rect={output:#x} format={flags:#x}"
    );
    let supported = DT_CALCRECT | DT_WORDBREAK | DT_SINGLELINE | DT_EXPANDTABS | DT_NOPREFIX;
    if flags & DT_CALCRECT == 0 || flags & !supported != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let mut measure = || {
        let [left, top, right, _] = Rect::read(emu, output)?.coords();
        let (width, height) = font_cell(emu, dc)?;
        let limit = match count {
            -1 => None,
            0.. => Some(count as usize),
            _ => return None,
        };
        let bytes = string_bytes(emu, address, wide, limit)?;
        let mut text = if wide {
            decode_wide(&bytes)
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        if flags & DT_NOPREFIX == 0 {
            let mut prefix = false;
            text.retain(|c| {
                prefix = c == '&' && !prefix;
                !prefix
            });
        }
        if flags & DT_SINGLELINE != 0 {
            text = text.replace(['\r', '\n'], " ");
        }
        let columns = right.saturating_sub(left).max(0) as usize / width as usize;
        let (cells, lines) = text_cells(&text, columns, flags);
        let x = i32::try_from(cells.checked_mul(width as usize)?).ok()?;
        let y = i32::try_from(lines.checked_mul(height as usize)?).ok()?;
        let bounds = Rect::new(left, top, left.checked_add(x)?, top.checked_add(y)?);
        bounds.write(emu, output).then_some(y.max(1) as u64)
    };
    Ok(ApiExit::Return(measure().unwrap_or(0)))
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct PaintState {
    region: Vec<Rect>,
    internal: bool,
    erase: bool,
    frame: bool,
}

impl PaintState {
    fn bounds(&self) -> Rect {
        self.region
            .iter()
            .copied()
            .fold(Rect::default(), Rect::union)
    }

    fn change(&mut self, area: Rect, flags: u32) {
        if flags & RDW_INVALIDATE != 0 && !area.empty() {
            if !self.region.iter().any(|r| r.intersection(area) == area) {
                self.region.retain(|r| r.intersection(area) != *r);
                self.region.push(area);
            }
            self.erase |= flags & RDW_ERASE != 0;
            self.frame |= flags & RDW_FRAME != 0;
        }
        if flags & RDW_VALIDATE != 0 {
            self.region = self.region.iter().flat_map(|r| r.without(area)).collect();
        }
        // Coalesce highly fragmented regions to keep guest repaint state bounded.
        if self.region.len() > MAX_UPDATE_RECTS {
            self.region = vec![self.bounds()];
        }
        self.internal =
            (self.internal || flags & RDW_INTERNALPAINT != 0) && flags & RDW_NOINTERNALPAINT == 0;
        self.erase &= flags & RDW_NOERASE == 0 && !self.region.is_empty();
        self.frame &= flags & RDW_NOFRAME == 0 && !self.region.is_empty();
    }

    fn pending(&self) -> bool {
        self.internal || !self.region.is_empty()
    }
}

pub(super) fn take_internal(emu: &mut Emu, hwnd: u64) {
    let paints = &mut emu.guest_windows.user.paints;
    if let Some(state) = paints.get_mut(&hwnd) {
        state.internal = false;
        if !state.pending() {
            paints.remove(&hwnd);
        }
    }
}

pub(super) fn default_paint(emu: &mut Emu, hwnd: u64, message: u32) -> Option<u64> {
    match message {
        WM_PAINT => {
            emu.guest_windows.user.paints.remove(&hwnd);
            Some(0)
        }
        WM_NCPAINT => Some(0),
        WM_ERASEBKGND => Some(1),
        _ => None,
    }
}

fn bounds(emu: &Emu, hwnd: u64) -> Rect {
    emu.guest_windows
        .user
        .paints
        .get(&hwnd)
        .map(PaintState::bounds)
        .unwrap_or_default()
}

fn change(emu: &mut Emu, hwnd: u64, rect: Option<Rect>, flags: u32) -> Vec<u64> {
    let mut pending = vec![(hwnd, rect)];
    let mut changed = Vec::new();
    while let Some((handle, area)) = pending.pop() {
        let Some(window) = geometry(emu, handle) else {
            continue;
        };
        let area = area.unwrap_or(window.client).intersection(window.client);
        if handle != DESKTOP_WINDOW {
            if !visible(emu, handle) {
                continue;
            }
            let paints = &mut emu.guest_windows.user.paints;
            let state = paints.entry(handle).or_default();
            state.change(area, flags);
            if state.pending() {
                changed.push(handle);
            } else {
                paints.remove(&handle);
            }
        }
        let clips_children = emu
            .guest_windows
            .get(handle)
            .is_some_and(|w| w.style & WS_CLIPCHILDREN != 0);
        if flags & RDW_NOCHILDREN != 0 || (flags & RDW_ALLCHILDREN == 0 && clips_children) {
            continue;
        }
        let parent = if handle == DESKTOP_WINDOW { 0 } else { handle };
        for (child, _) in emu.guest_windows.children(parent).rev() {
            if let Some(child_bounds) = geometry(emu, child) {
                let dx = window.origin[0].wrapping_sub(child_bounds.origin[0]);
                let dy = window.origin[1].wrapping_sub(child_bounds.origin[1]);
                pending.push((child, Some(area.offset(dx, dy))));
            }
        }
    }
    changed
}

pub(super) fn redraw_control(emu: &mut Emu, hwnd: u64) {
    change(emu, hwnd, None, RDW_INVALIDATE | RDW_NOCHILDREN);
}

fn request(emu: &Emu, hwnd: u64, rect: u64, region: u64) -> Result<(u64, Option<Rect>), u64> {
    let hwnd = if hwnd == 0 { DESKTOP_WINDOW } else { hwnd };
    if hwnd != DESKTOP_WINDOW && !emu.guest_windows.contains(hwnd) {
        return Err(ERROR_INVALID_WINDOW_HANDLE);
    }
    if region != 0 {
        let [left, top, right, bottom] = region_bounds(emu, region).ok_or(ERROR_INVALID_HANDLE)?;
        Ok((hwnd, Some(Rect::new(left, top, right, bottom))))
    } else if rect != 0 {
        Ok((hwnd, Some(Rect::read(emu, rect).ok_or(ERROR_NOACCESS)?)))
    } else {
        Ok((hwnd, None))
    }
}

pub(crate) fn change_rect(emu: &mut Emu, call: WindowsAbi, invalidate: bool) -> ApiResult {
    let [hwnd, rect] = call.args(emu)?;
    let erase = invalidate && call.arg_u32(emu, 2)? != 0;
    log_api!(emu, "hwnd={hwnd:#x} rect={rect:#x} erase={erase}");
    let (hwnd, area) = match request(emu, hwnd, rect, 0) {
        Ok(area) => area,
        Err(error) => {
            emu.set_last_error(error);
            return Ok(ApiExit::Return(0));
        }
    };
    let mut flags = if invalidate {
        RDW_INVALIDATE
    } else {
        RDW_VALIDATE
    };
    if erase {
        flags |= RDW_ERASE;
    }
    if hwnd != DESKTOP_WINDOW {
        flags |= RDW_NOCHILDREN;
    }
    change(emu, hwnd, area, flags);
    Ok(ApiExit::Return(1))
}

pub(crate) fn redraw(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let [hwnd, rect, region, flags] = call.args(emu)?;
    let flags = flags as u32;
    log_api!(
        emu,
        "hwnd={hwnd:#x} rect={rect:#x} region={region:#x} flags={flags:#x}"
    );
    let (hwnd, area) = match request(emu, hwnd, rect, region) {
        Ok(area) => area,
        Err(error) => {
            emu.set_last_error(error);
            return Ok(ApiExit::Return(0));
        }
    };
    let affected = change(emu, hwnd, area, flags);
    if flags & (RDW_UPDATENOW | RDW_ERASENOW) != 0 {
        for window in affected {
            if !emu.guest_windows.contains(window) {
                continue;
            }
            let result = if flags & RDW_UPDATENOW != 0 {
                update_now(emu, api, window)?
            } else {
                erase_now(emu, api, window)?
            };
            if !matches!(result, ApiExit::Return(_)) {
                return Ok(result);
            }
        }
    }
    Ok(ApiExit::Return(1))
}

fn update_now(emu: &mut Emu, api: &str, hwnd: u64) -> ApiResult {
    if visible(emu, hwnd) && emu.guest_windows.user.paints.contains_key(&hwnd) {
        take_internal(emu, hwnd);
        let result = deliver(emu, api, hwnd, WM_PAINT, 0, 0)?;
        if !matches!(result, ApiExit::Return(_)) {
            return Ok(result);
        }
    }
    Ok(ApiExit::Return(1))
}

pub(crate) fn update(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let hwnd = call.arg(emu, 0)?;
    log_api!(emu, "hwnd={hwnd:#x}");
    if !emu.guest_windows.contains(hwnd) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    update_now(emu, api, hwnd)
}

fn erase_now(emu: &mut Emu, api: &str, hwnd: u64) -> ApiResult {
    let paints = &mut emu.guest_windows.user.paints;
    if let Some(state) = paints.get_mut(&hwnd)
        && take(&mut state.frame)
    {
        let result = deliver(emu, api, hwnd, WM_NCPAINT, ENTIRE_WINDOW, 0)?;
        if !matches!(result, ApiExit::Return(_)) {
            return Ok(result);
        }
    }
    let Some(state) = emu.guest_windows.user.paints.get_mut(&hwnd) else {
        return Ok(ApiExit::Return(1));
    };
    if !take(&mut state.erase) {
        return Ok(ApiExit::Return(1));
    }
    let clip = state.bounds().coords();
    let dc = paint_dc(emu, hwnd, clip);
    let result = deliver(emu, api, hwnd, WM_ERASEBKGND, dc, 0);
    emu.handle_management.release_dc(dc, Some(hwnd));
    let result = result?;
    if !matches!(result, ApiExit::Return(value) if value != 0)
        && let Some(state) = emu.guest_windows.user.paints.get_mut(&hwnd)
    {
        state.erase = true;
    }
    Ok(result)
}

pub(crate) fn get_update_rect(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let [hwnd, rect, erase] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} rect={rect:#x} erase={erase}");
    if !emu.guest_windows.contains(hwnd) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    if erase != 0 {
        let result = erase_now(emu, api, hwnd)?;
        if !matches!(result, ApiExit::Return(_)) {
            return Ok(result);
        }
    }
    let area = bounds(emu, hwnd);
    if rect != 0 && !area.write(emu, rect) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    Ok(ApiExit::Return((!area.empty()).into()))
}

pub(crate) fn begin(emu: &mut Emu, call: WindowsAbi, api: &str) -> ApiResult {
    let [hwnd, output] = call.args(emu)?;
    log_api!(emu, "hwnd={hwnd:#x} paint_struct={output:#x}");
    if !emu.guest_windows.contains(hwnd) {
        emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return Ok(ApiExit::Return(0));
    }
    let word = pointer_size(emu) as usize;
    let size = if emu.cfg.arch.is_64bits() {
        PAINTSTRUCT64_BYTES
    } else {
        PAINTSTRUCT32_BYTES
    };
    if output == 0 || !emu.maps.validate_write_range(output, size as u64) {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    let result = erase_now(emu, api, hwnd)?;
    if !matches!(result, ApiExit::Return(_)) {
        return Ok(result);
    }
    if !emu.guest_windows.contains(hwnd) {
        return Ok(ApiExit::Return(0));
    }
    let area = bounds(emu, hwnd).coords();
    let dc = paint_dc(emu, hwnd, area);
    let erase = emu
        .guest_windows
        .user
        .paints
        .get(&hwnd)
        .is_some_and(|s| s.erase);
    let mut bytes = [0; PAINTSTRUCT64_BYTES];
    let rect = word + size_of::<u32>();
    bytes[..word].copy_from_slice(&dc.to_le_bytes()[..word]);
    bytes[word..rect].copy_from_slice(&u32::from(erase).to_le_bytes());
    bytes[rect..rect + Rect::BYTE_LEN].copy_from_slice(area.map(i32::to_le_bytes).as_flattened());
    if !emu.maps.write_bytes(output, &bytes[..size]) {
        emu.handle_management.release_dc(dc, Some(hwnd));
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    }
    emu.guest_windows.user.paints.remove(&hwnd);
    Ok(ApiExit::Return(dc))
}

pub(crate) fn draw_edge(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dc, address, edge, flags] = call.args(emu)?;
    let edge = edge as u32;
    let flags = flags as u32;
    log_api!(
        emu,
        "dc={dc:#x} rect={address:#x} edge={edge:#x} flags={flags:#x}"
    );
    let Some(context) = emu.handle_management.dc(dc) else {
        emu.set_last_error(ERROR_INVALID_HANDLE);
        return Ok(ApiExit::Return(0));
    };
    if context.memory
        || flags & !(BF_RECT | BF_ADJUST | BF_MIDDLE | BF_SOFT | BF_FLAT | BF_MONO) != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    let Some(rect) = Rect::read(emu, address) else {
        emu.set_last_error(ERROR_NOACCESS);
        return Ok(ApiExit::Return(0));
    };
    if edge & BDR_OUTER == BDR_OUTER || edge & BDR_INNER == BDR_INNER {
        return Ok(ApiExit::Return(0));
    }
    if flags & BF_ADJUST != 0 {
        let [left, top, right, bottom] = rect.coords();
        let pixels = (edge & (BDR_OUTER | BDR_INNER)).count_ones() as i32;
        let inset = |side| if flags & side != 0 { pixels } else { 0 };
        let inner = Rect::new(
            left.saturating_add(inset(BF_LEFT)),
            top.saturating_add(inset(BF_TOP)),
            right.saturating_sub(inset(BF_RIGHT)),
            bottom.saturating_sub(inset(BF_BOTTOM)),
        );
        if !inner.write(emu, address) {
            emu.set_last_error(ERROR_NOACCESS);
            return Ok(ApiExit::Return(0));
        }
    }
    Ok(ApiExit::Return(1))
}
