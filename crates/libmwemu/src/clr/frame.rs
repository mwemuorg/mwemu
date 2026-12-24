//! Managed locals and normal control flow through one finally (ECMA-335 II.23.2.6, II.25.4).

use std::ops::Range;

use super::il::Value;
use super::metadata::{Method, Tables, compressed};
use super::{
    Body, CliResult, ELEMENT_TYPE_I4, ELEMENT_TYPE_I8, ELEMENT_TYPE_U4, ELEMENT_TYPE_VOID,
    read_image, take,
};
use crate::emu::Emu;

const LOCAL_SIG: u8 = 7;
const MAX_LOCALS: usize = 256;
const BOOLEAN: u8 = 2;
const BYTE: u8 = 5;
const U8: u8 = 11;
const STRING: u8 = 0x0e;
const VALUE_TYPE: u8 = 0x11;
const CLASS: u8 = 0x12;
const OBJECT: u8 = 0x1c;
const SZARRAY: u8 = 0x1d;

enum Kind {
    Int,
    Boolean,
    Long,
    Guid,
    String,
    File,
    Directory,
    Stopwatch,
    StartInfo,
    Process,
    Reader,
    Stream,
    Buffered,
    Bytes,
    Object,
    EventArgs,
    Reference,
    Opaque,
}

impl Kind {
    fn parse(tail: &mut &[u8], tables: &Tables<'_>) -> CliResult<Self> {
        let (&ty, rest) = tail.split_first().ok_or("truncated variable type")?;
        *tail = rest;
        Ok(match ty {
            ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 => Self::Int,
            ELEMENT_TYPE_I8 => Self::Long,
            U8 => Self::Opaque,
            BOOLEAN => Self::Boolean,
            STRING => Self::String,
            OBJECT => Self::Object,
            SZARRAY => {
                let (&element, rest) = tail.split_first().ok_or("truncated array type")?;
                *tail = rest;
                match element {
                    BYTE => Self::Bytes,
                    STRING => Self::Reference,
                    _ => return Err("unsupported array type"),
                }
            }
            CLASS | VALUE_TYPE => {
                let (coded, rest) = compressed(tail)?;
                tables.check_type(coded)?;
                *tail = rest;
                // Keep unrelated reference slots nullable without loading their assemblies.
                if ty == VALUE_TYPE {
                    if coded & 3 == 1 && tables.external_type(coded >> 2) == Ok(("System", "Guid"))
                    {
                        Self::Guid
                    } else {
                        Self::Opaque
                    }
                } else if coded & 3 != 1 {
                    Self::Reference
                } else {
                    match tables.external_type(coded >> 2) {
                        Ok(("System", "EventArgs")) => Self::EventArgs,
                        Ok(("System.IO", "FileStream")) => Self::File,
                        Ok(("System.IO", "DirectoryInfo")) => Self::Directory,
                        Ok(("System.Diagnostics", "Stopwatch")) => Self::Stopwatch,
                        Ok(("System.Diagnostics", "ProcessStartInfo")) => Self::StartInfo,
                        Ok(("System.Diagnostics", "Process")) => Self::Process,
                        Ok(("System.IO", "BinaryReader")) => Self::Reader,
                        Ok(("System.IO", "Stream")) => Self::Stream,
                        Ok(("System.IO", "BufferedStream")) => Self::Buffered,
                        _ => Self::Reference,
                    }
                }
            }
            _ => return Err("unsupported variable type"),
        })
    }

