//! Managed locals and normal control flow through protected regions (ECMA-335 II.23.2.6, II.25.4).

use std::cmp::Reverse;
use std::ops::Range;

use super::il::{Instance, ModuleId, Value};
use super::metadata::{Method, Tables, compressed};
use super::{
    Body, CliResult, ELEMENT_TYPE_BOOLEAN as BOOLEAN, ELEMENT_TYPE_BYREF as BYREF,
    ELEMENT_TYPE_CHAR as CHAR, ELEMENT_TYPE_CLASS as CLASS, ELEMENT_TYPE_GENERICINST as GENERIC,
    ELEMENT_TYPE_I4, ELEMENT_TYPE_I8, ELEMENT_TYPE_MVAR, ELEMENT_TYPE_OBJECT as OBJECT,
    ELEMENT_TYPE_PINNED as PINNED, ELEMENT_TYPE_PTR as POINTER, ELEMENT_TYPE_STRING as STRING,
    ELEMENT_TYPE_SZARRAY as SZARRAY, ELEMENT_TYPE_U1 as BYTE, ELEMENT_TYPE_U2 as WORD,
    ELEMENT_TYPE_U4, ELEMENT_TYPE_U8 as U8, ELEMENT_TYPE_VALUETYPE as VALUE_TYPE,
    ELEMENT_TYPE_VOID, FIELD_SIGNATURE, INSTANCE, Image, take,
};
use crate::emu::Emu;

const LOCAL_SIG: u8 = 7;
const MAX_LOCALS: usize = 256;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Int,
    Boolean,
    Byte,
    Word,
    BytePointer,
    MemoryStream,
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
    BytesRef,
    NullableUInt,
    Object,
    Domain,
    Assembly,
    Assemblies,
    Strings,
    Chars,
    InstanceArray,
    StringList,
    Delegate,
    CallbackMap,
    IntMap,
    StringDictionary,
    HybridDictionary,
    AssemblyName,
    Type,
    Guids,
    Sequence,
    Objects,
    Method,
    Parameters,
    ResolveArgs,
    Culture,
    Dictionary,
    GuidMap,
    Deflate,
    Registry,
    Match,
    EventArgs,
    Reference,
    Opaque,
}

impl Kind {
    pub(super) fn field(signature: &[u8], tables: &Tables<'_>) -> CliResult<Self> {
        let [FIELD_SIGNATURE, rest @ ..] = signature else {
            return Err("invalid instance field signature");
        };
        let mut data = rest;
        let kind = Self::parse(&mut data, tables)?;
        if !data.is_empty() {
            return Err("trailing bytes in field signature");
        }
        Ok(kind)
    }

    pub(super) fn spec(mut tail: &[u8], tables: &Tables<'_>) -> CliResult<Self> {
        let kind = Self::parse(&mut tail, tables)?;
        if !tail.is_empty() {
            return Err("trailing bytes in type signature");
        }
        Ok(kind)
    }

    fn parameter(tail: &mut &[u8], tables: &Tables<'_>, generic: Option<Self>) -> CliResult<Self> {
        if let [ELEMENT_TYPE_MVAR, 0, rest @ ..] = *tail {
            *tail = rest;
            return generic.ok_or("unbound generic method argument");
        }
        Self::parse(tail, tables)
    }

