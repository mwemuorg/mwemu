use std::array;

use serde::{Deserialize, Serialize};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::read_array;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    pub(super) const BYTE_LEN: usize = size_of::<[i32; 4]>();

    pub(super) const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(super) fn coords(self) -> [i32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }

    pub(super) fn offset(self, dx: i32, dy: i32) -> Self {
        Self::new(
            self.left.wrapping_add(dx),
            self.top.wrapping_add(dy),
            self.right.wrapping_add(dx),
            self.bottom.wrapping_add(dy),
        )
    }

    pub(super) fn without(self, other: Self) -> impl Iterator<Item = Self> {
        let cut = self.intersection(other);
        let pieces = if cut.empty() {
            [self, Self::default(), Self::default(), Self::default()]
        } else {
            [
                Self::new(self.left, self.top, self.right, cut.top),
                Self::new(self.left, cut.bottom, self.right, self.bottom),
                Self::new(self.left, cut.top, cut.left, cut.bottom),
                Self::new(cut.right, cut.top, self.right, cut.bottom),
            ]
        };
        pieces.into_iter().filter(|r| !r.empty())
    }

    pub(super) fn read(emu: &Emu, addr: u64) -> Option<Self> {
        if addr == 0 {
            return None;
        }
        let bytes = read_array::<{ Self::BYTE_LEN }>(emu, addr)?;
        let (words, _) = bytes.as_chunks::<4>();
        let [left, top, right, bottom] = array::from_fn(|i| i32::from_le_bytes(words[i]));
        Some(Self::new(left, top, right, bottom))
    }

    pub(super) fn write(self, emu: &mut Emu, addr: u64) -> bool {
        let bytes = self.coords().map(i32::to_le_bytes);
        let bytes = bytes.as_flattened();
        addr != 0
            && emu.maps.validate_write_range(addr, bytes.len() as u64)
            && emu.maps.write_bytes(addr, bytes)
    }

    pub(super) fn empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    pub(super) fn intersection(self, b: Self) -> Self {
        let r = Self {
            left: self.left.max(b.left),
            top: self.top.max(b.top),
            right: self.right.min(b.right),
            bottom: self.bottom.min(b.bottom),
        };
        if r.empty() { Self::default() } else { r }
    }

    pub(crate) fn union(self, b: Self) -> Self {
        match (self.empty(), b.empty()) {
            (true, true) => Self::default(),
            (true, false) => b,
            (false, true) => self,
            (false, false) => Self {
                left: self.left.min(b.left),
                top: self.top.min(b.top),
                right: self.right.max(b.right),
                bottom: self.bottom.max(b.bottom),
            },
        }
    }

    pub(crate) fn subtract(self, other: Self) -> Self {
        self.without(other).fold(Self::default(), Self::union)
    }
}

pub fn SetRect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let rect = Rect {
        left: call.arg_i32(emu, 1)?,
        top: call.arg_i32(emu, 2)?,
        right: call.arg_i32(emu, 3)?,
        bottom: call.arg_i32(emu, 4)?,
    };
    let ok = rect.write(emu, addr);
    log_api!(emu, "rect={addr:#x}");
    Ok(ApiExit::Return(ok.into()))
}

pub fn SetRectEmpty(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let ok = Rect::default().write(emu, addr);
    log_api!(emu, "rect={addr:#x}");
    Ok(ApiExit::Return(ok.into()))
}

pub fn CopyRect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [dest, src] = call.args(emu)?;
    let ok = Rect::read(emu, src).is_some_and(|r| r.write(emu, dest));
    log_api!(emu, "source={src:#x} destination={dest:#x}");
    Ok(ApiExit::Return(ok.into()))
}

pub fn IsRectEmpty(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let empty = Rect::read(emu, addr).is_none_or(Rect::empty);
    log_api!(emu, "rect={addr:#x} empty={empty}");
    Ok(ApiExit::Return(empty.into()))
}

pub fn EqualRect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [a, b] = call.args(emu)?;
    let same = Rect::read(emu, a)
        .zip(Rect::read(emu, b))
        .is_some_and(|(a, b)| a == b);
    log_api!(emu, "first={a:#x} second={b:#x} equal={same}");
    Ok(ApiExit::Return(same.into()))
}

pub fn PtInRect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let point = call.arg_u64(emu, 1)?;
    let x = point as i32;
    let y = (point >> i32::BITS) as i32;
    let inside = Rect::read(emu, addr)
        .is_some_and(|r| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y));
    log_api!(emu, "rect={addr:#x} x={x} y={y} inside={inside}");
    Ok(ApiExit::Return(inside.into()))
}

pub(crate) fn adjust(emu: &mut Emu, call: WindowsAbi, inflate: bool) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let dx = call.arg_i32(emu, 1)?;
    let dy = call.arg_i32(emu, 2)?;
    let ok = Rect::read(emu, addr).is_some_and(|mut r| {
        if inflate {
            r.left = r.left.wrapping_sub(dx);
            r.top = r.top.wrapping_sub(dy);
            r.right = r.right.wrapping_add(dx);
            r.bottom = r.bottom.wrapping_add(dy);
        } else {
            r = r.offset(dx, dy);
        }
        r.write(emu, addr)
    });
    log_api!(emu, "rect={addr:#x} dx={dx} dy={dy}");
    Ok(ApiExit::Return(ok.into()))
}

pub(crate) fn combine(
    emu: &mut Emu,
    call: WindowsAbi,
    operation: fn(Rect, Rect) -> Rect,
) -> ApiResult {
    let [dest, a, b] = call.args(emu)?;
    let ok = Rect::read(emu, a)
        .zip(Rect::read(emu, b))
        .is_some_and(|(a, b)| {
            let r = operation(a, b);
            r.write(emu, dest) && !r.empty()
        });
    log_api!(emu, "first={a:#x} second={b:#x} destination={dest:#x}");
    Ok(ApiExit::Return(ok.into()))
}