    fn initial(&self) -> Option<Value<'static>> {
        match self {
            Self::Int | Self::Boolean => Some(Value::Int(0)),
            Self::Long => Some(Value::Long(0)),
            Self::Guid => Some(Value::Guid([0; 16])),
            Self::Opaque => None,
            _ => Some(Value::Null),
        }
    }

    fn assign<'a>(&self, value: Value<'a>) -> CliResult<Value<'a>> {
        match (self, value) {
            (Self::Int, Value::Int(_))
            | (Self::Long, Value::Long(_))
            | (Self::Guid, Value::Guid(_))
            | (Self::String, Value::Text(_))
            | (Self::Object, Value::Domain)
            | (Self::EventArgs, Value::EventArgs)
            | (Self::Bytes, Value::Bytes(_))
            | (Self::Reader, Value::Reader(_))
            | (Self::Directory, Value::Directory(_))
            | (Self::Stopwatch, Value::Stopwatch(_))
            | (Self::StartInfo, Value::StartInfo(_))
            | (Self::Process, Value::Process(_))
            | (Self::Stream | Self::File, Value::File(_))
            | (Self::Stream | Self::Buffered, Value::Buffered(_, _)) => Ok(value),
            (_, Value::Null) if matches!(self.initial(), Some(Value::Null)) => Ok(value),
            (Self::Boolean, Value::Int(n)) => Ok(Value::Int(i32::from(n as u8))),
            _ => Err("unsupported or incompatible variable assignment"),
        }
    }
}

struct Local<'a> {
    kind: Kind,
    value: Option<Value<'a>>,
}

pub(super) struct Locals<'a>(Vec<Local<'a>>);

impl<'a> Locals<'a> {
    pub fn parse(body: &Body, tables: &Tables<'_>) -> CliResult<Self> {
        if body.local_signature == 0 {
            return Ok(Self(Vec::new()));
        }
        let [LOCAL_SIG, data @ ..] = tables.local_signature(body.local_signature)? else {
            return Err("expected a local signature");
        };
        let (count, mut tail) = compressed(data)?;
        if count == 0 || count > MAX_LOCALS {
            return Err("invalid local count");
        }
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            let kind = Kind::parse(&mut tail, tables)?;
            let value = if body.init_locals {
                kind.initial()
            } else {
                None
            };
            slots.push(Local { kind, value });
        }
        if !tail.is_empty() {
            return Err("trailing bytes in local signature");
        }
        Ok(Self(slots))
    }

    pub fn load(&self, index: usize) -> CliResult<Value<'a>> {
        self.0
            .get(index)
            .ok_or("invalid local index")?
            .value
            .ok_or("unsupported or uninitialized local")
    }

    pub fn store(&mut self, index: usize, value: Value<'a>) -> CliResult<()> {
        let slot = self.0.get_mut(index).ok_or("invalid local index")?;
        slot.value = Some(slot.kind.assign(value)?);
        Ok(())
    }
}

pub(super) struct CallFrame<'a> {
    args: Vec<Value<'a>>,
    result: u8,
}

impl<'a> CallFrame<'a> {
    pub fn parse(
        tables: &Tables<'_>,
        method: &Method<'_>,
        caller: Option<&mut Vec<Value<'a>>>,
    ) -> CliResult<Self> {
        const MAX_PARAMETERS: usize = 16;
        let &[convention, count, result, ref rest @ ..] = method.signature else {
            return Err("truncated method signature");
        };
        let instance = convention == 0x20;
        if instance && caller.is_none() {
            return Err("expected static entry");
        }
        match result {
            ELEMENT_TYPE_VOID | ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 => {}
            ELEMENT_TYPE_I8 | STRING | BOOLEAN if caller.is_some() => {}
            _ => return Err("unsupported managed return type"),
        }
        let Some(stack) = caller else {
            let args = match (count, rest) {
                (0, []) => Vec::new(),
                (1, [SZARRAY, STRING]) => vec![Value::Arguments],
                _ => return Err("unsupported entry parameters"),
            };
            return Ok(Self { args, result });
        };
        let count = usize::from(count) + usize::from(instance);
        if count > MAX_PARAMETERS || count > stack.len() {
            return Err("invalid managed parameter count");
        }
        let mut tail = rest;
        let mut args = stack.split_off(stack.len() - count);
        if instance && !matches!(args[0], Value::Instance(target) if target.owner == method.owner) {
            return Err("invalid instance method receiver");
        }
        for value in &mut args[usize::from(instance)..] {
            *value = Kind::parse(&mut tail, tables)?.assign(*value)?;
        }
        if !tail.is_empty() {
            return Err("trailing bytes in method signature");
        }
        Ok(Self { args, result })
    }

