//! Windows interlocked singly linked lists live entirely in guest memory.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::memory::{pointer_size, read_pointer, writable_pointer, write_pointer};

const DEPTH_BITS: u32 = u16::BITS;
const NEXT_MASK: u64 = !0xf;
const SEQUENCE_STEP32: u64 = 1;
const SEQUENCE_STEP64: u64 = 2;

struct Header {
    first: u64,
    depth: u16,
    sequence: u64,
}

impl Header {
    fn read(emu: &Emu, head: u64) -> Option<Self> {
        // Win32 packs Next, Depth and Sequence in one QWORD. Win64 stores
        // Depth and Sequence first, then the aligned address in the high QWORD.
        if emu.cfg.arch.is_64bits() {
            let bits = emu.maps.read_128bits_le(head)?;
            Some(Self {
                first: (bits >> u64::BITS) as u64 & NEXT_MASK,
                depth: bits as u16,
                sequence: (bits as u64) >> DEPTH_BITS,
            })
        } else {
            let bits = emu.maps.read_qword(head)?;
            let counters = bits >> u32::BITS;
            Some(Self {
                first: bits & u32::MAX as u64,
                depth: counters as u16,
                sequence: counters >> DEPTH_BITS,
            })
        }
    }

    fn write(self, emu: &mut Emu, head: u64) -> bool {
        let counters = (self.sequence << DEPTH_BITS) | self.depth as u64;
        if emu.cfg.arch.is_64bits() {
            let bits = ((self.first as u128) << u64::BITS) | counters as u128;
            emu.maps.write_128bits_le(head, bits)
        } else {
            emu.maps
                .write_qword(head, (counters << u32::BITS) | self.first)
        }
    }
}

pub(crate) enum Action {
    First,
    Depth,
    Pop,
    Push,
    Flush,
}

pub(crate) fn initialize(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let head = call.arg(emu, 0)?;
    let size = 2 * pointer_size(emu);
    log_api!(emu, "head={head:#x}");
    if !emu.maps.validate_write_range(head, size) || !emu.maps.fill_range(head, 0, size as usize) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Void)
}

pub(crate) fn access(emu: &mut Emu, call: WindowsAbi, action: Action) -> ApiResult {
    let head = call.arg(emu, 0)?;
    let Some(mut header) = Header::read(emu, head) else {
        return Ok(ApiExit::bad_address(emu));
    };
    let previous = header.first;
    log_api!(
        emu,
        "head={head:#x} first={previous:#x} depth={}",
        header.depth
    );
    match action {
        Action::First => return Ok(ApiExit::Return(previous)),
        Action::Depth => return Ok(ApiExit::Return(header.depth.into())),
        Action::Push => {
            let entry = call.arg(emu, 1)?;
            let wide = emu.cfg.arch.is_64bits();
            if (wide && entry & !NEXT_MASK != 0)
                || !emu.maps.validate_write_range(head, 2 * pointer_size(emu))
                || !writable_pointer(emu, entry)
                || !write_pointer(emu, entry, previous)
            {
                return Ok(ApiExit::bad_address(emu));
            }
            header.first = entry;
            header.depth = header.depth.wrapping_add(1);
            header.sequence += if wide {
                SEQUENCE_STEP64
            } else {
                SEQUENCE_STEP32
            };
        }
        Action::Pop | Action::Flush if previous == 0 => return Ok(ApiExit::Return(0)),
        Action::Pop => {
            let Some(next) = read_pointer(emu, previous) else {
                return Ok(ApiExit::bad_address(emu));
            };
            header.first = next;
            header.depth = header.depth.wrapping_sub(1);
        }
        Action::Flush => {
            header.first = 0;
            header.depth = 0;
        }
    }
    if !header.write(emu, head) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(previous))
}
