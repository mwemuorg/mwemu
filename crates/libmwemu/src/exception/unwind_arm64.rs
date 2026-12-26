//! Windows ARM64 stack walking for RtlVirtualUnwind.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::arch::aarch64::context::ContextArm64 as Context;
use crate::emu::Emu;
use crate::maps::Maps;
use crate::winapi::log_api;
use crate::winapi::policy::ApiStopReason::{InvalidFrame, InvalidMemory, UnsupportedUnwind};
use crate::winapi::policy::{ApiStopReason, invalid_unwind};
use crate::windows::constants::exceptions::CONTEXT_UNWOUND_TO_CALL;

const WORD: u64 = size_of::<u64>() as u64;
const INSTRUCTION: u64 = size_of::<u32>() as u64;
const FIRST_X: usize = 19;
const FIRST_D: usize = 8;
const LAST_D: usize = 15;
const END: u8 = 0xe4;
const END_C: u8 = 0xe5;
const SAVE_NEXT: u8 = 0xe6;
const LENGTH_MASK: u32 = (1 << 18) - 1;
const HANDLER: u32 = 1 << 20;
const SINGLE_EPILOG: u32 = 1 << 21;
type FrameResult<T> = Result<T, ApiStopReason>;

fn add(base: u64, offset: u64) -> FrameResult<u64> {
    base.checked_add(offset).ok_or(InvalidFrame)
}

fn dword(maps: &Maps, address: u64) -> FrameResult<u32> {
    maps.read_dword(address).ok_or(InvalidMemory)
}

fn qword(maps: &Maps, address: u64) -> FrameResult<u64> {
    maps.read_qword(address).ok_or(InvalidMemory)
}

struct Frame {
    context: u64,
    pointers: u64,
    sp: u64,
    fp: u64,
    lr: u64,
    writes: Vec<(u64, u64)>,
}

impl Frame {
    fn read(maps: &Maps, context: u64, pointers: u64) -> FrameResult<Self> {
        add(context, Context::SIZE)?;
        Ok(Self {
            context,
            pointers,
            sp: qword(maps, context + Context::SP)?,
            fp: qword(maps, context + Context::X + Context::FP as u64 * WORD)?,
            lr: qword(maps, context + Context::X + Context::LR as u64 * WORD)?,
            writes: Vec::new(),
        })
    }

    fn restore(
        &mut self,
        maps: &Maps,
        bank: Bank,
        first: usize,
        count: usize,
        displacement: i64,
    ) -> FrameResult<()> {
        // Negative displacements describe a pre-indexed store in the prologue.
        let start = add(self.sp, displacement.max(0) as u64 * WORD)?;
        for index in 0..count {
            let from = add(start, index as u64 * WORD)?;
            let value = qword(maps, from)?;
            let reg = if matches!(bank, Bank::WithLink) && index == 1 {
                Context::LR
            } else {
                first + index
            };
            let (offset, slot) = match bank {
                Bank::Float if (FIRST_D..=LAST_D).contains(&reg) => (
                    Context::V + reg as u64 * size_of::<u128>() as u64,
                    Context::LR + 1 - FIRST_X + reg - FIRST_D,
                ),
                Bank::Integer | Bank::WithLink if (FIRST_X..=Context::LR).contains(&reg) => {
                    if reg == Context::LR {
                        self.lr = value;
                    }
                    if reg == Context::FP {
                        self.fp = value;
                    }
                    (Context::X + reg as u64 * WORD, reg - FIRST_X)
                }
                _ => return Err(InvalidFrame),
            };
            self.writes.push((self.context + offset, value));
            if self.pointers != 0 {
                self.writes
                    .push((add(self.pointers, slot as u64 * WORD)?, from));
            }
        }
        if displacement < 0 {
            self.sp = add(self.sp, displacement.unsigned_abs() * WORD)?;
        }
        Ok(())
    }

