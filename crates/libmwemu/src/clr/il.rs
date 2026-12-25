//! Bounded execution of IL methods (ECMA-335 III).

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;
use std::{mem, slice};

use arrays::{ByteArrays, Operation};

use super::frame::{CallFrame, Kind, Locals};
use super::metadata::{Import, Member, Tables, compressed, is_member, is_spec};
use super::{
    Body, CliResult, ELEMENT_TYPE_BOOLEAN, ELEMENT_TYPE_BYREF as BYREF, ELEMENT_TYPE_CLASS,
    ELEMENT_TYPE_GENERICINST, ELEMENT_TYPE_I as NATIVE_INT, ELEMENT_TYPE_I4, ELEMENT_TYPE_I8,
    ELEMENT_TYPE_MVAR, ELEMENT_TYPE_OBJECT, ELEMENT_TYPE_STRING, ELEMENT_TYPE_SZARRAY,
    ELEMENT_TYPE_U1, ELEMENT_TYPE_U4, ELEMENT_TYPE_VALUETYPE, ELEMENT_TYPE_VAR as VAR,
    ELEMENT_TYPE_VOID, FIELD_SIGNATURE, INSTANCE, INSTANTIATION, Image, method_body, take,
};
use crate::emu::Emu;
use crate::winapi::common::{crt_arguments, handles, modules};
use crate::winapi::log_api;
use crate::windows::constants::errors::ERROR_INVALID_WINDOW_HANDLE;
use crate::windows::constants::files::STD_OUTPUT_HANDLE;
use crate::windows::time::guest_file_time;

mod arrays;
mod assembly;
mod collections;
mod delegates;
mod io;
mod objects;
mod process;
mod reflection;
mod text;

const NOP: u8 = 0x00;
const LDARG_0: u8 = 0x02;
const LDARG_3: u8 = 0x05;
const LDLOC_0: u8 = 0x06;
const LDLOC_3: u8 = 0x09;
const STLOC_0: u8 = 0x0a;
const STLOC_3: u8 = 0x0d;
const LDARG_S: u8 = 0x0e;
const STARG_S: u8 = 0x10;
const LDLOC_S: u8 = 0x11;
const LDLOCA_S: u8 = 0x12;
const STLOC_S: u8 = 0x13;
const LDNULL: u8 = 0x14;
const LDC_I4_M1: u8 = 0x15;
const LDC_I4_0: u8 = 0x16;
const LDC_I4_8: u8 = 0x1e;
const LDC_I4_S: u8 = 0x1f;
const LDC_I4: u8 = 0x20;
const DUP: u8 = 0x25;
const POP: u8 = 0x26;
const CALL: u8 = 0x28;
const RET: u8 = 0x2a;
const BR_S: u8 = 0x2b;
const BRFALSE_S: u8 = 0x2c;
const BRTRUE_S: u8 = 0x2d;
const BEQ_S: u8 = 0x2e;
const BGE_S: u8 = 0x2f;
const BGT_S: u8 = 0x30;
const BLE_S: u8 = 0x31;
const BLT_S: u8 = 0x32;
const BNE_UN_S: u8 = 0x33;
const BR: u8 = 0x38;
const BRFALSE: u8 = 0x39;
const BRTRUE: u8 = 0x3a;
const BEQ: u8 = 0x3b;
const BGE: u8 = 0x3c;
const BGT: u8 = 0x3d;
const BLE: u8 = 0x3e;
const BLT: u8 = 0x3f;
const BNE_UN: u8 = 0x40;
const SWITCH: u8 = 0x45;
const LDIND_U1: u8 = 0x47;
const LDIND_U2: u8 = 0x49;
const LDIND_I4: u8 = 0x4a;
const STIND_REF: u8 = 0x51;
const STIND_I1: u8 = 0x52;
const STIND_I4: u8 = 0x54;
const ADD: u8 = 0x58;
const SUB: u8 = 0x59;
const MUL: u8 = 0x5a;
const AND: u8 = 0x5f;
const XOR: u8 = 0x61;
const SHL: u8 = 0x62;
const SHR: u8 = 0x63;
const CONV_I4: u8 = 0x69;
const CONV_I8: u8 = 0x6a;
const CALLVIRT: u8 = 0x6f;
const LDSTR: u8 = 0x72;
const NEWOBJ: u8 = 0x73;
const CASTCLASS: u8 = 0x74;
const ISINST: u8 = 0x75;
const THROW: u8 = 0x7a;
const LDFLD: u8 = 0x7b;
const STFLD: u8 = 0x7d;
const LDSFLD: u8 = 0x7e;
const LDSFLDA: u8 = 0x7f;
const STSFLD: u8 = 0x80;
const BOX: u8 = 0x8c;
const NEWARR: u8 = 0x8d;
const LDLEN: u8 = 0x8e;
const LDELEMA: u8 = 0x8f;
const LDELEM_U1: u8 = 0x91;
const LDELEM_REF: u8 = 0x9a;
const STELEM_I2: u8 = 0x9d;
const STELEM_REF: u8 = 0xa2;
const UNBOX_ANY: u8 = 0xa5;
const LDTOKEN: u8 = 0xd0;
const CONV_U2: u8 = 0xd1;
const CONV_U1: u8 = 0xd2;
const CONV_I: u8 = 0xd3;
const ENDFINALLY: u8 = 0xdc;
const LEAVE: u8 = 0xdd;
const LEAVE_S: u8 = 0xde;
const CONV_U: u8 = 0xe0;
const PREFIX: u8 = 0xfe;

// Second byte of instructions introduced by PREFIX.
const CEQ: u8 = 0x01;
const CGT: u8 = 0x02;
const CLT: u8 = 0x04;
const LDFTN: u8 = 0x06;
const INITOBJ: u8 = 0x15;
const CONSTRAINED: u8 = 0x16;
const RETHROW: u8 = 0x1a;

// Shared by the entry point, initializers, loaded assemblies and callbacks.
// An explicit guest instruction limit still takes precedence.
const MAX_DEPTH: usize = 16;
const DEFAULT_STEPS: usize = 524_288;
const MAX_STEPS: u64 = 16_777_216;
const MAX_OTHER_CALLS: usize = 4096;
const MAX_GUID_ARRAYS: usize = 128;
const MAX_GENERATED_STRINGS: usize = 128;
const MAX_STRING_UNITS: usize = 32_766;
const MAX_DECODED_OPS: usize = 65_536;
const MAX_METHODS: usize = 256;

#[derive(Clone, Copy)]
enum Branch {
    Always,
    If(bool),
    Equal,
    NotEqual,
    GreaterEqual,
    Greater,
    LessEqual,
    Less,
}

enum Op {
    Load(usize),
    Store(usize),
    LocalAddress(usize),
    Constrained { ty: u32, method: u32 },
    Argument(usize),
    StoreArgument(usize),
    StoreChar,
    Length,
    Byte,
    ConvertLong,
    Element,
    ConvertInt,
    Convert(u8),
    Indirect(u8),
    Switch(Vec<usize>),
    Leave(usize),
    EndFinally,
    StoreRef,
    StoreObject,
    Unsupported,
    Null,
    Token(u8, u32),
    Function(u32),
    InitObject(u32),
    Nop,
    Constant(i32),
    Duplicate,
    Pop,
    Return,
    Branch { condition: Branch, target: usize },
    Binary(u8),
}