    fn generic_reference(tail: &mut &[u8], tables: &Tables<'_>) -> CliResult<Self> {
        const COLLECTIONS: &str = "System.Collections.Generic";
        let (owner, data) = compressed(&tail[1..])?;
        if owner & 3 != 1 {
            return Err("unsupported generic reference");
        }
        let (ns, name) = tables.external_type(owner >> 2)?;
        let (&arity, args) = data.split_first().ok_or("missing type arguments")?;
        let rest = tables.skip_types(args, arity as usize)?;
        let types = &args[..args.len() - rest.len()];
        let kind = match (ns, name, arity, types) {
            ("System", "Func`1", 1, _)
            | ("System", "Func`2", 2, _)
            | ("System", "Func`3", 3, _) => Self::Delegate,
            (COLLECTIONS, "List`1", 1, [STRING]) => Self::StringList,
            (COLLECTIONS, "IEnumerable`1", 1, [STRING]) => Self::Sequence,
            (COLLECTIONS, "IEnumerable`1", 1, [VALUE_TYPE, ty @ ..]) => {
                tables.require_class(ty, "System", "Guid")?;
                Self::Guids
            }
            (COLLECTIONS, "Dictionary`2" | "IDictionary`2", 2, ty) => match ty {
                [STRING, GENERIC, CLASS, args @ ..] => {
                    if tables.class_prefix(args, "System", "Func`3")?
                        != [3, SZARRAY, BYTE, ELEMENT_TYPE_I4, SZARRAY, BYTE]
                    {
                        return Err("unsupported callback signature");
                    }
                    Self::CallbackMap
                }
                [ELEMENT_TYPE_I4, OBJECT] => Self::IntMap,
                [STRING, STRING] => Self::Dictionary,
                [VALUE_TYPE, key @ ..] => {
                    let [CLASS, value @ ..] = tables.class_prefix(key, "System", "Guid")? else {
                        return Err("unsupported dictionary value");
                    };
                    if tables.local_class(value)?.is_none() {
                        tables
                            .require_class(value, "System.Reflection", "Assembly")
                            .or_else(|_| {
                                tables.require_class(
                                    value,
                                    "System.Text.RegularExpressions",
                                    "Match",
                                )
                            })?;
                    }
                    Self::GuidMap
                }
                _ => return Err("unsupported dictionary arguments"),
            },
            _ => return Err("unsupported generic reference"),
        };
        *tail = rest;
        Ok(kind)
    }

    fn parse(tail: &mut &[u8], tables: &Tables<'_>) -> CliResult<Self> {
        let (&ty, rest) = tail.split_first().ok_or("truncated variable type")?;
        *tail = rest;
        Ok(match ty {
            ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 => Self::Int,
            ELEMENT_TYPE_I8 => Self::Long,
            U8 => Self::Opaque,
            BOOLEAN => Self::Boolean,
            BYTE => Self::Byte,
            WORD => Self::Word,
            PINNED if tail.starts_with(&[BYREF, BYTE]) => {
                *tail = &tail[2..];
                Self::BytePointer
            }
            POINTER if tail.first() == Some(&BYTE) => {
                *tail = &tail[1..];
                Self::BytePointer
            }
            STRING => Self::String,
            OBJECT => Self::Object,
            BYREF if tail.starts_with(&[SZARRAY, BYTE]) => {
                *tail = &tail[2..];
                Self::BytesRef
            }
            GENERIC if tail.first() == Some(&VALUE_TYPE) => {
                let args = tables.class_prefix(&tail[1..], "System", "Nullable`1")?;
                let [1, ELEMENT_TYPE_U4, rest @ ..] = args else {
                    return Err("unsupported nullable type");
                };
                *tail = rest;
                Self::NullableUInt
            }
            SZARRAY => {
                let (&element, rest) = tail.split_first().ok_or("truncated array type")?;
                *tail = rest;
                match element {
                    VALUE_TYPE => {
                        *tail = tables.class_prefix(tail, "System", "Guid")?;
                        Self::Guids
                    }
                    CHAR => Self::Chars,
                    BYTE => Self::Bytes,
                    OBJECT => Self::Objects,
                    STRING => Self::Strings,
                    CLASS => {
                        let (coded, rest) = compressed(tail)?;
                        if coded & 3 == 0 {
                            tables.check_type(coded)?;
                            *tail = rest;
                            Self::InstanceArray
                        } else if let Ok(rest) =
                            tables.class_prefix(tail, "System.Reflection", "Assembly")
                        {
                            *tail = rest;
                            Self::Assemblies
                        } else {
                            *tail =
                                tables.class_prefix(tail, "System.Reflection", "ParameterInfo")?;
                            Self::Parameters
                        }
                    }
                    _ => return Err("unsupported array type"),
                }
            }
            GENERIC if tail.first() == Some(&CLASS) => Self::generic_reference(tail, tables)?,
            CLASS | VALUE_TYPE => {
                let (coded, rest) = compressed(tail)?;
                tables.check_type(coded)?;
                *tail = rest;
                // Keep unrelated reference slots nullable without loading their assemblies.
                if ty == VALUE_TYPE {
                    if tables.int_enum(coded)? {
                        Self::Int
                    } else if coded & 3 == 1
                        && tables.external_type(coded >> 2) == Ok(("System", "Guid"))
                    {
                        Self::Guid
                    } else {
                        Self::Opaque
                    }
                } else if coded & 3 != 1 {
                    Self::Reference
                } else {
                    match tables.external_type(coded >> 2) {
                        Ok(("System.Reflection", "MethodInfo" | "MethodBase")) => Self::Method,
                        Ok(("System", "Type")) => Self::Type,
                        Ok(("System.Reflection", "Assembly")) => Self::Assembly,
                        Ok(("System.Reflection", "AssemblyName")) => Self::AssemblyName,
                        Ok(("System", "ResolveEventArgs")) => Self::ResolveArgs,
                        Ok(("System.Globalization", "CultureInfo")) => Self::Culture,
                        Ok(("System.IO.Compression", "DeflateStream")) => Self::Deflate,
                        Ok(("System.Text.RegularExpressions", "Match")) => Self::Match,
                        Ok(("Microsoft.Win32", "RegistryKey")) => Self::Registry,
                        Ok(("System.Collections.Specialized", "HybridDictionary")) => {
                            Self::HybridDictionary
                        }
                        Ok(("System.Collections.Specialized", "StringDictionary")) => {
                            Self::StringDictionary
                        }
                        Ok(("System", "AppDomain")) => Self::Domain,
                        Ok(("System", "EventArgs")) => Self::EventArgs,
                        Ok(("System.IO", "FileStream")) => Self::File,
                        Ok(("System.IO", "DirectoryInfo")) => Self::Directory,
                        Ok(("System.Diagnostics", "Stopwatch")) => Self::Stopwatch,
                        Ok(("System.Diagnostics", "ProcessStartInfo")) => Self::StartInfo,
                        Ok(("System.Diagnostics", "Process")) => Self::Process,
                        Ok(("System.IO", "BinaryReader")) => Self::Reader,
                        Ok(("System.IO", "MemoryStream")) => Self::MemoryStream,
                        Ok(("System.IO", "Stream")) => Self::Stream,
                        Ok(("System.IO", "BufferedStream")) => Self::Buffered,
                        _ => Self::Reference,
                    }
                }
            }
            _ => return Err("unsupported variable type"),
        })
    }