    pub fn argument(&self, slot: usize) -> CliResult<Value<'a>> {
        self.args
            .get(slot)
            .copied()
            .ok_or("missing managed argument")
    }

    pub fn finish(&self, stack: &[Value<'a>]) -> CliResult<Option<Value<'a>>> {
        match (self.result, stack) {
            (ELEMENT_TYPE_VOID, []) => Ok(None),
            (BOOLEAN, [Value::Int(n)]) => Ok(Some(Value::Int(i32::from(*n as u8)))),
            (STRING, [v @ (Value::Text(_) | Value::Null)])
            | (ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4, [v @ Value::Int(_)])
            | (ELEMENT_TYPE_I8, [v @ Value::Long(_)]) => Ok(Some(*v)),
            _ => Err("invalid return stack"),
        }
    }
}

pub(super) struct Finally {
    protected: Range<usize>,
    handler: Range<usize>,
}

impl Finally {
    pub fn read(emu: &Emu, end: u64, rva: u32, length: usize) -> CliResult<Self> {
        const SMALL_EH: u8 = 1;
        const FAT_EH: u8 = 0x41;
        const FINALLY: u32 = 2;
        let header = u32::from_le_bytes(take(&read_image(emu, end, rva, 4)?, 0)?);
        // Reject chained sections and multiple clauses until nested unwinding is modeled.
        let (flags, start, size, handler, handler_size) = match (header as u8, header >> 8) {
            (SMALL_EH, 16) => {
                let bytes = read_image(emu, end, rva, 16)?;
                let word = |at| take(&bytes, at).map(u16::from_le_bytes).map(u32::from);
                (
                    word(4)?,
                    word(6)?,
                    u32::from(bytes[8]),
                    word(9)?,
                    u32::from(bytes[11]),
                )
            }
            (FAT_EH, 28) => {
                let bytes = read_image(emu, end, rva, 28)?;
                let field = |at| take(&bytes, at).map(u32::from_le_bytes);
                (field(4)?, field(8)?, field(12)?, field(16)?, field(20)?)
            }
            _ => return Err("unsupported method section"),
        };
        if flags != FINALLY {
            return Err("unsupported exception clause");
        }
        let region = |start: u32, size: u32| {
            let end = start.checked_add(size).ok_or("invalid exception range")? as usize;
            if size == 0 || end > length {
                return Err("invalid exception range");
            }
            Ok(start as usize..end)
        };
        let protected = region(start, size)?;
        let handler = region(handler, handler_size)?;
        if protected.end > handler.start {
            return Err("unsupported finally layout");
        }
        Ok(Self { protected, handler })
    }

    pub fn validate(&self, boundary: impl Fn(usize) -> bool) -> CliResult<()> {
        for range in [&self.protected, &self.handler] {
            if !boundary(range.start) || !boundary(range.end) {
                return Err("misaligned exception region");
            }
        }
        Ok(())
    }

    pub fn check_transfer(&self, from: usize, to: usize, fallthrough: bool) -> CliResult<()> {
        let entering = fallthrough && to == self.protected.start;
        if self.handler.contains(&from) != self.handler.contains(&to)
            || (!entering && self.protected.contains(&from) != self.protected.contains(&to))
        {
            return Err("illegal control transfer across exception boundary");
        }
        Ok(())
    }

    pub fn check_return(&self, pc: usize) -> CliResult<()> {
        if self.protected.contains(&pc) || self.handler.contains(&pc) {
            return Err("return inside protected region");
        }
        Ok(())
    }

    pub fn leave(&self, pc: usize, target: usize) -> CliResult<usize> {
        if !self.protected.contains(&pc)
            || self.protected.contains(&target)
            || self.handler.contains(&target)
        {
            return Err("invalid leave target");
        }
        Ok(self.handler.start)
    }

    pub fn in_handler(&self, pc: usize) -> bool {
        self.handler.contains(&pc)
    }
}