fn decode(code: &[u8], pc: &mut usize) -> CliResult<Op> {
    let opcode = *code.get(*pc).ok_or("missing IL opcode")?;
    *pc += 1;
    let operand = match opcode {
        SWITCH => {
            let count = u32::from_le_bytes(take(code, *pc)?) as usize;
            *pc += size_of::<u32>();
            if count > (code.len() - *pc) / size_of::<u32>() {
                return Err("truncated switch table");
            }
            let end = *pc + count * size_of::<u32>();
            let targets = code[*pc..end]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| {
                    end.checked_add_signed(i32::from_le_bytes(*bytes) as isize)
                        .ok_or("invalid switch target")
                })
                .collect::<CliResult<_>>()?;
            *pc = end;
            return Ok(Op::Switch(targets));
        }
        LDARG_S | STARG_S..=STLOC_S => {
            let slot = usize::from(*code.get(*pc).ok_or("missing local index")?);
            *pc += 1;
            return Ok(match opcode {
                LDARG_S => Op::Argument(slot),
                STARG_S => Op::StoreArgument(slot),
                LDLOC_S => Op::Load(slot),
                LDLOCA_S => Op::LocalAddress(slot),
                _ => Op::Store(slot),
            });
        }
        LDC_I4_S | BR_S..=BNE_UN_S | LEAVE_S => {
            let value = *code.get(*pc).ok_or("truncated short operand")?;
            *pc += 1;
            value as i8 as i32
        }
        PREFIX if matches!(code.get(*pc).copied(), Some(CEQ | CGT | CLT)) => {
            let comparison = code[*pc];
            *pc += 1;
            return Ok(Op::Binary(comparison));
        }
        // Decode the entire prefixed instruction as a unit so a branch cannot enter its operand.
        PREFIX if code.get(*pc) == Some(&CONSTRAINED) => {
            let bytes = take::<10>(code, *pc)?;
            if bytes[5] != CALLVIRT {
                return Err("unsupported constrained prefix");
            }
            *pc += bytes.len();
            return Ok(Op::Constrained {
                ty: u32::from_le_bytes(take(&bytes, 1)?),
                method: u32::from_le_bytes(take(&bytes, 6)?),
            });
        }
        PREFIX if code.get(*pc) == Some(&INITOBJ) => {
            let token = u32::from_le_bytes(take(code, *pc + 1)?);
            *pc += 1 + size_of::<u32>();
            return Ok(Op::InitObject(token));
        }
        PREFIX if code.get(*pc) == Some(&RETHROW) => {
            *pc += 1;
            return Ok(Op::Unsupported);
        }
        PREFIX if code.get(*pc) == Some(&LDFTN) => {
            let token = u32::from_le_bytes(take(code, *pc + 1)?);
            *pc += 1 + size_of::<u32>();
            return Ok(Op::Function(token));
        }
        CALL | CALLVIRT | NEWOBJ | LDFLD | STFLD | LDSFLD | LDSFLDA | STSFLD | LDSTR | NEWARR
        | LDTOKEN | BOX | CASTCLASS | ISINST | UNBOX_ANY | LDELEMA => {
            let token = u32::from_le_bytes(take(code, *pc)?);
            *pc += size_of::<u32>();
            return Ok(Op::Token(opcode, token));
        }
        LDC_I4 | BR..=BNE_UN | LEAVE => {
            let value = i32::from_le_bytes(take(code, *pc)?);
            *pc += size_of::<i32>();
            value
        }
        _ => 0,
    };
    Ok(match opcode {
        NOP => Op::Nop,
        LDLOC_0..=LDLOC_3 => Op::Load(usize::from(opcode - LDLOC_0)),
        STLOC_0..=STLOC_3 => Op::Store(usize::from(opcode - STLOC_0)),
        LDARG_0..=LDARG_3 => Op::Argument(usize::from(opcode - LDARG_0)),
        LDLEN => Op::Length,
        LDELEM_REF => Op::Element,
        CONV_U1 | CONV_U2 | CONV_U | CONV_I => Op::Convert(opcode),
        LDIND_U1 | LDIND_U2 | LDIND_I4 | STIND_I1 | STIND_I4 => Op::Indirect(opcode),
        CONV_I4 => Op::ConvertInt,
        STIND_REF => Op::StoreRef,
        STELEM_REF => Op::StoreObject,
        STELEM_I2 => Op::StoreChar,
        THROW => Op::Unsupported,
        CONV_I8 => Op::ConvertLong,
        LDELEM_U1 => Op::Byte,
        ENDFINALLY => Op::EndFinally,
        LEAVE | LEAVE_S => Op::Leave(
            pc.checked_add_signed(operand as isize)
                .ok_or("invalid leave offset")?,
        ),
        LDNULL => Op::Null,
        LDC_I4_M1..=LDC_I4_8 => Op::Constant(opcode as i32 - LDC_I4_0 as i32),
        LDC_I4 | LDC_I4_S => Op::Constant(operand),
        DUP => Op::Duplicate,
        POP => Op::Pop,
        RET => Op::Return,
        BR_S..=BNE_UN_S | BR..=BNE_UN => {
            let condition = match opcode {
                BRFALSE_S | BRFALSE => Branch::If(false),
                BRTRUE_S | BRTRUE => Branch::If(true),
                BEQ_S | BEQ => Branch::Equal,
                BNE_UN_S | BNE_UN => Branch::NotEqual,
                BGE_S | BGE => Branch::GreaterEqual,
                BGT_S | BGT => Branch::Greater,
                BLE_S | BLE => Branch::LessEqual,
                BLT_S | BLT => Branch::Less,
                _ => Branch::Always,
            };
            let target = pc
                .checked_add_signed(operand as isize)
                .ok_or("invalid branch offset")?;
            Op::Branch { condition, target }
        }
        ADD | SUB | MUL | AND | SHL | SHR | XOR => Op::Binary(opcode),
        _ => return Err("unsupported IL opcode"),
    })
}