    pub(super) fn initial(&self) -> Option<Value<'static>> {
        match self {
            Self::Int | Self::Boolean | Self::Byte | Self::Word => Some(Value::Int(0)),
            Self::Long => Some(Value::Long(0)),
            Self::Guid => Some(Value::Guid([0; 16])),
            Self::Opaque | Self::BytesRef => None,
            Self::NullableUInt => Some(Value::NullableUInt(None)),
            _ => Some(Value::Null),
        }
    }

    pub(super) fn assign<'a>(&self, value: Value<'a>) -> CliResult<Value<'a>> {
        match (self, value) {
            (Self::Int, Value::Int(_))
            | (Self::Long, Value::Long(_))
            | (Self::Guid, Value::Guid(_))
            | (Self::Type, Value::Type(_))
            | (Self::Sequence, Value::Sequence(_) | Value::Strings(_))
            | (Self::Guids, Value::Guids(_))
            | (Self::Reference, Value::Instance(_))
            | (Self::Stream, Value::Instance(Instance { stream: true, .. }))
            | (Self::String, Value::Text(_))
            | (Self::Object | Self::Domain, Value::Domain)
            | (Self::Objects, Value::Objects(_))
            | (Self::Registry, Value::Registry(_))
            | (Self::Match, Value::Match(_))
            | (Self::Method, Value::Entry(_))
            | (Self::Parameters, Value::Parameters(_))
            | (Self::Assembly, Value::Assembly | Value::Loaded(_))
            | (Self::Chars, Value::Chars(_))
            | (Self::StringDictionary, Value::StringDictionary(_))
            | (Self::HybridDictionary, Value::HybridDictionary(_))
            | (Self::Strings, Value::Strings(_) | Value::Arguments)
            | (Self::Assemblies, Value::Assemblies(_))
            | (Self::AssemblyName, Value::AssemblyName(_))
            | (Self::ResolveArgs, Value::ResolveArgs(_))
            | (Self::Culture, Value::Culture)
            | (Self::InstanceArray, Value::List(_))
            | (Self::StringList, Value::List(_))
            | (Self::IntMap, Value::IntMap(_))
            | (Self::Dictionary, Value::Dictionary(_))
            | (Self::GuidMap, Value::GuidMap(_))
            | (
                Self::Object,
                Value::Object(_)
                | Value::List(_)
                | Value::Instance(_)
                | Value::IntMap(_)
                | Value::CallbackMap(_)
                | Value::Delegate(_)
                | Value::Bytes(_)
                | Value::Text(_),
            )
            | (Self::Delegate, Value::Delegate(_))
            | (Self::CallbackMap, Value::CallbackMap(_))
            | (Self::Stream | Self::Deflate, Value::Deflate(_))
            | (Self::EventArgs, Value::EventArgs)
            | (Self::BytesRef, Value::ByteAddress(_))
            | (Self::NullableUInt, Value::NullableUInt(_))
            | (Self::Object, Value::BoxedInt(_))
            | (Self::Bytes, Value::Bytes(_))
            | (Self::Reader, Value::Reader(_))
            | (Self::Directory, Value::Directory(_))
            | (Self::Stopwatch, Value::Stopwatch(_))
            | (Self::StartInfo, Value::StartInfo(_))
            | (Self::Process, Value::Process(_))
            | (Self::Stream, Value::Resource(_))
            | (Self::Stream | Self::MemoryStream, Value::MemoryStream(_))
            | (Self::Stream | Self::File, Value::File(_))
            | (Self::Stream | Self::Buffered, Value::Buffered(_, _)) => Ok(value),
            (_, Value::Null) if matches!(self.initial(), Some(Value::Null)) => Ok(value),
            (Self::BytePointer, Value::Pointer(_, _)) => Ok(value),
            (Self::BytePointer, Value::Int(0)) => Ok(Value::Null),
            (Self::Word, Value::Int(n)) => Ok(Value::Int(n & u16::MAX as i32)),
            (Self::Byte | Self::Boolean, Value::Int(n)) => Ok(Value::Int(n & u8::MAX as i32)),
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

    pub fn address(&mut self, index: usize, refs: &mut Vec<Value<'a>>) -> CliResult<Value<'a>> {
        let local = self.0.get_mut(index).ok_or("invalid local index")?;
        if !matches!(local.kind, Kind::Bytes) {
            return Ok(Value::LocalAddress(index));
        }
        let value = local.value.ok_or("uninitialized array reference")?;
        if matches!(value, Value::ByteAddress(_)) {
            return Ok(value);
        }
        let addr = Value::ByteAddress(refs.len());
        refs.push(value);
        local.value = Some(addr);
        Ok(addr)
    }

    pub fn read(&self, index: usize, refs: &[Value<'a>]) -> CliResult<Value<'a>> {
        match self.load(index)? {
            Value::ByteAddress(id) => refs.get(id).copied().ok_or("invalid array reference"),
            value => Ok(value),
        }
    }

    pub fn write(
        &mut self,
        index: usize,
        value: Value<'a>,
        refs: &mut [Value<'a>],
    ) -> CliResult<()> {
        if let Some(Value::ByteAddress(id)) = self.0.get(index).and_then(|local| local.value) {
            return Self::store_ref(refs, id, value);
        }
        self.store(index, value)
    }

    pub fn store_ref(refs: &mut [Value<'a>], index: usize, value: Value<'a>) -> CliResult<()> {
        *refs.get_mut(index).ok_or("invalid array reference")? = Kind::Bytes.assign(value)?;
        Ok(())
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
    args: Vec<Local<'a>>,
    pub(super) generic: Option<Kind>,
    result: Option<Kind>,
}

impl<'a> CallFrame<'a> {
    pub fn parse(
        tables: &Tables<'_>,
        method: &Method<'_>,
        caller: Option<&mut Vec<Value<'a>>>,
        module: ModuleId,
        generic: Option<Kind>,
    ) -> CliResult<Self> {
        const MAX_PARAMETERS: usize = 16;
        let (&convention, signature) = method
            .signature
            .split_first()
            .ok_or("missing calling convention")?;
        let signature = if generic.is_some() {
            signature
                .strip_prefix(&[1])
                .ok_or("invalid generic method")?
        } else {
            signature
        };
        let &[count, result, ref rest @ ..] = signature else {
            return Err("truncated method signature");
        };
        let instance = convention & INSTANCE != 0;
        if instance && caller.is_none() {
            return Err("expected static entry");
        }
        let mut tail = &signature[1..];
        let result = match result {
            ELEMENT_TYPE_VOID => {
                tail = rest;
                None
            }
            ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 => Some(Kind::parameter(&mut tail, tables, generic)?),
            _ if caller.is_some() && result != BYREF => {
                Some(Kind::parameter(&mut tail, tables, generic)?)
            }
            _ => return Err("unsupported managed return type"),
        };
        let Some(stack) = caller else {
            let args = match (count, tail) {
                (0, []) => Vec::new(),
                (1, [SZARRAY, STRING]) => vec![Local {
                    kind: Kind::Strings,
                    value: Some(Value::Arguments),
                }],
                _ => return Err("unsupported entry parameters"),
            };
            return Ok(Self {
                args,
                result,
                generic,
            });
        };
        let count = usize::from(count) + usize::from(instance);
        if count > MAX_PARAMETERS || count > stack.len() {
            return Err("invalid managed parameter count");
        }
        let mut args = Vec::with_capacity(count);
        for (index, value) in stack.drain(stack.len() - count..).enumerate() {
            if instance && index == 0 {
                if !matches!(value, Value::Instance(target) if target.assembly==module && target.owner == method.owner)
                {
                    return Err("invalid instance method receiver");
                }
                // The implicit instance cannot be replaced via starg.
                args.push(Local {
                    kind: Kind::Opaque,
                    value: Some(value),
                });
            } else {
                let kind = Kind::parameter(&mut tail, tables, generic)?;
                let value = Some(kind.assign(value)?);
                args.push(Local { kind, value });
            }
        }
        if !tail.is_empty() {
            return Err("trailing bytes in method signature");
        }
        Ok(Self {
            args,
            result,
            generic,
        })
    }

    pub fn argument(&self, slot: usize) -> CliResult<Value<'a>> {
        self.args
            .get(slot)
            .and_then(|slot| slot.value)
            .ok_or("missing managed argument")
    }

    pub fn store_argument(&mut self, slot: usize, value: Value<'a>) -> CliResult<()> {
        let arg = self.args.get_mut(slot).ok_or("missing managed argument")?;
        arg.value = Some(arg.kind.assign(value)?);
        Ok(())
    }

    pub fn finish(&self, stack: &[Value<'a>]) -> CliResult<Option<Value<'a>>> {
        match (&self.result, stack) {
            (None, []) => Ok(None),
            (Some(kind), [value]) => Ok(Some(kind.assign(*value)?)),
            _ => Err("invalid return stack"),
        }
    }
}

struct Clause {
    catch_type: Option<u32>,
    protected: Range<usize>,
    handler: Range<usize>,
}

impl Clause {
    fn parse(bytes: &[u8], length: usize) -> CliResult<Self> {
        const FINALLY: u32 = 2;
        let (flags, start, size, handler, handler_size) =
            if bytes.len() == ExceptionRegions::SMALL_CLAUSE {
                let word = |at| take(bytes, at).map(u16::from_le_bytes).map(u32::from);
                (
                    word(0)?,
                    word(2)?,
                    bytes[4] as u32,
                    word(5)?,
                    bytes[7] as u32,
                )
            } else {
                let field = |at| take(bytes, at).map(u32::from_le_bytes);
                (field(0)?, field(4)?, field(8)?, field(12)?, field(16)?)
            };
        let token = u32::from_le_bytes(take(bytes, bytes.len() - size_of::<u32>())?);
        let catch_type = match flags {
            0 => Some(token),
            FINALLY if token == 0 => None,
            _ => return Err("unsupported exception clause"),
        };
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
            return Err("unsupported exception layout");
        }
        Ok(Self {
            catch_type,
            protected,
            handler,
        })
    }
}

pub(super) struct ExceptionRegions(Vec<Clause>);

impl ExceptionRegions {
    const SMALL_CLAUSE: usize = 12;
    const FAT_CLAUSE: usize = 24;
    const MAX_CLAUSES: usize = 32;

    pub fn read(emu: &Emu, image: Image<'_>, rva: u32, length: usize) -> CliResult<Self> {
        const SMALL_EH: u8 = 1;
        const FAT_EH: u8 = 0x41;
        const HEADER: usize = 4;
        let header = u32::from_le_bytes(take(&image.read(emu, rva, HEADER)?, 0)?);
        let width = match header as u8 {
            SMALL_EH => Self::SMALL_CLAUSE,
            FAT_EH => Self::FAT_CLAUSE,
            _ => return Err("unsupported method section"),
        };
        let size = (header >> 8) as usize;
        if size <= HEADER
            || size > HEADER + width * Self::MAX_CLAUSES
            || !(size - HEADER).is_multiple_of(width)
        {
            return Err("invalid exception section size");
        }
        let bytes = image.read(emu, rva, size)?;
        let mut clauses = bytes[HEADER..]
            .chunks_exact(width)
            .map(|bytes| Clause::parse(bytes, length))
            .collect::<CliResult<Vec<_>>>()?;
        // Schedule outer targets first so the innermost cleanup runs first.
        clauses.sort_by_key(|clause| (clause.protected.start, Reverse(clause.handler.end)));
        for (i, outer) in clauses.iter().enumerate() {
            for inner in &clauses[i + 1..] {
                if inner.protected.start >= outer.handler.end {
                    break;
                }
                if inner.handler.end > outer.protected.end {
                    return Err("overlapping or nested handler bodies");
                }
            }
        }
        Ok(Self(clauses))
    }

    pub fn validate(&self, tables: &Tables<'_>, boundary: impl Fn(usize) -> bool) -> CliResult<()> {
        for clause in &self.0 {
            if let Some(token) = clause.catch_type {
                tables.check_catch_type(token)?;
            }
            for range in [&clause.protected, &clause.handler] {
                if !boundary(range.start) || !boundary(range.end) {
                    return Err("misaligned exception region");
                }
            }
        }
        Ok(())
    }

    pub fn check_transfer(&self, from: usize, to: usize, empty_stack: bool) -> CliResult<()> {
        for clause in &self.0 {
            // A branch may enter a try block at its first instruction with
            // an empty stack, never at an interior offset or inside a handler.
            let entering = empty_stack && to == clause.protected.start;
            if clause.handler.contains(&from) != clause.handler.contains(&to)
                || (!entering && clause.protected.contains(&from) != clause.protected.contains(&to))
            {
                return Err("illegal control transfer across exception boundary");
            }
        }
        Ok(())
    }

    pub fn check_return(&self, pc: usize) -> CliResult<()> {
        if self.0.iter().any(|c| c.protected.contains(&pc)) || self.in_handler(pc) {
            return Err("return inside protected region");
        }
        Ok(())
    }

    pub fn leave(&self, pc: usize, target: usize, pending: &mut Vec<usize>) -> CliResult<()> {
        if !pending.is_empty() || self.in_handler(pc) || self.in_handler(target) {
            return Err("invalid leave target");
        }
        pending.push(target);
        let mut exits = false;
        for clause in &self.0 {
            match (
                clause.protected.contains(&pc),
                clause.protected.contains(&target),
            ) {
                (true, false) => {
                    // A normal leave skips catch clauses. Actual throws still stop the interpreter.
                    exits = true;
                    if clause.catch_type.is_none() {
                        pending.push(clause.handler.start);
                    }
                }
                (false, true) => return Err("leave enters protected region"),
                _ => {}
            }
        }
        if !exits {
            return Err("leave does not exit a protected region");
        }
        Ok(())
    }

    pub fn in_handler(&self, pc: usize) -> bool {
        self.0.iter().any(|c| c.handler.contains(&pc))
    }
}
