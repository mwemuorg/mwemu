use crate::api::dispatch::ApiExit;
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer};
use crate::winapi::environment_store::Encoding;
use crate::winapi::window_table::ListColumn;
use crate::windows::constants::controls::*;

const WINDOW_BACKGROUND: u32 = 0x00ff_ffff;
const DEFAULT_COLUMN_WIDTH: u32 = 10;
const MAX_COLUMNS: usize = 4096;
const MAX_TEXT_UNITS: usize = 1024 * 1024;
const COLUMN_FIELDS: u32 = LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM;

// LVCOLUMN aligns pszText to the guest pointer width after three 32-bit fields.
struct ColumnFields {
    format: u64,
    width: u64,
    text: u64,
    capacity: u64,
    subitem: u64,
}

impl ColumnFields {
    fn new(emu: &Emu, base: u64) -> Option<Self> {
        let dword = size_of::<u32>() as u64;
        let pointer = pointer_size(emu);
        let text = base.checked_add((3 * dword).next_multiple_of(pointer))?;
        let capacity = text.checked_add(pointer)?;
        Some(Self {
            format: base + dword,
            width: base + 2 * dword,
            text,
            capacity,
            subitem: capacity.checked_add(dword)?,
        })
    }

    fn read(&self, emu: &Emu, mask: u32, encoding: Encoding) -> Option<ListColumn> {
        let field = |flag, address, default| {
            if mask & flag == 0 {
                Some(default)
            } else {
                emu.maps.read_dword(address)
            }
        };
        let mut format = field(LVCF_FMT, self.format, 0)?;
        let text = if mask & LVCF_TEXT != 0 {
            let buffer = read_pointer(emu, self.text)?;
            format |= HDF_STRING;
            encoding.read(emu, buffer).ok()?
        } else {
            Vec::new()
        };
        Some(ListColumn {
            format,
            width: field(LVCF_WIDTH, self.width, DEFAULT_COLUMN_WIDTH)?,
            subitem: field(LVCF_SUBITEM, self.subitem, 0)?,
            text,
        })
    }

    fn write(
        &self,
        emu: &mut Emu,
        mask: u32,
        encoding: Encoding,
        column: &ListColumn,
    ) -> Option<()> {
        let fields = [
            (LVCF_FMT, self.format, column.format),
            (LVCF_WIDTH, self.width, column.width),
            (LVCF_SUBITEM, self.subitem, column.subitem),
        ];
        for (flag, address, _) in fields {
            if mask & flag != 0
                && !emu
                    .maps
                    .validate_write_range(address, size_of::<u32>() as u64)
            {
                return None;
            }
        }
        if mask & LVCF_TEXT != 0 {
            let buffer = read_pointer(emu, self.text)?;
            let capacity = emu.maps.read_dword(self.capacity)? as i32;
            if buffer == 0 || capacity <= 0 {
                return None;
            }
            let units = column.text.len().min(capacity as usize - 1);
            let mut bytes = encoding.encode(&column.text[..units]);
            bytes.resize(bytes.len() + encoding.width(), 0);
            if !emu.maps.validate_write_range(buffer, bytes.len() as u64)
                || !emu.maps.write_bytes(buffer, &bytes)
            {
                return None;
            }
        }
        for (flag, address, value) in fields {
            if mask & flag != 0 && !emu.maps.write_dword(address, value) {
                return None;
            }
        }
        Some(())
    }
}

fn column_message(emu: &mut Emu, hwnd: u64, message: u32, index: usize, address: u64) -> ApiExit {
    let inserting = matches!(message, LVM_INSERTCOLUMNA | LVM_INSERTCOLUMNW);
    let failure = ApiExit::Return(if inserting { u64::MAX } else { 0 });
    if index > i32::MAX as usize || address == 0 {
        return failure;
    }
    let Some(mask) = emu.maps.read_dword(address) else {
        return failure;
    };
    if mask & !COLUMN_FIELDS != 0 {
        return ApiExit::Unsupported;
    }
    let Some(fields) = ColumnFields::new(emu, address) else {
        return failure;
    };
    let encoding = Encoding::from_wide(matches!(message, LVM_GETCOLUMNW | LVM_INSERTCOLUMNW));
    if !inserting {
        let Some(column) = emu
            .guest_windows
            .user
            .list_views
            .get(&hwnd)
            .and_then(|view| view.columns.get(index))
            .cloned()
        else {
            return failure;
        };
        return ApiExit::Return(fields.write(emu, mask, encoding, &column).is_some().into());
    }
    let Some(mut column) = fields.read(emu, mask, encoding) else {
        return failure;
    };
    let view = emu.guest_windows.user.list_views.entry(hwnd).or_default();
    if view.columns.len() >= MAX_COLUMNS
        || column.text.len() > MAX_TEXT_UNITS.saturating_sub(view.text_units)
    {
        return failure;
    }
    if index == 0 {
        column.format &= !LVCFMT_JUSTIFYMASK;
    }
    let index = index.min(view.columns.len());
    view.text_units += column.text.len();
    view.columns.insert(index, column);
    ApiExit::Return(index as u64)
}