// None identifies the original executable. Loaded assemblies use stable arena indices.
pub(super) type ModuleId = Option<usize>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TypeIdentity {
    Definition(Handle),
    SystemObject,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Handle {
    module: ModuleId,
    token: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Instance {
    pub(super) owner: usize,
    pub(super) assembly: ModuleId,
    id: usize,
    pub(super) stream: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Callback {
    handle: Handle,
    target: Option<Instance>,
}

#[derive(Clone, Copy)]
pub(super) struct Selector {
    target: Instance,
    method: u32,
}

#[derive(Clone, Copy)]
pub(super) enum ReaderSource {
    File(usize),
    Resource(usize),
    Memory(usize),
}

#[derive(Clone, Copy)]
pub(super) enum Value<'a> {
    Arguments,
    Strings(usize),
    Chars(usize),
    StringDictionary(usize),
    HybridDictionary(usize),
    Long(i64),
    File(usize),
    Directory(&'a [u8]),
    Reader(ReaderSource),
    Buffered(usize, usize),
    Bytes(usize),
    Utf8,
    Unicode,
    Ascii,
    Resource(usize),
    MemoryStream(usize),
    FieldHandle(u32),
    Assembly,
    EventHandler(Handle),
    EventArgs,
    Instance(Instance),
    Selector(Selector),
    Projection(Selector),
    NullWindow,
    Int(i32),
    Null,
    Text(&'a [u8]),
    Address(u32),
    DateTime(u64),
    Guid([u8; 16]),
    LocalAddress(usize),
    Object(usize),
    Assemblies(usize),
    AssemblyName(&'a [u8]),
    Culture,
    ResolveArgs(&'a [u8]),
    Deflate(usize),
    Loaded(usize),
    Entry(usize),
    Parameters(usize),
    Objects(usize),
    ResourceSet(u32),
    ByteAddress(usize),
    // A managed interior address never denotes a host or guest virtual address.
    Pointer(usize, usize),
    BoxedInt(i32),
    NullableUInt(Option<u32>),
    TypeHandle(TypeIdentity),
    Type(TypeIdentity),
    Guids(usize),
    IntMap(usize),
    Delegate(Callback),
    Sequence(usize),
    ReaderWriterLock(usize),
    CallbackMap(usize),
    List(usize),
    Md5,
    Regex(usize),
    Match(usize),
    Groups(usize),
    Group(&'a [u8]),
    Registry(&'a [u8]),
    GuidMap(usize),
    Stopwatch(usize),
    StartInfo(usize),
    Process(u32),
    Dictionary(usize),
    Domain,
    Function(u32),
    Resolver(Handle),
}

impl<'a> Value<'a> {
    fn text(self) -> CliResult<&'a [u8]> {
        match self {
            Self::Text(raw) if raw.len().is_multiple_of(size_of::<u16>()) => Ok(raw),
            _ => Err("expected UTF-16 string"),
        }
    }

    fn binary(self, opcode: u8, rhs: Self) -> CliResult<Self> {
        if matches!(opcode, CEQ | CGT | CLT) {
            let order = self.compare(rhs)?;
            let matches = match opcode {
                CGT => order.is_gt(),
                CLT => order.is_lt(),
                _ => order.is_eq(),
            };
            return Ok(Self::Int(i32::from(matches)));
        }
        match (self, rhs) {
            (Self::Pointer(id, offset), Self::Int(n)) if matches!(opcode, ADD | SUB) => {
                let delta = if opcode == SUB { -(n as i64) } else { n as i64 };
                let index = offset
                    .checked_add_signed(delta as isize)
                    .ok_or("invalid managed pointer offset")?;
                Ok(Self::Pointer(id, index))
            }
            (Self::Int(a), Self::Int(b)) => Ok(Self::Int(match opcode {
                ADD => a.wrapping_add(b),
                SUB => a.wrapping_sub(b),
                MUL => a.wrapping_mul(b),
                AND => a & b,
                SHR => a.wrapping_shr(b as u32),
                SHL => a.wrapping_shl(b as u32),
                XOR => a ^ b,
                _ => return Err("invalid binary opcode"),
            })),
            (Self::Long(a), Self::Long(b)) => Ok(match opcode {
                ADD => Self::Long(a.wrapping_add(b)),
                SUB => Self::Long(a.wrapping_sub(b)),
                MUL => Self::Long(a.wrapping_mul(b)),
                AND => Self::Long(a & b),
                XOR => Self::Long(a ^ b),
                _ => return Err("invalid binary opcode"),
            }),
            _ => Err("incompatible numeric operands"),
        }
    }

    fn integer(self) -> CliResult<i32> {
        match self {
            Self::Int(value) => Ok(value),
            _ => Err("expected integer"),
        }
    }

    fn is_reference(self) -> bool {
        matches!(
            self,
            Self::BoxedInt(_)
                | Self::Resource(_)
                | Self::Instance(_)
                | Self::Loaded(_)
                | Self::Assembly
                | Self::MemoryStream(_)
                | Self::Deflate(_)
                | Self::Text(_)
                | Self::Bytes(_)
        )
    }

    fn compare(self, other: Self) -> CliResult<Ordering> {
        match (self, other) {
            (Self::Null, Self::Null) => Ok(Ordering::Equal),
            (Self::Null, object) if object.is_reference() => Ok(Ordering::Less),
            (object, Self::Null) if object.is_reference() => Ok(Ordering::Greater),
            (Self::Int(a), Self::Int(b)) => Ok(a.cmp(&b)),
            (Self::Long(a), Self::Long(b)) => Ok(a.cmp(&b)),
            _ => Err("incompatible numeric comparison"),
        }
    }

    fn truth(self) -> CliResult<bool> {
        match self {
            Self::Int(value) => Ok(value != 0),
            Self::Long(value) => Ok(value != 0),
            Self::Null | Self::NullWindow => Ok(false),
            Self::DateTime(_)
            | Self::Guid(_)
            | Self::NullableUInt(_)
            | Self::ByteAddress(_)
            | Self::LocalAddress(_)
            | Self::Address(_)
            | Self::FieldHandle(_)
            | Self::Function(_) => Err("unsupported truth test"),
            _ => Ok(true),
        }
    }
}

type Stack<'a> = Vec<Value<'a>>;
fn pop<'a>(stack: &mut Stack<'a>) -> CliResult<Value<'a>> {
    stack.pop().ok_or("evaluation stack underflow")
}

#[derive(Default)]
struct Stopwatch {
    started: Option<Duration>,
    elapsed: Duration,
}

impl Stopwatch {
    fn elapsed_at(&self, now: Duration) -> Duration {
        self.elapsed
            + self
                .started
                .map_or(Duration::ZERO, |start| now.saturating_sub(start))
    }
}

struct DecodedMethod {
    body: Body,
    ops: Vec<(usize, Op)>,
}

// The invocation owns all managed values. Calls and initializers share limits and static storage.
struct Runtime<'emu, 'a> {
    module: assembly::Module<'a>,
    emu: &'emu mut Emu,
    arguments: &'a [Vec<u8>],
    temp_path: Option<&'a [u8]>,
    strings: slice::Iter<'a, OnceCell<Vec<u8>>>,
    exit_handlers: Vec<Handle>,
    instances: Vec<objects::Object<'a>>,
    io: io::ManagedIo,
    arrays: ByteArrays,
    byte_refs: Vec<Value<'a>>,
    objects: Vec<Vec<Value<'a>>>,
    guids: Vec<Vec<[u8; 16]>>,
    lists: Vec<Vec<Value<'a>>>,
    locks: Vec<collections::Lock>,
    callbacks: Vec<BTreeMap<&'a [u8], Callback>>,
    sequences: Vec<collections::Sequence<'a>>,
    int_maps: Vec<BTreeMap<i32, Value<'a>>>,
    decoded_ops: usize,
    step_limit: usize,
    other_calls: usize,
    start_infos: Vec<process::StartInfo<'a>>,
    stopwatches: Vec<Stopwatch>,
    dictionaries: Vec<BTreeMap<&'a [u8], &'a [u8]>>,
    resolvers: Vec<Handle>,
    string_arrays: Vec<Vec<&'a [u8]>>,
    text: text::TextState<'a>,
    binding: assembly::Binding<'a>,
    reflection: reflection::Reflection<'a>,
    steps: usize,
}

pub(super) fn run(
    emu: &mut Emu,
    image: Image<'_>,
    tables: Tables<'_>,
    token: u32,
) -> CliResult<(u32, usize)> {
    let command = emu
        .windows_child
        .as_ref()
        .map_or(emu.cfg.arguments.as_str(), |child| {
            child.command_line.as_str()
        });
    if command.encode_utf16().count() >= crt_arguments::MAX_COMMAND_LINE_UNITS
        || emu.cfg.exe_name.len() > crt_arguments::MAX_COMMAND_LINE_UNITS
    {
        return Err("managed command line too long");
    }
    let arguments: Vec<Vec<u8>> = crt_arguments::parse_arguments(command)
        .into_iter()
        .skip(usize::from(emu.windows_child.is_some()))
        .map(|arg| arg.into_iter().flat_map(u16::to_le_bytes).collect())
        .collect();
    let location: Vec<_> = modules::main_module_path(emu)
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    // Keep the native counter intact. An explicit instruction allowance also
    // limits total IL across the entry, nested calls and type initializers.
    let step_limit = emu.cfg.max_instructions.map_or(DEFAULT_STEPS, |limit| {
        limit.saturating_sub(emu.instruction_count).min(MAX_STEPS) as usize
    });
    // Text values can outlive a call frame. Give each generated string one stable
    // slot for this invocation, shared by all methods and type initializers.
    let strings = Vec::from_iter((0..MAX_GENERATED_STRINGS).map(|_| OnceCell::new()));
    let bytes = Vec::from_iter((0..assembly::MAX_IMAGES).map(|_| OnceCell::new()));
    let images = Vec::from_iter((0..assembly::MAX_IMAGES).map(|_| OnceCell::new()));
    let main = assembly::Module::new(None, image, tables, &location);
    let mut vm = Runtime::new(
        emu,
        main,
        assembly::Binding::new(&bytes, &images),
        &arguments,
        &strings,
        step_limit,
    );
    let entry = vm.module.tables.method(token)?;
    if entry.name == ".cctor" {
        return Err("invalid entry point");
    }
    vm.initialize(0, 0)?;
    vm.initialize(entry.owner, 0)?;
    let emu = &*vm.emu;
    log_api!(
        emu,
        "managed entry method={} steps={} static_fields={} assembly_resolvers={}",
        entry.name,
        vm.steps,
        vm.module.fields.len(),
        vm.resolvers.len()
    );
    let result = vm.execute(token, 0, None);
    if vm.arrays.comparisons != 0 {
        let emu = &*vm.emu;
        log_api!(
            emu,
            "Enumerable.SequenceEqual<byte> calls={} equal={} stream_bytes={} steps={}",
            vm.arrays.comparisons,
            vm.arrays.matches,
            vm.io.bytes_read(),
            vm.steps
        );
    }
    let code = match result? {
        Some(value) => value.integer()?,
        None => 0,
    };
    // Delegate invocation uses a snapshot. Handlers added during shutdown are
    // not part of this notification, and each call shares the entry budget.
    for handle in mem::take(&mut vm.exit_handlers) {
        let token = handle.token;
        let emu = &*vm.emu;
        log_api!(emu, "ProcessExit method={token:#010x} steps={}", vm.steps);
        let mut args = vec![Value::Domain, Value::EventArgs];
        vm.with_module(handle.module, |vm| vm.execute(token, 0, Some(&mut args)))?;
    }
    if vm.expired() {
        return Err("IL time limit");
    }
    Ok((code as u32, vm.steps))
}

impl<'emu, 'a> Runtime<'emu, 'a> {
    fn new(
        emu: &'emu mut Emu,
        module: assembly::Module<'a>,
        binding: assembly::Binding<'a>,
        arguments: &'a [Vec<u8>],
        strings: &'a [OnceCell<Vec<u8>>],
        step_limit: usize,
    ) -> Self {
        Self {
            arrays: ByteArrays::default(),
            byte_refs: Vec::new(),
            objects: Vec::new(),
            guids: Vec::new(),
            lists: Vec::new(),
            locks: Vec::new(),
            sequences: Vec::new(),
            callbacks: Vec::new(),
            int_maps: Vec::new(),
            decoded_ops: 0,
            other_calls: 0,
            step_limit,
            arguments,
            temp_path: None,
            strings: strings.iter(),
            exit_handlers: Vec::new(),
            instances: Vec::new(),
            io: io::ManagedIo::default(),
            emu,
            start_infos: Vec::new(),
            stopwatches: Vec::new(),
            dictionaries: Vec::new(),
            resolvers: Vec::new(),
            string_arrays: Vec::new(),
            text: text::TextState::default(),
            module,
            binding,
            reflection: reflection::Reflection::default(),
            steps: 0,
        }
    }
}

impl<'a> Runtime<'_, 'a> {
    fn initialize(&mut self, owner: usize, depth: usize) -> CliResult<()> {
        // Mark before evaluating the body. A .cctor can access its own fields.
        if self.module.initialized.insert(owner)
            && let Some(token) = self.module.tables.initializer(owner)
        {
            if self.module.tables.method(token)?.signature != [0, 0, ELEMENT_TYPE_VOID] {
                return Err("invalid initializer signature");
            }
            self.execute(token, depth + 1, Some(&mut Stack::new()))?;
        }
        Ok(())
    }

    // No instruction in this interpreter writes IL bytes. The cache belongs
    // to this invocation and is discarded before execution returns to native code.
    fn method_code(
        &mut self,
        token: u32,
        rva: u32,
        name: &str,
        offset: &mut usize,
    ) -> CliResult<Rc<DecodedMethod>> {
        if let Some(method) = self.module.decoded.get(&token) {
            return Ok(Rc::clone(method));
        }
        if self.module.decoded.len() >= MAX_METHODS {
            return Err("managed method cache limit");
        }
        let body = method_body(self.emu, self.module.image, rva)?;
        let emu = &*self.emu;
        log_api!(
            emu,
            "method={name} token={token:#010x} rva={rva:#x} IL bytes={}",
            body.code.len()
        );
        let mut ops = Vec::new();
        let mut cursor = 0;
        while cursor < body.code.len() {
            if self.decoded_ops >= MAX_DECODED_OPS {
                return Err("managed decode limit");
            }
            *offset = cursor;
            ops.push((*offset, decode(&body.code, &mut cursor)?));
            self.decoded_ops += 1;
        }
        if let Some(region) = &body.regions {
            region.validate(&self.module.tables, |at| {
                at == body.code.len() || ops.binary_search_by_key(&at, |(pos, _)| *pos).is_ok()
            })?;
        }
        *offset = 0;
        let method = Rc::new(DecodedMethod { body, ops });
        self.module.decoded.insert(token, Rc::clone(&method));
        Ok(method)
    }

    fn execute(
        &mut self,
        token: u32,
        depth: usize,
        caller: Option<&mut Stack<'a>>,
    ) -> CliResult<Option<Value<'a>>> {
        if depth >= MAX_DEPTH {
            return Err("IL call depth limit");
        }
        let tables = &self.module.tables;
        let (target, generic) = if is_spec(token) {
            let (target, ty) = tables
                .local_spec(token)?
                .ok_or("missing generic definition")?;
            let kind = Kind::spec(ty, tables)?;
            if !matches!(kind.initial(), Some(Value::Null)) {
                return Err("expected reference type argument");
            }
            (target, Some(kind))
        } else {
            (token, None)
        };
        let method = tables.method_definition(target, generic.is_some())?;
        let mut frame = CallFrame::parse(tables, &method, caller, self.module.id, generic)?;
        self.initialize(method.owner, depth)?;
        let mut offset = 0;
        let mark = self.arrays.mark();
        let ref_mark = self.byte_refs.len();
        let result = self
            .method_code(token, method.rva, method.name, &mut offset)
            .and_then(|code| {
                self.observe_entry(token);
                self.evaluate(&code, &mut frame, depth, &mut offset)
            });
        self.byte_refs.truncate(ref_mark);
        // A byte array can escape through the result or a caller-owned ref slot.
        if !matches!(result, Ok(Some(Value::Bytes(id))) if id >= mark)
            && !self
                .byte_refs
                .iter()
                .any(|v| matches!(v, Value::Bytes(id) if *id >= mark))
        {
            self.arrays.release(mark);
        }
        result.inspect_err(|reason| {
            let emu = &*self.emu;
            log_api!(
                emu,
                "method={} IL_{offset:04x} steps={}: {reason}",
                method.name,
                self.steps
            );
        })
    }

    fn expired(&self) -> bool {
        self.emu
            .cfg
            .timeout_secs
            .is_some_and(|s| self.emu.now.elapsed().as_secs_f64() >= s)
    }

    fn evaluate(
        &mut self,
        code: &DecodedMethod,
        frame: &mut CallFrame<'a>,
        depth: usize,
        offset: &mut usize,
    ) -> CliResult<Option<Value<'a>>> {
        let DecodedMethod { body, ops } = code;
        let mut locals = Locals::parse(body, &self.module.tables)?;
        let instruction = |at: usize| {
            ops.binary_search_by_key(&at, |(pos, _)| *pos)
                .map_err(|_| "branch target is not an instruction")
        };
        let mut pending = Vec::new();
        let mut stack = Stack::new();
        let mut index = 0;
        loop {
            let &(pc, ref op) = ops.get(index).ok_or("missing ret")?;
            *offset = pc;
            if self.steps >= self.step_limit {
                return Err("IL instruction limit");
            }
            if self.steps.is_multiple_of(1024) && self.expired() {
                return Err("IL time limit");
            }
            self.steps += 1;
            // A nested guest returns its consumed budget via instruction_count.
            // Charge its managed work as well, even when execution fails.
            if self.emu.windows_child.is_some() {
                self.emu.instruction_count = self.emu.instruction_count.saturating_add(1);
            }
            self.emu.account_guest_instructions(1);
            index += 1;
            match op {
                Op::Nop => {}
                Op::Unsupported => return Err("unsupported IL instruction"),
                Op::Load(slot) => stack.push(locals.read(*slot, &self.byte_refs)?),
                Op::LocalAddress(slot) => stack.push(locals.address(*slot, &mut self.byte_refs)?),
                Op::StoreObject => {
                    let value = pop(&mut stack)?;
                    let index = pop(&mut stack)?.integer()? as usize;
                    let Value::Objects(id) = pop(&mut stack)? else {
                        return Err("expected object array");
                    };
                    if !matches!(
                        value,
                        Value::Arguments | Value::Null | Value::BoxedInt(_) | Value::Text(_)
                    ) {
                        return Err("unsupported reflection argument");
                    }
                    *self
                        .objects
                        .get_mut(id)
                        .and_then(|arr| arr.get_mut(index))
                        .ok_or("invalid object array index")? = value;
                }
                Op::StoreRef => {
                    let value = pop(&mut stack)?;
                    let Value::ByteAddress(id) = pop(&mut stack)? else {
                        return Err("expected array reference");
                    };
                    Locals::store_ref(&mut self.byte_refs, id, value)?;
                }
                Op::Constrained { ty, method } => {
                    self.guid_to_string(*ty, *method, &locals, &mut stack)?;
                }
                Op::Store(slot) => locals.write(*slot, pop(&mut stack)?, &mut self.byte_refs)?,
                Op::StoreArgument(i) => frame.store_argument(*i, pop(&mut stack)?)?,
                Op::StoreChar => {
                    let value = pop(&mut stack)?.integer()? as u16;
                    let index = pop(&mut stack)?.integer()? as usize;
                    let Value::Chars(id) = pop(&mut stack)? else {
                        return Err("expected character array");
                    };
                    *self
                        .text
                        .chars
                        .get_mut(id)
                        .and_then(|a| a.get_mut(index))
                        .ok_or("invalid character array index")? = value;
                }
                Op::Argument(i) => stack.push(frame.argument(*i)?),
                Op::Length => {
                    let n = match pop(&mut stack)? {
                        Value::Chars(id) => self
                            .text
                            .chars
                            .get(id)
                            .ok_or("invalid character array")?
                            .len(),
                        Value::Guids(id) => self.guids.get(id).ok_or("invalid Guid array")?.len(),
                        Value::Arguments => self.arguments.len(),
                        Value::Strings(id) => self
                            .string_arrays
                            .get(id)
                            .ok_or("invalid string array")?
                            .len(),
                        Value::Parameters(count) | Value::Assemblies(count) => count,
                        Value::Objects(id) => {
                            self.objects.get(id).ok_or("invalid object array")?.len()
                        }
                        Value::Bytes(id) => self.arrays.bytes(id)?.len(),
                        _ => return Err("expected managed array"),
                    };
                    stack.push(Value::Int(n as i32));
                }
                Op::Element | Op::Byte => {
                    let i = pop(&mut stack)?.integer()? as usize;
                    let value = match (op, pop(&mut stack)?) {
                        (Op::Element, Value::Assemblies(count)) if i < count => {
                            if i == 0 {
                                Value::Assembly
                            } else {
                                Value::Loaded(i - 1)
                            }
                        }
                        (Op::Element, Value::Strings(id)) => Value::Text(
                            self.string_arrays
                                .get(id)
                                .and_then(|a| a.get(i))
                                .ok_or("invalid string index")?,
                        ),
                        (Op::Element, Value::Objects(id)) => *self
                            .objects
                            .get(id)
                            .and_then(|arr| arr.get(i))
                            .ok_or("invalid object array index")?,
                        (Op::Element, Value::Arguments) => {
                            Value::Text(self.arguments.get(i).ok_or("invalid argument index")?)
                        }
                        (Op::Byte, Value::Bytes(id)) => Value::Int(i32::from(
                            *self.arrays.bytes(id)?.get(i).ok_or("invalid byte index")?,
                        )),
                        _ => return Err("incompatible array type"),
                    };
                    stack.push(value);
                }
                Op::Convert(kind) => {
                    let v = pop(&mut stack)?;
                    stack.push(match (kind, v) {
                        (&CONV_U1, Value::Int(n)) => Value::Int(n & u8::MAX as i32),
                        (&CONV_U2, Value::Int(n)) => Value::Int(n as u16 as i32),
                        (&CONV_U | &CONV_I, Value::Int(_) | Value::Pointer(_, _) | Value::Null) => {
                            v
                        }
                        _ => return Err("unsupported IL conversion"),
                    });
                }
                Op::Indirect(kind) => {
                    self.arrays
                        .indirect(*kind, &mut stack, self.emu.cfg.arch.is_64bits())?;
                }
                Op::Switch(targets) => {
                    let selector = pop(&mut stack)?.integer()? as usize;
                    if let Some(&target) = targets.get(selector) {
                        if let Some(region) = &body.regions {
                            region.check_transfer(pc, target, stack.is_empty())?;
                        }
                        index = instruction(target)?;
                        continue;
                    }
                }
                Op::ConvertInt | Op::ConvertLong => {
                    let n = match pop(&mut stack)? {
                        Value::Long(n) => n,
                        Value::Int(n) => i64::from(n),
                        _ => return Err("expected numeric value"),
                    };
                    stack.push(if matches!(op, Op::ConvertInt) {
                        Value::Int(n as i32)
                    } else {
                        Value::Long(n)
                    });
                }
                Op::Leave(target) => {
                    instruction(*target)?;
                    if let Some(region) = &body.regions {
                        region.leave(pc, *target, &mut pending)?;
                    } else {
                        pending.push(*target);
                    }
                    stack.clear();
                    index = instruction(pending.pop().ok_or("missing leave target")?)?;
                    continue;
                }
                Op::EndFinally => {
                    if !stack.is_empty() || !body.regions.as_ref().is_some_and(|r| r.in_handler(pc))
                    {
                        return Err("invalid endfinally");
                    }
                    index = instruction(pending.pop().ok_or("missing finally continuation")?)?;
                    continue;
                }
                Op::Null => stack.push(Value::Null),
                Op::Constant(n) => stack.push(Value::Int(*n)),
                Op::Duplicate => stack.push(*stack.last().ok_or("evaluation stack underflow")?),
                Op::Pop => {
                    pop(&mut stack)?;
                }
                Op::InitObject(token) => {
                    self.module.tables.nullable_u32(*token)?;
                    let Value::LocalAddress(slot) = pop(&mut stack)? else {
                        return Err("expected local address");
                    };
                    locals.store(slot, Value::NullableUInt(None))?;
                }
                Op::Function(token) => {
                    self.module.tables.definition(*token)?;
                    stack.push(Value::Function(*token));
                }
                Op::Token(UNBOX_ANY, token)
                    if self.module.tables.type_spec(*token) == Ok(&[ELEMENT_TYPE_MVAR, 0][..]) =>
                {
                    let value = pop(&mut stack)?;
                    stack.push(
                        frame
                            .generic
                            .ok_or("unbound type argument")?
                            .assign(value)?,
                    );
                }
                Op::Token(opcode, token) => {
                    self.operand(*opcode, *token, &mut stack, &mut locals, depth)?
                }
                Op::Binary(operation) => {
                    let right = pop(&mut stack)?;
                    let left = pop(&mut stack)?;
                    stack.push(left.binary(*operation, right)?);
                }
                Op::Branch { condition, target } => {
                    let taken = match condition {
                        Branch::Always => true,
                        Branch::If(value) => pop(&mut stack)?.truth()? == *value,
                        Branch::Less
                        | Branch::LessEqual
                        | Branch::Greater
                        | Branch::GreaterEqual
                        | Branch::Equal
                        | Branch::NotEqual => {
                            let b = pop(&mut stack)?;
                            let order = pop(&mut stack)?.compare(b)?;
                            match condition {
                                Branch::GreaterEqual => order.is_ge(),
                                Branch::Greater => order.is_gt(),
                                Branch::Less => order.is_lt(),
                                Branch::LessEqual => order.is_le(),
                                Branch::Equal => order.is_eq(),
                                _ => order.is_ne(),
                            }
                        }
                    };
                    if taken {
                        if let Some(region) = &body.regions {
                            region.check_transfer(pc, *target, stack.is_empty())?;
                        }
                        index = instruction(*target)?;
                        continue;
                    }
                }
                Op::Return => {
                    if let Some(region) = &body.regions {
                        region.check_return(pc)?;
                    }
                    return frame.finish(&stack);
                }
            }
            if let Some(region) = &body.regions {
                let next = ops.get(index).ok_or("missing ret")?.0;
                region.check_transfer(pc, next, stack.is_empty())?;
            }
            if stack.len() > body.max_stack {
                return Err("evaluation stack overflow");
            }
        }
    }

    fn operand(
        &mut self,
        opcode: u8,
        token: u32,
        stack: &mut Stack<'a>,
        locals: &mut Locals<'a>,
        depth: usize,
    ) -> CliResult<()> {
        if matches!(opcode, NEWARR | CALL)
            && let Some(operation) = self.arrays.cached(self.module.id, token)
        {
            let expected = if matches!(operation, Operation::Create) {
                NEWARR
            } else {
                CALL
            };
            if opcode != expected {
                return Err("invalid array token opcode");
            }
            return self.arrays.execute(operation, stack);
        }
        match opcode {
            LDELEMA => {
                self.module
                    .tables
                    .require_type_ref(token, "System", "Byte")?;
                let index = pop(stack)?.integer()? as usize;
                let Value::Bytes(id) = pop(stack)? else {
                    return Err("expected byte array");
                };
                self.arrays.range_mut(id, index, 1)?;
                stack.push(Value::Pointer(id, index));
            }
            ISINST | CASTCLASS
                if let Ok(signature) = self.module.tables.type_spec(token)
                    && signature.first() == Some(&ELEMENT_TYPE_GENERICINST) =>
            {
                let kind = Kind::spec(signature, &self.module.tables)?;
                let value = pop(stack)?;
                let cast = kind.assign(value);
                stack.push(if opcode == ISINST {
                    cast.unwrap_or(Value::Null)
                } else {
                    cast?
                });
            }
            BOX | ISINST | UNBOX_ANY => {
                self.module
                    .tables
                    .require_type_ref(token, "System", "Int32")?;
                let value = pop(stack)?;
                stack.push(match (opcode, value) {
                    (BOX, Value::Int(n)) => Value::BoxedInt(n),
                    (UNBOX_ANY, Value::BoxedInt(n)) => Value::Int(n),
                    (ISINST, Value::BoxedInt(_)) => value,
                    (ISINST, _) => Value::Null,
                    _ => return Err("invalid boxed integer"),
                });
            }
            CASTCLASS
                if self
                    .module
                    .tables
                    .require_type_ref(token, "System.Reflection", "Assembly")
                    .is_ok() =>
            {
                if !matches!(
                    stack.last(),
                    Some(Value::Null | Value::Loaded(_) | Value::Assembly)
                ) {
                    return Err("invalid assembly cast");
                }
            }
            CASTCLASS => {
                self.module.tables.require_byte_array(token)?;
                if !matches!(stack.last(), Some(Value::Null | Value::Bytes(_))) {
                    return Err("invalid byte array cast");
                }
            }
            LDTOKEN if self.module.tables.is_type_definition(token) => {
                stack.push(Value::TypeHandle(TypeIdentity::Definition(
                    self.module.handle(token),
                )));
            }
            LDTOKEN
                if self
                    .module
                    .tables
                    .require_type_ref(token, "System", "Object")
                    .is_ok() =>
            {
                stack.push(Value::TypeHandle(TypeIdentity::SystemObject));
            }
            LDTOKEN => {
                self.module.tables.field(token)?;
                stack.push(Value::FieldHandle(token));
            }
            LDSTR => stack.push(Value::Text(self.module.tables.string(token)?)),
            NEWARR
                if self
                    .module
                    .tables
                    .require_type_ref(token, "System", "Char")
                    .is_ok() =>
            {
                let n = pop(stack)?.integer()? as usize;
                self.arrays
                    .charge(n.checked_mul(2).ok_or("character array size overflow")?)?;
                if self.text.chars.len() >= MAX_GENERATED_STRINGS {
                    return Err("character array limit");
                }
                stack.push(Value::Chars(self.text.chars.len()));
                self.text.chars.push(vec![0; n]);
            }
            NEWARR
                if self
                    .module
                    .tables
                    .require_type_ref(token, "System", "Object")
                    .is_ok() =>
            {
                let n = pop(stack)?.integer()? as usize;
                const MAX_OBJECTS: usize = 256;
                if n > MAX_OBJECTS || self.objects.len() >= MAX_OBJECTS {
                    return Err("object array limit");
                }
                stack.push(Value::Objects(self.objects.len()));
                self.objects.push(vec![Value::Null; n]);
            }
            NEWARR
                if self
                    .module
                    .tables
                    .require_type_ref(token, "System", "Guid")
                    .is_ok() =>
            {
                let length = pop(stack)?.integer()? as usize;
                if self.guids.len() >= MAX_GUID_ARRAYS {
                    return Err("managed Guid array limit");
                }
                self.arrays
                    .charge(length.checked_mul(16).ok_or("invalid Guid array length")?)?;
                stack.push(Value::Guids(self.guids.len()));
                self.guids.push(vec![[0; 16]; length]);
            }
            NEWARR => {
                self.module
                    .tables
                    .require_type_ref(token, "System", "Byte")?;
                return self
                    .arrays
                    .bind(self.module.id, token, Operation::Create, stack);
            }
            CALL | CALLVIRT
                if is_spec(token) && self.module.tables.local_spec(token)?.is_some() =>
            {
                if let Some(result) = self.execute(token, depth + 1, Some(stack))? {
                    stack.push(result)
                }
            }
            CALL if is_spec(token) => {
                let (member, arguments) = self.module.tables.method_spec(token)?;
                if (member.namespace, member.class) == ("System.Linq", "Enumerable") {
                    if member.name == "Select"
                        && arguments == [INSTANTIATION, 2, ELEMENT_TYPE_STRING, ELEMENT_TYPE_STRING]
                    {
                        return self.select(member, arguments, stack);
                    }
                    if matches!(
                        member.name,
                        "Where" | "Select" | "ToArray" | "FirstOrDefault"
                    ) {
                        return self.enumerable(member, arguments, stack, depth);
                    }
                }
                let op = Operation::byte_sequence(&self.module.tables, member, arguments)
                    .inspect_err(|_| {
                        let emu = &*self.emu;
                        log_api!(emu, "unsupported MethodSpec token={token:#010x}");
                    })?;
                return self.arrays.bind(self.module.id, token, op, stack);
            }
            CALL | CALLVIRT if !is_member(token) => {
                if let Some(import) = self.module.tables.import(token)? {
                    self.charge_call()?;
                    self.initialize(import.owner, depth)?;
                    return self.console_import(import, stack);
                }
                if self.module.tables.definition(token)?.name == ".cctor" {
                    return Err("explicit initializer calls are unsupported");
                }
                if let Some(value) = self.execute(token, depth + 1, Some(stack))? {
                    stack.push(value);
                }
            }
            NEWOBJ if !is_member(token) => return self.construct(token, depth, stack),
            CALL | NEWOBJ | CALLVIRT => {
                let member = match self.module.tables.member(token) {
                    Ok(member) => member,
                    Err("unsupported assembly reference") => {
                        return self.library_call(opcode, token, stack, depth);
                    }
                    Err(reason) => return Err(reason),
                };
                if opcode == CALLVIRT
                    && (member.namespace, member.class) == ("System.IO", "Stream")
                    && let [INSTANCE, count, ..] = member.signature
                    && let Some(index) = stack.len().checked_sub(*count as usize + 1)
                    && let Value::Instance(instance) = stack[index]
                    && let Some(stream) = self
                        .instances
                        .get(instance.id)
                        .and_then(|object| object.inflater)
                {
                    stack[index] = Value::Deflate(stream);
                }
                if opcode == CALL
                    && member.parameters.is_empty()
                    && (member.namespace, member.class, member.name) == ("System", "String", "Join")
                {
                    return self.join(member.signature, depth, stack);
                }
                if opcode == CALL
                    && member.parameters.is_empty()
                    && (member.namespace, member.class, member.name) == ("System", "Array", "Copy")
                {
                    let op = Operation::copy(&self.module.tables, member)?;
                    return self.arrays.bind(self.module.id, token, op, stack);
                }
                if self.collection_call(opcode, &member, stack, locals, depth)? {
                    return Ok(());
                }
                if !self.assembly_call(opcode, &member, stack, locals, depth)?
                    && !self.reflection_call(opcode, &member, stack, locals)?
                    && !self.text_call(opcode, &member, stack)?
                {
                    self.framework(opcode, member, stack)?;
                }
            }
            LDFLD | STFLD => return self.instance_field(token, opcode == STFLD, stack),
            LDSFLD if is_member(token) => {
                let member = self.module.tables.member(token)?;
                if self.reflection_call(opcode, &member, stack, locals)? {
                    return Ok(());
                }
                if (member.namespace, member.class, member.name) != ("System", "String", "Empty")
                    || member.signature != [FIELD_SIGNATURE, ELEMENT_TYPE_STRING]
                {
                    return Err("unsupported external field");
                }
                stack.push(Value::Text(&[]));
            }
            LDSFLD | STSFLD | LDSFLDA => {
                let field = self.module.tables.field(token)?;
                self.initialize(field.owner, depth)?;
                let default = match field.signature {
                    [
                        FIELD_SIGNATURE,
                        ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 | ELEMENT_TYPE_BOOLEAN,
                    ] => Value::Int(0),
                    [FIELD_SIGNATURE, ELEMENT_TYPE_VALUETYPE, ty @ ..]
                        if self
                            .module
                            .tables
                            .require_class(ty, "System", "Guid")
                            .is_ok() =>
                    {
                        Value::Guid([0; 16])
                    }
                    [FIELD_SIGNATURE, ELEMENT_TYPE_VALUETYPE, ty @ ..] => {
                        self.module.tables.require_class(ty, "System", "DateTime")?;
                        Value::DateTime(0)
                    }
                    [FIELD_SIGNATURE, ELEMENT_TYPE_STRING | ELEMENT_TYPE_OBJECT]
                    | [
                        FIELD_SIGNATURE,
                        ELEMENT_TYPE_CLASS | ELEMENT_TYPE_GENERICINST | ELEMENT_TYPE_SZARRAY,
                        _,
                        ..,
                    ] => Value::Null,
                    _ => return Err("unsupported static field type"),
                };
                let slot = self.module.fields.entry(token).or_insert(default);
                if opcode == STSFLD {
                    let value = pop(stack)?;
                    if let Value::Bytes(id) = value {
                        if field.signature
                            != [FIELD_SIGNATURE, ELEMENT_TYPE_SZARRAY, ELEMENT_TYPE_U1]
                        {
                            return Err("invalid static byte array field");
                        }
                        self.arrays.retain(id)?;
                        *slot = value;
                        return Ok(());
                    }
                    if let Value::Instance(instance) = value {
                        let [FIELD_SIGNATURE, ELEMENT_TYPE_CLASS, ty @ ..] = field.signature else {
                            return Err("expected instance field type");
                        };
                        let (coded, tail) = compressed(ty)?;
                        if instance.assembly != self.module.id
                            || !tail.is_empty()
                            || coded != (instance.owner + 1) << 2
                        {
                            return Err("incorrect managed instance type");
                        }
                        *slot = value;
                        return Ok(());
                    }
                    if let Value::Selector(_) = value {
                        let [
                            FIELD_SIGNATURE,
                            ELEMENT_TYPE_GENERICINST,
                            ELEMENT_TYPE_CLASS,
                            ty @ ..,
                        ] = field.signature
                        else {
                            return Err("expected delegate field type");
                        };
                        delegates::check_selector(&self.module.tables, ty)?;
                        *slot = value;
                        return Ok(());
                    }
                    if let Value::Stopwatch(_) = value {
                        let [FIELD_SIGNATURE, ELEMENT_TYPE_CLASS, ty @ ..] = field.signature else {
                            return Err("expected stopwatch field");
                        };
                        self.module
                            .tables
                            .require_class(ty, "System.Diagnostics", "Stopwatch")?;
                        *slot = value;
                        return Ok(());
                    }
                    match (default, value) {
                        (Value::Int(_), Value::Int(_))
                        | (Value::DateTime(_), Value::DateTime(_))
                        | (Value::Guid(_), Value::Guid(_))
                        | (
                            Value::Null,
                            Value::Null
                            | Value::Object(_)
                            | Value::List(_)
                            | Value::CallbackMap(_)
                            | Value::ReaderWriterLock(_)
                            | Value::Delegate(_)
                            | Value::ResourceSet(_)
                            | Value::Regex(_)
                            | Value::GuidMap(_)
                            | Value::Assembly
                            | Value::Loaded(_)
                            | Value::Text(_)
                            | Value::Dictionary(_)
                            | Value::HybridDictionary(_)
                            | Value::StringDictionary(_)
                            | Value::Domain
                            | Value::Resolver(_),
                        ) => *slot = value,
                        _ => return Err("incompatible static field value"),
                    }
                } else if opcode == LDSFLDA {
                    if field.signature != [FIELD_SIGNATURE, ELEMENT_TYPE_I4] {
                        return Err("expected static Int32");
                    }
                    stack.push(Value::Address(token));
                } else {
                    stack.push(*slot);
                }
            }
            _ => return Err("unsupported token instruction"),
        }
        Ok(())
    }

    // The guest console supplies standard handles but owns no top-level HWND.
    // These imports use managed stack values only, with no native or host dispatch.
    fn console_import(&mut self, import: Import<'a>, stack: &mut Stack<'a>) -> CliResult<()> {
        match (import.name, import.signature) {
            ("GetConsoleWindow", [0, 0, NATIVE_INT])
                if import.library.eq_ignore_ascii_case("kernel32.dll") =>
            {
                stack.push(Value::NullWindow);
            }
            ("ShowWindow", [0, 2, ELEMENT_TYPE_BOOLEAN, NATIVE_INT, ELEMENT_TYPE_I4])
                if import.library.eq_ignore_ascii_case("user32.dll") =>
            {
                let _command = pop(stack)?.integer()?;
                if !matches!(pop(stack)?, Value::NullWindow) {
                    return Err("unsupported window handle");
                }
                self.emu.set_last_error(ERROR_INVALID_WINDOW_HANDLE);
                stack.push(Value::Int(0));
            }
            _ => return Err("unsupported managed import"),
        }
        let emu = &*self.emu;
        log_api!(
            emu,
            "managed import={}!{} no console window",
            import.library,
            import.name
        );
        Ok(())
    }

    fn charge_call(&mut self) -> CliResult<()> {
        if self.other_calls >= MAX_OTHER_CALLS {
            return Err("managed framework call limit");
        }
        self.other_calls += 1;
        Ok(())
    }

    fn store_text(&mut self, text: Vec<u8>) -> CliResult<&'a [u8]> {
        if text.len() > MAX_STRING_UNITS * 2 {
            return Err("managed string length limit");
        }
        let slot = self.strings.next().ok_or("managed string count limit")?;
        Ok(slot.get_or_init(|| text))
    }

    fn guid_to_string(
        &mut self,
        ty: u32,
        method: u32,
        locals: &Locals<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        self.charge_call()?;
        self.module.tables.require_type_ref(ty, "System", "Guid")?;
        let Member {
            namespace: "System",
            class: "Object",
            name: "ToString",
            signature: [INSTANCE, 0, ELEMENT_TYPE_STRING],
            parameters: [],
        } = self.module.tables.member(method)?
        else {
            return Err("unsupported constrained method");
        };
        let Value::LocalAddress(slot) = pop(stack)? else {
            return Err("expected Guid address");
        };
        let Value::Guid(bytes) = locals.load(slot)? else {
            return Err("expected Guid local");
        };
        // The default D format uses the numeric values of the first three fields.
        let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = bytes;
        let head = u32::from_le_bytes([a, b, c, d]);
        let mid = u16::from_le_bytes([e, f]);
        let version = u16::from_le_bytes([g, h]);
        let text = format!(
            "{head:08x}-{mid:04x}-{version:04x}-{i:02x}{j:02x}-{k:02x}{l:02x}{m:02x}{n:02x}{o:02x}{p:02x}"
        );
        let bytes = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        stack.push(Value::Text(self.store_text(bytes)?));
        let emu = &*self.emu;
        log_api!(emu, "Guid.ToString format=D");
        Ok(())
    }

    fn console_write(
        &mut self,
        line: bool,
        signature: &[u8],
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        const MAX_CONSOLE_BYTES: usize = 8 * 1024 * 1024;
        let mut text = match signature {
            [0, 0, ELEMENT_TYPE_VOID] if line => String::new(),
            [0, 1, ELEMENT_TYPE_VOID, ELEMENT_TYPE_STRING] => match pop(stack)? {
                Value::Text(bytes) => io::utf16(bytes)?,
                Value::Null => String::new(),
                _ => return Err("expected console text"),
            },
            [0, 1, ELEMENT_TYPE_VOID, ELEMENT_TYPE_I4] => pop(stack)?.integer()?.to_string(),
            [0, 1, ELEMENT_TYPE_VOID, ELEMENT_TYPE_BOOLEAN] => if pop(stack)?.integer()? == 0 {
                "False"
            } else {
                "True"
            }
            .to_owned(),
            _ => return Err("unsupported Console.Write overload"),
        };
        if line {
            text.push_str("\r\n");
        }
        let output = handles::standard_console(self.emu, STD_OUTPUT_HANDLE)
            .ok_or("missing standard output")?;
        if output == 0 {
            return Ok(());
        }
        if self.emu.handle_management.console(output).is_none() {
            return Err("redirected managed output");
        }
        let buffer = &mut self.emu.emulated_stdout;
        if text.len() > MAX_CONSOLE_BYTES.saturating_sub(buffer.len()) {
            return Err("managed console output limit");
        }
        buffer.extend_from_slice(text.as_bytes());
        Ok(())
    }

    fn framework(
        &mut self,
        opcode: u8,
        member: Member<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        // Accept only the modeled framework overloads. Resolving a reference never invokes the host CLR.
        const VOID: u8 = ELEMENT_TYPE_VOID;
        const INT: u8 = ELEMENT_TYPE_I4;
        const STRING: u8 = ELEMENT_TYPE_STRING;
        const CLASS: u8 = ELEMENT_TYPE_CLASS;
        const DICTIONARY: &str = "Dictionary`2";
        if member.namespace == "System.IO.Compression"
            && member.class == "DeflateStream"
            && member.parameters.is_empty()
        {
            return self.io_call(opcode, member, stack);
        }
        if member.parameters.is_empty()
            && matches!(
                (member.namespace, member.class),
                (
                    "System.IO",
                    "File"
                        | "Stream"
                        | "MemoryStream"
                        | "FileStream"
                        | "BinaryReader"
                        | "BufferedStream"
                ) | ("System", "IDisposable")
                    | ("System.Text", "Encoding")
            )
        {
            return self.io_call(opcode, member, stack);
        }
        self.charge_call()?;
        if member.parameters.is_empty()
            && member.namespace == "System.Diagnostics"
            && matches!(member.class, "Process" | "ProcessStartInfo")
        {
            return self.process_call(opcode, member, stack);
        }
        let Member {
            namespace,
            class,
            name,
            signature,
            parameters,
        } = member;
        match (opcode, namespace, class, name, signature, parameters) {
            (
                CALL,
                "System.Windows.Forms",
                "Application",
                "get_ExecutablePath",
                [0, 0, STRING],
                [],
            ) => {
                stack.push(Value::Text(self.module.location));
            }
            (
                NEWOBJ,
                "System.Resources",
                "ResourceManager",
                ".ctor",
                [INSTANCE, 2, VOID, STRING, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                if !matches!(pop(stack)?, Value::Assembly) {
                    return Err("expected resource assembly");
                }
                let name = format!("{}.resources", io::utf16(pop(stack)?.text()?)?);
                let offset = self
                    .module
                    .tables
                    .resource_offset(&name)?
                    .ok_or("missing resource set")?;
                stack.push(Value::ResourceSet(offset));
            }
            (
                CALLVIRT,
                "System.Resources",
                "ResourceManager",
                "GetObject",
                [INSTANCE, 1, ELEMENT_TYPE_OBJECT, STRING],
                [],
            ) => self.resource_object(stack)?,
            (
                CALLVIRT,
                "System",
                "String",
                "Replace",
                [INSTANCE, 2, STRING, STRING, STRING],
                [],
            ) => {
                let new = io::utf16(pop(stack)?.text()?)?;
                let old = io::utf16(pop(stack)?.text()?)?;
                let text = io::utf16(pop(stack)?.text()?)?;
                if old.is_empty()
                    || text.matches(&old).count().saturating_mul(new.len()) > MAX_STRING_UNITS * 4
                {
                    return Err("invalid or excessive replacement");
                }
                let result = text
                    .replace(&old, &new)
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect();
                stack.push(Value::Text(self.store_text(result)?));
            }
            (
                CALL,
                "System.IO",
                "Directory",
                "GetFiles",
                [0, 2, ELEMENT_TYPE_SZARRAY, STRING, STRING, STRING],
                [],
            ) => {
                self.get_files(stack)?;
            }
            (
                CALL,
                "System.IO",
                "Directory",
                "Exists",
                [0, 1, ELEMENT_TYPE_BOOLEAN, STRING],
                [],
            ) => {
                let exists = match pop(stack)? {
                    Value::Null => false,
                    Value::Text(path) => self.io.directory(self.emu, path, false)?.is_some(),
                    _ => return Err("expected directory path"),
                };
                stack.push(Value::Int(i32::from(exists)));
                let emu = &*self.emu;
                log_api!(emu, "Directory.Exists result={exists}");
            }
            (
                CALL,
                "System.IO",
                "Directory",
                "Delete",
                [0, 2, VOID, STRING, ELEMENT_TYPE_BOOLEAN],
                [],
            ) => {
                let recursive = pop(stack)?.integer()? != 0;
                let Value::Text(path) = pop(stack)? else {
                    return Err("expected directory path");
                };
                self.io.delete_directory(self.emu, path, recursive)?;
            }
            (
                CALL,
                "System.IO",
                "Directory",
                "CreateDirectory",
                [0, 1, CLASS, ty @ .., STRING],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "DirectoryInfo")?;
                let Value::Text(path) = pop(stack)? else {
                    return Err("expected directory path");
                };
                let full = self
                    .io
                    .directory(self.emu, path, true)?
                    .ok_or("cannot create managed directory")?;
                let text =
                    self.store_text(full.encode_utf16().flat_map(u16::to_le_bytes).collect())?;
                stack.push(Value::Directory(text));
                let emu = &*self.emu;
                log_api!(emu, "Directory.CreateDirectory units={}", text.len() / 2);
            }
            (
                CALLVIRT,
                "System.IO",
                "FileSystemInfo",
                "get_FullName",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                let Value::Directory(path) = pop(stack)? else {
                    return Err("expected directory information");
                };
                stack.push(Value::Text(path));
            }
            (CALL, "System.IO", "Path", "GetTempPath", [0, 0, STRING], []) => {
                // No supported operation changes the guest environment or working directory.
                let path = if let Some(path) = self.temp_path {
                    path
                } else {
                    let bytes = io::temp_path(self.emu)?;
                    let path = self.store_text(bytes)?;
                    self.temp_path = Some(path);
                    path
                };
                stack.push(Value::Text(path));
            }
            (
                CALL,
                "System.IO",
                "Path",
                "GetFileNameWithoutExtension",
                [0, 1, STRING, STRING],
                [],
            ) => {
                let value = match pop(stack)? {
                    Value::Null => Value::Null,
                    Value::Text(raw) => Value::Text(self.store_text(io::file_stem(raw)?)?),
                    _ => return Err("expected path string"),
                };
                stack.push(value);
                let emu = &*self.emu;
                log_api!(emu, "Path.GetFileNameWithoutExtension");
            }
            (CALLVIRT, "System", "String", "get_Length", [INSTANCE, 0, INT], []) => {
                let text = pop(stack)?.text()?;
                stack.push(Value::Int((text.len() / size_of::<u16>()) as i32));
            }
            (CALLVIRT, "System", "String", "Substring", [INSTANCE, 2, STRING, INT, INT], []) => {
                let byte_offset = |units: i32| {
                    usize::try_from(units)
                        .map(|n| n * size_of::<u16>())
                        .map_err(|_| "negative substring index or length")
                };
                let bytes = byte_offset(pop(stack)?.integer()?)?;
                let start = byte_offset(pop(stack)?.integer()?)?;
                let text = pop(stack)?.text()?;
                let slice = text
                    .get(start..)
                    .and_then(|tail| tail.get(..bytes))
                    .ok_or("substring outside managed string")?;
                stack.push(Value::Text(slice));
            }
            (
                CALLVIRT,
                "System",
                "String",
                op @ ("StartsWith" | "EndsWith"),
                [INSTANCE, 1, ELEMENT_TYPE_BOOLEAN, STRING],
                [],
            ) => {
                let prefix = pop(stack)?.text()?;
                let text = pop(stack)?.text()?;
                // This overload uses the current culture. Limit it to plain ASCII paths.
                let plain = |s: &[u8]| {
                    s.as_chunks::<2>()
                        .0
                        .iter()
                        .all(|&[byte, high]| high == 0 && (byte.is_ascii_graphic() || byte == b' '))
                };
                if !prefix.is_empty() && (!plain(prefix) || !plain(text)) {
                    return Err("unsupported culture-sensitive prefix");
                }
                let found = if op == "StartsWith" {
                    text.starts_with(prefix)
                } else {
                    text.ends_with(prefix)
                };
                stack.push(Value::Int(i32::from(found)));
            }
            (CALL, "System", "String", "Concat", [0, count @ 2..=4, STRING, types @ ..], [])
                if types.len() == *count as usize && types.iter().all(|&ty| ty == STRING) =>
            {
                let mut storage = [&[][..]; 4];
                let parts = &mut storage[..types.len()];
                for part in parts.iter_mut().rev() {
                    *part = match pop(stack)? {
                        Value::Text(raw) => raw,
                        Value::Null => &[],
                        _ => return Err("expected string operand"),
                    };
                }
                stack.push(Value::Text(self.store_text(parts.concat())?));
                let emu = &*self.emu;
                log_api!(emu, "String.Concat count={count}");
            }
            (CALL, "System.IO", "Path", "GetDirectoryName", [0, 1, STRING, STRING], []) => {
                let parent = match pop(stack)? {
                    Value::Null => None,
                    Value::Text(raw) => io::directory_name(raw)?,
                    _ => return Err("expected path string"),
                };
                stack.push(match parent {
                    Some(bytes) => Value::Text(self.store_text(bytes)?),
                    None => Value::Null,
                });
                let emu = &*self.emu;
                log_api!(emu, "Path.GetDirectoryName");
            }
            (
                CALL,
                "System",
                "String",
                "IsNullOrWhiteSpace",
                [0, 1, ELEMENT_TYPE_BOOLEAN, STRING],
                [],
            ) => {
                let blank = match pop(stack)? {
                    Value::Null => true,
                    Value::Text(raw) => raw.as_chunks::<2>().0.iter().all(|pair| {
                        char::from_u32(u32::from(u16::from_le_bytes(*pair)))
                            .is_some_and(char::is_whitespace)
                    }),
                    _ => return Err("expected string"),
                };
                stack.push(Value::Int(i32::from(blank)));
            }
            (CALL, "System.IO", "Path", "Combine", [0, 2, STRING, STRING, STRING], []) => {
                let (Value::Text(right), Value::Text(left)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected two path strings");
                };
                let result = self.store_text(io::combine(left, right)?)?;
                stack.push(Value::Text(result));
                let emu = &*self.emu;
                log_api!(emu, "Path.Combine units={}", result.len() / 2);
            }
            (
                CALL,
                "System",
                "DateTime",
                "get_Now",
                [0, 0, ELEMENT_TYPE_VALUETYPE, ty @ ..],
                [],
            ) => {
                self.module.tables.require_class(ty, "System", "DateTime")?;
                // GetLocalTime in the guest uses UTC. DateTime and FILETIME
                // count 100 ns units from years 1 and 1601 respectively.
                const FILE_TIME_EPOCH_TICKS: u64 = 504_911_232_000_000_000;
                const MAX_TICKS: u64 = 3_155_378_975_999_999_999;
                let ticks = guest_file_time(self.emu)
                    .checked_add(FILE_TIME_EPOCH_TICKS)
                    .filter(|&t| t <= MAX_TICKS)
                    .ok_or("DateTime outside supported range")?;
                stack.push(Value::DateTime(ticks));
                let emu = &*self.emu;
                log_api!(emu, "DateTime.Now ticks={ticks}");
            }
            (
                CALL,
                "System",
                "DateTime",
                "op_LessThan",
                [0, 2, ELEMENT_TYPE_BOOLEAN, ELEMENT_TYPE_VALUETYPE, ty @ ..],
                [],
            ) => {
                let [ELEMENT_TYPE_VALUETYPE, other @ ..] =
                    self.module.tables.class_prefix(ty, "System", "DateTime")?
                else {
                    return Err("invalid DateTime comparison");
                };
                self.module
                    .tables
                    .require_class(other, "System", "DateTime")?;
                let (Value::DateTime(right), Value::DateTime(left)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected two DateTime values");
                };
                stack.push(Value::Int(i32::from(left < right)));
            }
            (CALL, "System", "Guid", "NewGuid", [0, 0, ELEMENT_TYPE_VALUETYPE, ty @ ..], []) => {
                self.module.tables.require_class(ty, "System", "Guid")?;
                // Match CoCreateGuid's guest random stream and Windows field layout.
                let mut bytes = [0; 16];
                for chunk in bytes.as_chunks_mut::<8>().0 {
                    *chunk = self.emu.random_u64().to_le_bytes();
                }
                bytes[7] = (bytes[7] & 0x0f) | 0x40;
                bytes[8] = (bytes[8] & 0x3f) | 0x80;
                stack.push(Value::Guid(bytes));
                let emu = &*self.emu;
                log_api!(emu, "Guid.NewGuid version=4");
            }
            (CALL, "System", "Console", "Write", signature, []) => {
                self.console_write(false, signature, stack)?;
            }
            (CALL, "System", "Console", "WriteLine", signature, []) => {
                self.console_write(true, signature, stack)?;
            }
            (
                CALL,
                "System",
                "Console",
                "get_IsOutputRedirected",
                [0, 0, ELEMENT_TYPE_BOOLEAN],
                [],
            ) => {
                let output = handles::standard_console(self.emu, STD_OUTPUT_HANDLE)
                    .ok_or("missing standard output")?;
                let redirected = self.emu.handle_management.console(output).is_none();
                stack.push(Value::Int(i32::from(redirected)));
            }
            (
                CALL,
                "System",
                "String",
                "op_Equality",
                [0, 2, ELEMENT_TYPE_BOOLEAN, STRING, STRING],
                [],
            ) => {
                let equal = match (pop(stack)?, pop(stack)?) {
                    (Value::Null, Value::Null) => true,
                    (Value::Null, Value::Text(_)) | (Value::Text(_), Value::Null) => false,
                    (Value::Text(a), Value::Text(b)) => a == b,
                    _ => return Err("expected two strings"),
                };
                stack.push(Value::Int(i32::from(equal)));
            }
            (
                NEWOBJ,
                "System",
                "EventHandler",
                ".ctor",
                [INSTANCE, 2, VOID, ELEMENT_TYPE_OBJECT, NATIVE_INT],
                [],
            ) => {
                let (Value::Function(token), Value::Null) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected static event handler");
                };
                let [0, 2, VOID, ELEMENT_TYPE_OBJECT, CLASS, ty @ ..] =
                    self.module.tables.method(token)?.signature
                else {
                    return Err("unsupported event handler signature");
                };
                self.module
                    .tables
                    .require_class(ty, "System", "EventArgs")?;
                stack.push(Value::EventHandler(self.module.handle(token)));
            }
            (
                CALLVIRT,
                "System",
                "AppDomain",
                "add_ProcessExit",
                [INSTANCE, 1, VOID, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System", "EventHandler")?;
                let (Value::EventHandler(handle), Value::Domain) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected domain and process exit handler");
                };
                self.exit_handlers.push(handle);
                let emu = &*self.emu;
                log_api!(emu, "registered ProcessExit method={:#010x}", handle.token);
            }
            (CALL, "System", "IntPtr", "get_Size", [0, 0, INT], []) => {
                stack.push(Value::Int(if self.emu.cfg.arch.is_64bits() {
                    8
                } else {
                    4
                }));
            }
            (
                CALL,
                "System.Runtime.CompilerServices",
                "RuntimeHelpers",
                "InitializeArray",
                [0, 2, VOID, CLASS, types @ ..],
                [],
            ) => {
                let [ELEMENT_TYPE_VALUETYPE, handle @ ..] =
                    self.module.tables.class_prefix(types, "System", "Array")?
                else {
                    return Err("invalid InitializeArray signature");
                };
                self.module
                    .tables
                    .require_class(handle, "System", "RuntimeFieldHandle")?;
                let (Value::FieldHandle(token), Value::Bytes(id)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected array and field handle");
                };
                let (rva, size) = self.module.tables.field_data(token)?;
                let count = self.arrays.bytes(id)?.len();
                if count > size {
                    return Err("field initializer too short");
                }
                self.arrays.charge(count)?;
                let bytes = self.module.image.read(self.emu, rva, count)?;
                self.arrays.range_mut(id, 0, count)?.copy_from_slice(&bytes);
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "GetManifestResourceStream",
                [INSTANCE, 1, CLASS, ty @ .., STRING],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "Stream")?;
                let raw = pop(stack)?.text()?;
                let id = pop(stack)?.assembly_id()?;
                let source = self.module_by_id(id)?;
                let offset = source.tables.resource_offset(&io::utf16(raw)?)?;
                let image = source.image;
                stack.push(match offset {
                    None => Value::Null,
                    Some(offset) => self.io.open_resource(self.emu, image, offset)?,
                });
            }
            (
                CALL,
                "System.Reflection",
                "Assembly",
                "GetEntryAssembly" | "GetExecutingAssembly",
                [0, 0, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                stack.push(if name == "GetEntryAssembly" {
                    Value::Assembly
                } else {
                    self.module.assembly()
                });
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "get_Location",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                let id = pop(stack)?.assembly_id()?;
                stack.push(Value::Text(self.module_by_id(id)?.location));
            }
            (CALL, "System", "Object", ".ctor", [INSTANCE, 0, VOID], []) => {
                self.initialize_instance(pop(stack)?)?;
            }
            (
                NEWOBJ,
                "System",
                "Func`2",
                ".ctor",
                [INSTANCE, 2, VOID, ELEMENT_TYPE_OBJECT, NATIVE_INT],
                [2, STRING, STRING],
            ) => {
                self.bind_selector(stack)?;
            }
            (NEWOBJ, "System", "Object", ".ctor", [INSTANCE, 0, VOID], []) => {
                stack.push(Value::Object(self.other_calls))
            }
            (NEWOBJ, "System.Diagnostics", "Stopwatch", ".ctor", [INSTANCE, 0, VOID], []) => {
                stack.push(Value::Stopwatch(self.stopwatches.len()));
                self.stopwatches.push(Stopwatch::default());
            }
            (CALLVIRT, "System.Diagnostics", "Stopwatch", method, [INSTANCE, 0, result], []) => {
                let Value::Stopwatch(id) = pop(stack)? else {
                    return Err("expected stopwatch");
                };
                let watch = self.stopwatches.get_mut(id).ok_or("invalid stopwatch")?;
                let now = self.emu.guest_elapsed();
                match (method, *result) {
                    ("Start", VOID) => {
                        watch.started.get_or_insert(now);
                    }
                    ("Stop", VOID) => {
                        watch.elapsed = watch.elapsed_at(now);
                        watch.started = None;
                    }
                    ("get_ElapsedMilliseconds", ELEMENT_TYPE_I8) => {
                        stack.push(Value::Long(watch.elapsed_at(now).as_millis() as i64));
                    }
                    ("get_IsRunning", ELEMENT_TYPE_BOOLEAN) => {
                        stack.push(Value::Int(i32::from(watch.started.is_some())));
                    }
                    _ => return Err("unsupported stopwatch method"),
                }
                let emu = &*self.emu;
                log_api!(emu, "Stopwatch.{method} instance={id}");
            }
            (
                NEWOBJ,
                "System.Collections.Generic",
                DICTIONARY,
                ".ctor",
                [INSTANCE, 0, VOID],
                [2, STRING, STRING | ELEMENT_TYPE_BOOLEAN],
            ) => {
                stack.push(Value::Dictionary(self.dictionaries.len()));
                self.dictionaries.push(BTreeMap::new());
            }
            (
                CALLVIRT,
                "System.Collections.Generic",
                DICTIONARY,
                "Add",
                [INSTANCE, 2, VOID, VAR, 0, VAR, 1],
                [2, STRING, STRING],
            ) => {
                let (Value::Text(value), Value::Text(key), Value::Dictionary(id)) =
                    (pop(stack)?, pop(stack)?, pop(stack)?)
                else {
                    return Err("invalid dictionary operands");
                };
                if self
                    .dictionaries
                    .get_mut(id)
                    .ok_or("invalid dictionary")?
                    .insert(key, value)
                    .is_some()
                {
                    return Err("duplicate dictionary key");
                }
            }
            (
                CALL,
                "System.Threading",
                "Interlocked",
                "Exchange",
                [0, 2, INT, BYREF, INT, INT],
                [],
            )
            | (
                CALL,
                "System.Threading",
                "Interlocked",
                "CompareExchange",
                [0, 3, INT, BYREF, INT, INT, INT],
                [],
            ) => {
                let expected = if name == "CompareExchange" {
                    Some(pop(stack)?.integer()?)
                } else {
                    None
                };
                let value = pop(stack)?.integer()?;
                let Value::Address(token) = pop(stack)? else {
                    return Err("expected a static field address");
                };
                let slot = self
                    .module
                    .fields
                    .get_mut(&token)
                    .ok_or("invalid field address")?;
                let previous = slot.integer()?;
                if expected.is_none_or(|n| n == previous) {
                    *slot = Value::Int(value);
                }
                stack.push(Value::Int(previous));
            }
            (CALL, "System", "AppDomain", "get_CurrentDomain", [0, 0, CLASS, ty @ ..], []) => {
                self.module
                    .tables
                    .require_class(ty, "System", "AppDomain")?;
                stack.push(Value::Domain)
            }
            (
                NEWOBJ,
                "System",
                "ResolveEventHandler",
                ".ctor",
                [INSTANCE, 2, VOID, ELEMENT_TYPE_OBJECT, NATIVE_INT],
                [],
            ) => {
                let (Value::Function(token), Value::Null) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected a static assembly resolver");
                };
                let [0, 2, CLASS, ret @ ..] = self.module.tables.method(token)?.signature else {
                    return Err("unsupported resolver signature");
                };
                let [ELEMENT_TYPE_OBJECT, CLASS, args @ ..] =
                    self.module
                        .tables
                        .class_prefix(ret, "System.Reflection", "Assembly")?
                else {
                    return Err("unsupported resolver arguments");
                };
                self.module
                    .tables
                    .require_class(args, "System", "ResolveEventArgs")?;
                stack.push(Value::Resolver(self.module.handle(token)));
            }
            (
                CALLVIRT,
                "System",
                "AppDomain",
                "add_AssemblyResolve",
                [INSTANCE, 1, VOID, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System", "ResolveEventHandler")?;
                let (Value::Resolver(handle), Value::Domain) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected an app domain and a resolver");
                };
                self.resolvers.push(handle);
            }
            _ => {
                let emu = &*self.emu;
                log_api!(
                    emu,
                    "unsupported managed method={namespace}.{class}::{name}"
                );
                return Err("unsupported framework method");
            }
        }
        Ok(())
    }
}