    fn apply(&mut self, maps: &Maps, operations: &[Op]) -> FrameResult<()> {
        let mut pair_count = 2;
        for &op in operations {
            match op {
                Op::Allocate(bytes) => self.sp = add(self.sp, bytes)?,
                Op::Frame(offset) => self.sp = self.fp.checked_sub(offset).ok_or(InvalidFrame)?,
                Op::Save(bank, first, pair, offset) => {
                    self.restore(maps, bank, first, if pair { pair_count } else { 1 }, offset)?;
                }
                Op::NextPair => {
                    pair_count += 2;
                    continue;
                }
                Op::Noop => {}
            }
            pair_count = 2;
        }
        Ok(())
    }

    fn commit(mut self, maps: &mut Maps, frame: u64) -> FrameResult<()> {
        let flags = dword(maps, self.context)?;
        self.writes.push((self.context + Context::SP, self.sp));
        self.writes.push((self.context + Context::PC, self.lr));
        if frame != 0 {
            self.writes.push((frame, self.sp));
        }
        if !maps.validate_write_range(self.context, INSTRUCTION)
            || self
                .writes
                .iter()
                .any(|&(address, _)| !maps.validate_write_range(address, WORD))
        {
            return Err(InvalidMemory);
        }
        for (address, value) in self.writes {
            if !maps.write_qword(address, value) {
                return Err(InvalidMemory);
            }
        }
        if !maps.write_dword(self.context, flags | CONTEXT_UNWOUND_TO_CALL) {
            return Err(InvalidMemory);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Bank {
    Integer,
    WithLink,
    Float,
}

#[derive(Clone, Copy)]
enum Op {
    Allocate(u64),
    Frame(u64),
    Save(Bank, usize, bool, i64),
    NextPair,
    Noop,
}

struct Sequence {
    ops: Vec<Op>,
    local_len: usize,
}

fn decode(bytes: &[u8], start: usize) -> FrameResult<Sequence> {
    let mut codes = bytes.get(start..).ok_or(InvalidFrame)?.iter().copied();
    let mut ops = Vec::new();
    let mut local = None;
    while let Some(op) = codes.next() {
        let mut next = || codes.next().ok_or(InvalidFrame);
        let decoded = match op {
            0x00..=0x1f => Op::Allocate(op as u64 * 16),
            0x20..=0x3f => Op::Save(Bank::Integer, FIRST_X, true, -i64::from(op & 31)),
            0x40..=0x7f => Op::Save(Bank::Integer, Context::FP, true, i64::from(op & 63)),
            0x80..=0xbf => Op::Save(Bank::Integer, Context::FP, true, -1 - i64::from(op & 63)),
            0xc0..=0xc7 => Op::Allocate(u16::from_be_bytes([op & 7, next()?]) as u64 * 16),
            0xc8..=0xde => {
                let bits = u16::from_be_bytes([op, next()?]);
                let offset = i64::from(bits & 63);
                let pre = -1 - offset;
                let compact = -1 - i64::from(bits & 31);
                let x = FIRST_X + ((bits >> 6) & 15) as usize;
                let d = FIRST_D + ((bits >> 6) & 7) as usize;
                match op {
                    0xc8..=0xcb => Op::Save(Bank::Integer, x, true, offset),
                    0xcc..=0xcf => Op::Save(Bank::Integer, x, true, pre),
                    0xd0..=0xd3 => Op::Save(Bank::Integer, x, false, offset),
                    0xd4..=0xd5 => Op::Save(
                        Bank::Integer,
                        FIRST_X + ((bits >> 5) & 15) as usize,
                        false,
                        compact,
                    ),
                    0xd6..=0xd7 => Op::Save(
                        Bank::WithLink,
                        FIRST_X + ((bits >> 6) & 7) as usize * 2,
                        true,
                        offset,
                    ),
                    0xd8..=0xd9 => Op::Save(Bank::Float, d, true, offset),
                    0xda..=0xdb => Op::Save(Bank::Float, d, true, pre),
                    0xdc..=0xdd => Op::Save(Bank::Float, d, false, offset),
                    _ => Op::Save(
                        Bank::Float,
                        FIRST_D + ((bits >> 5) & 7) as usize,
                        false,
                        compact,
                    ),
                }
            }
            0xe0 => Op::Allocate(u32::from_be_bytes([0, next()?, next()?, next()?]) as u64 * 16),
            0xe1 => Op::Frame(0),
            0xe2 => Op::Frame(next()? as u64 * WORD),
            0xe3 => Op::Noop,
            END => {
                return Ok(Sequence {
                    local_len: local.unwrap_or(ops.len()),
                    ops,
                });
            }
            END_C => {
                local.get_or_insert(ops.len());
                continue;
            }
            SAVE_NEXT => Op::NextPair,
            _ => return Err(UnsupportedUnwind),
        };
        ops.push(decoded);
    }
    Err(InvalidFrame)
}

fn full(frame: &mut Frame, maps: &Maps, xdata: u64, offset: usize) -> FrameResult<Option<u64>> {
    let header = dword(maps, xdata)?;
    if (header >> 18) & 3 != 0 {
        return Err(UnsupportedUnwind);
    }
    let length = (header & LENGTH_MASK) as usize;
    if offset >= length {
        return Err(InvalidFrame);
    }
    let single = header & SINGLE_EPILOG != 0;
    let mut epilogs = (header >> 22) & 31;
    let mut words = header >> 27;
    let mut scopes = add(xdata, INSTRUCTION)?;
    if epilogs == 0 && words == 0 {
        let extension = dword(maps, scopes)?;
        epilogs = extension & 0xffff;
        words = (extension >> 16) & 0xff;
        scopes = add(scopes, INSTRUCTION)?;
    }
    let count = if single { 0 } else { epilogs as u64 };
    let address = add(scopes, count * INSTRUCTION)?;
    let size = words as u64 * INSTRUCTION;
    let end = add(address, size)?;
    let codes = maps
        .try_read_bytes(address, size as usize)
        .ok_or(InvalidMemory)?;
    let prologue = decode(&codes, 0)?;
    if offset < prologue.local_len {
        frame.apply(maps, &prologue.ops[prologue.local_len - offset..])?;
        return Ok(None);
    }
    if single {
        let epilogue = decode(&codes, epilogs as usize)?;
        let remaining = length - offset - 1;
        if remaining <= epilogue.local_len {
            frame.apply(maps, &epilogue.ops[epilogue.local_len - remaining..])?;
            return Ok(None);
        }
    } else {
        for index in 0..count {
            let scope = dword(maps, scopes + index * INSTRUCTION)?;
            let Some(progress) = offset.checked_sub((scope & LENGTH_MASK) as usize) else {
                break;
            };
            if progress > codes.len() {
                continue;
            }
            let epilogue = decode(&codes, (scope >> 22) as usize)?;
            if progress <= epilogue.local_len {
                frame.apply(maps, &epilogue.ops[progress..])?;
                return Ok(None);
            }
        }
    }
    frame.apply(maps, &prologue.ops)?;
    Ok((header & HANDLER != 0).then_some(end))
}

pub(crate) fn virtual_unwind(emu: &mut Emu, call: WindowsAbi, library: &str) -> ApiResult {
    let [kind, image, pc, entry, context, data, establisher, pointers] = call.args(emu)?;
    log_api!(
        emu,
        "control_pc={pc:#x} context={context:#x} entry={entry:#x}"
    );
    let result = (|| {
        let maps = &emu.maps;
        let mut frame = Frame::read(maps, context, pointers)?;
        let mut handler = 0;
        if entry != 0 {
            let start = add(image, dword(maps, entry)? as u64)?;
            let info = dword(maps, add(entry, INSTRUCTION)?)?;
            let offset = (pc.checked_sub(start).ok_or(InvalidFrame)? / INSTRUCTION) as usize;
            if info & 3 != 0 {
                return Err(UnsupportedUnwind);
            }
            let handler_record = full(&mut frame, maps, add(image, info as u64)?, offset)?;
            if kind != 0
                && let Some(record) = handler_record
            {
                handler = add(image, dword(maps, record)? as u64)?;
                if data != 0 {
                    frame.writes.push((data, add(record, INSTRUCTION)?));
                }
            }
        }
        frame.commit(&mut emu.maps, establisher)?;
        Ok(handler)
    })();
    match result {
        Ok(handler) => Ok(ApiExit::Return(handler)),
        Err(reason) => {
            invalid_unwind(emu, library, "RtlVirtualUnwind", reason);
            Ok(ApiExit::Stopped)
        }
    }
}