pub(super) fn message(emu: &mut Emu, hwnd: u64, id: u32, wparam: u64, lparam: u64) -> ApiExit {
    let index = wparam as usize;
    if id == LVM_SETITEMCOUNT {
        // Ordinary views use the count as a reservation hint. Only an
        // owner-data view exposes the new count without inserting rows.
        if emu
            .guest_windows
            .get(hwnd)
            .is_some_and(|w| w.style & LVS_OWNERDATA != 0)
        {
            const MAX_VIRTUAL_ITEMS: u32 = 100_000_000;
            let count = wparam as u32;
            if count > MAX_VIRTUAL_ITEMS {
                return ApiExit::Return(0);
            }
            emu.guest_windows
                .user
                .list_views
                .entry(hwnd)
                .or_default()
                .virtual_items = count;
        }
        return ApiExit::Return(1);
    }
    let views = &mut emu.guest_windows.user.list_views;
    match id {
        LVM_INSERTCOLUMNA | LVM_INSERTCOLUMNW | LVM_GETCOLUMNA | LVM_GETCOLUMNW => {
            column_message(emu, hwnd, id, index, lparam)
        }
        LVM_SETBKCOLOR | LVM_SETTEXTCOLOR | LVM_SETTEXTBKCOLOR => {
            let view = views.entry(hwnd).or_default();
            let color = Some(lparam as u32);
            match id {
                LVM_SETBKCOLOR => view.background = color,
                LVM_SETTEXTCOLOR => view.text_color = color,
                _ => view.text_background = color,
            }
            ApiExit::Return(1)
        }
        LVM_GETBKCOLOR | LVM_GETTEXTCOLOR | LVM_GETTEXTBKCOLOR => {
            let view = views.get(&hwnd);
            let color = match id {
                LVM_GETBKCOLOR => view.and_then(|v| v.background).unwrap_or(WINDOW_BACKGROUND),
                LVM_GETTEXTCOLOR => view.and_then(|v| v.text_color).unwrap_or(CLR_DEFAULT),
                _ => view.and_then(|v| v.text_background).unwrap_or(CLR_DEFAULT),
            };
            ApiExit::Return(color as u64)
        }
        LVM_GETITEMCOUNT => {
            ApiExit::Return(views.get(&hwnd).map_or(0, |view| view.virtual_items as u64))
        }
        LVM_GETCOLUMNWIDTH => {
            let column = views.get(&hwnd).and_then(|view| view.columns.get(index));
            ApiExit::Return(column.map_or(0, |col| col.width as u64))
        }
        LVM_DELETECOLUMN => {
            let Some(view) = views
                .get_mut(&hwnd)
                .filter(|view| index < view.columns.len())
            else {
                return ApiExit::Return(0);
            };
            let removed = view.columns.remove(index);
            view.text_units = view.text_units.saturating_sub(removed.text.len());
            ApiExit::Return(1)
        }
        LVM_SETEXTENDEDLISTVIEWSTYLE => {
            let view = views.entry(hwnd).or_default();
            let mask = if wparam as u32 == 0 {
                u32::MAX
            } else {
                wparam as u32
            };
            let old = view.extended_style;
            view.extended_style = (old & !mask) | (lparam as u32 & mask);
            ApiExit::Return(old as u64)
        }
        LVM_GETEXTENDEDLISTVIEWSTYLE => {
            ApiExit::Return(views.get(&hwnd).map_or(0, |v| v.extended_style as u64))
        }
        _ => ApiExit::Unsupported,
    }
}
