//! Bounded execution of IL methods (ECMA-335 III).

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;
use std::{mem, slice};

use arrays::{ByteArrays, Operation};

use super::frame::{CallFrame, Locals};
use super::metadata::{Import, Member, Tables, compressed, is_member, is_spec};
use super::{
    Body, CliResult, ELEMENT_TYPE_I4, ELEMENT_TYPE_I8, ELEMENT_TYPE_U4, ELEMENT_TYPE_VOID,
    method_body, take,
};
use crate::emu::Emu;
use crate::winapi::common::{crt_arguments, handles, modules};
use crate::winapi::log_api;
use crate::windows::constants::errors::ERROR_INVALID_WINDOW_HANDLE;
use crate::windows::constants::files::STD_OUTPUT_HANDLE;
use crate::windows::time::guest_file_time;

mod arrays;
mod delegates;
mod io;
mod process;

const LDARG_0: u8 = 0x02;
const LDARG_3: u8 = 0x05;
const BEQ_S: u8 = 0x2e;
const NEWARR: u8 = 0x8d;
const LDELEM_U1: u8 = 0x91;
const LDLOC_0: u8 = 0x06;
const LDLOC_3: u8 = 0x09;
const STLOC_0: u8 = 0x0a;
const STLOC_3: u8 = 0x0d;
const LDLOC_S: u8 = 0x11;
const LDLOCA_S: u8 = 0x12;
const STLOC_S: u8 = 0x13;
const BLE_S: u8 = 0x31;
const BLT_S: u8 = 0x32;
const BLT: u8 = 0x3f;
const CONV_I4: u8 = 0x69;
const CONV_I8: u8 = 0x6a;
const BOX: u8 = 0x8c;
const LDLEN: u8 = 0x8e;
const LDELEM_REF: u8 = 0x9a;
const STELEM_REF: u8 = 0xa2;
const ENDFINALLY: u8 = 0xdc;
const LEAVE: u8 = 0xdd;
const LEAVE_S: u8 = 0xde;
const CEQ: u8 = 0x01;
const CONSTRAINED: u8 = 0x16;
const LDNULL: u8 = 0x14;
const CALL: u8 = 0x28;
const BNE_UN_S: u8 = 0x33;
const CALLVIRT: u8 = 0x6f;
const LDSTR: u8 = 0x72;
const NEWOBJ: u8 = 0x73;
const LDSFLD: u8 = 0x7e;
const LDSFLDA: u8 = 0x7f;
const STSFLD: u8 = 0x80;
const PREFIX: u8 = 0xfe;
const LDFTN: u8 = 0x06;
const MAX_DEPTH: usize = 16;
const ELEMENT_TYPE_BOOLEAN: u8 = 2;
const ELEMENT_TYPE_STRING: u8 = 0x0e;
const ELEMENT_TYPE_VALUETYPE: u8 = 0x11;
const ELEMENT_TYPE_CLASS: u8 = 0x12;
const ELEMENT_TYPE_GENERICINST: u8 = 0x15;
const ELEMENT_TYPE_OBJECT: u8 = 0x1c;
const ELEMENT_TYPE_SZARRAY: u8 = 0x1d;
const FIELD_SIGNATURE: u8 = 0x06;
const NOP: u8 = 0x00;
const LDC_I4_M1: u8 = 0x15;
const LDC_I4_0: u8 = 0x16;
const LDC_I4_8: u8 = 0x1e;
const LDC_I4_S: u8 = 0x1f;
const LDC_I4: u8 = 0x20;
const DUP: u8 = 0x25;
const POP: u8 = 0x26;
const RET: u8 = 0x2a;
const BR_S: u8 = 0x2b;
const BRFALSE_S: u8 = 0x2c;
const BRTRUE_S: u8 = 0x2d;
const BR: u8 = 0x38;
const BRFALSE: u8 = 0x39;
const BRTRUE: u8 = 0x3a;
const ADD: u8 = 0x58;
const SUB: u8 = 0x59;
const MUL: u8 = 0x5a;
const DEFAULT_STEPS: usize = 4096;
const MAX_STEPS: u64 = 16_777_216;
const MAX_OTHER_CALLS: usize = 4096;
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
    LessEqual,
    Less,
}

enum Op {
    Load(usize),
    Store(usize),
    LocalAddress(usize),
    Constrained { ty: u32, method: u32 },
    Argument(usize),
    Length,
    Byte,
    ConvertLong,
    Element,
    ConvertInt,
    Leave(usize),
    EndFinally,
    Unsupported,
    Null,
    Token(u8, u32),
    Function(u32),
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
        LDLOC_S..=STLOC_S => {
            let slot = usize::from(*code.get(*pc).ok_or("missing local index")?);
            *pc += 1;
            return Ok(match opcode {
                LDLOC_S => Op::Load(slot),
                LDLOCA_S => Op::LocalAddress(slot),
                _ => Op::Store(slot),
            });
        }
        LDC_I4_S | BR_S..=BEQ_S | BNE_UN_S | BLE_S | BLT_S | LEAVE_S => {
            let value = *code.get(*pc).ok_or("truncated short operand")?;
            *pc += 1;
            value as i8 as i32
        }
        PREFIX if code.get(*pc) == Some(&CEQ) => {
            *pc += 1;
            return Ok(Op::Binary(CEQ));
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
        PREFIX if code.get(*pc) == Some(&LDFTN) => {
            let token = u32::from_le_bytes(take(code, *pc + 1)?);
            *pc += 1 + size_of::<u32>();
            return Ok(Op::Function(token));
        }
        CALL | CALLVIRT | NEWOBJ | LDSFLD | LDSFLDA | STSFLD | LDSTR | NEWARR => {
            let token = u32::from_le_bytes(take(code, *pc)?);
            *pc += size_of::<u32>();
            return Ok(Op::Token(opcode, token));
        }
        LDC_I4 | BR..=BRTRUE | BLT | LEAVE | BOX => {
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
        CONV_I4 => Op::ConvertInt,
        BOX | STELEM_REF => Op::Unsupported,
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
        BR_S..=BEQ_S | BR..=BRTRUE | BNE_UN_S | BLE_S | BLT_S | BLT => {
            let condition = match opcode {
                BRFALSE_S | BRFALSE => Branch::If(false),
                BRTRUE_S | BRTRUE => Branch::If(true),
                BEQ_S => Branch::Equal,
                BNE_UN_S => Branch::NotEqual,
                BLE_S => Branch::LessEqual,
                BLT_S | BLT => Branch::Less,
                _ => Branch::Always,
            };
            let target = pc
                .checked_add_signed(operand as isize)
                .ok_or("invalid branch offset")?;
            Op::Branch { condition, target }
        }
        ADD | SUB | MUL => Op::Binary(opcode),
        _ => return Err("unsupported IL opcode"),
    })
}

#[derive(Clone, Copy)]
pub(super) struct Instance {
    pub(super) owner: usize,
    id: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Selector {
    target: Instance,
    method: u32,
}

#[derive(Clone, Copy)]
pub(super) enum Value<'a> {
    Arguments,
    Long(i64),
    File(usize),
    Directory(&'a [u8]),
    Reader(usize),
    Buffered(usize, usize),
    Bytes(usize),
    Utf8,
    Assembly,
    EventHandler(u32),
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
    GuidAddress(usize),
    Object,
    Stopwatch(usize),
    StartInfo(usize),
    Process(u32),
    Dictionary(usize),
    Domain,
    Function(u32),
    Resolver(u32),
}

impl Value<'_> {
    fn binary(self, opcode: u8, rhs: Self) -> CliResult<Self> {
        match (self, rhs) {
            (Self::Int(a), Self::Int(b)) => Ok(Self::Int(match opcode {
                ADD => a.wrapping_add(b),
                SUB => a.wrapping_sub(b),
                MUL => a.wrapping_mul(b),
                CEQ => i32::from(a == b),
                _ => return Err("invalid binary opcode"),
            })),
            (Self::Long(a), Self::Long(b)) => Ok(match opcode {
                ADD => Self::Long(a.wrapping_add(b)),
                SUB => Self::Long(a.wrapping_sub(b)),
                MUL => Self::Long(a.wrapping_mul(b)),
                CEQ => Self::Int(i32::from(a == b)),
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

    fn compare(self, other: Self) -> CliResult<Ordering> {
        match (self, other) {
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
            | Self::GuidAddress(_)
            | Self::Address(_)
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
    emu: &'emu mut Emu,
    arguments: &'a [Vec<u8>],
    location: &'a [u8],
    temp_path: Option<&'a [u8]>,
    strings: slice::Iter<'a, OnceCell<Vec<u8>>>,
    exit_handlers: Vec<u32>,
    instances: Vec<bool>,
    io: io::ManagedIo,
    arrays: ByteArrays,
    decoded: BTreeMap<u32, Rc<DecodedMethod>>,
    decoded_ops: usize,
    step_limit: usize,
    other_calls: usize,
    end: u64,
    tables: Tables<'a>,
    initialized: BTreeSet<usize>,
    fields: BTreeMap<u32, Value<'a>>,
    start_infos: Vec<process::StartInfo<'a>>,
    stopwatches: Vec<Stopwatch>,
    dictionaries: Vec<BTreeMap<&'a [u8], &'a [u8]>>,
    resolvers: Vec<u32>,
    steps: usize,
}

pub(super) fn run(
    emu: &mut Emu,
    end: u64,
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
    let mut vm = Runtime {
        arrays: ByteArrays::default(),
        decoded: BTreeMap::new(),
        decoded_ops: 0,
        other_calls: 0,
        step_limit,
        arguments: &arguments,
        location: &location,
        temp_path: None,
        strings: strings.iter(),
        exit_handlers: Vec::new(),
        instances: Vec::new(),
        io: io::ManagedIo::default(),
        emu,
        end,
        tables,
        initialized: BTreeSet::new(),
        fields: BTreeMap::new(),
        start_infos: Vec::new(),
        stopwatches: Vec::new(),
        dictionaries: Vec::new(),
        resolvers: Vec::new(),
        steps: 0,
    };
    let entry = vm.tables.method(token)?;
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
        vm.fields.len(),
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
    for token in mem::take(&mut vm.exit_handlers) {
        let emu = &*vm.emu;
        log_api!(emu, "ProcessExit method={token:#010x} steps={}", vm.steps);
        let mut args = vec![Value::Domain, Value::EventArgs];
        vm.execute(token, 0, Some(&mut args))?;
    }
    if vm.expired() {
        return Err("IL time limit");
    }
    Ok((code as u32, vm.steps))
}

impl<'a> Runtime<'_, 'a> {
    fn initialize(&mut self, owner: usize, depth: usize) -> CliResult<()> {
        // Mark before evaluating the body. A .cctor can access its own fields.
        if self.initialized.insert(owner)
            && let Some(token) = self.tables.initializer(owner)
        {
            if self.tables.method(token)?.signature != [0, 0, ELEMENT_TYPE_VOID] {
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
        if let Some(method) = self.decoded.get(&token) {
            return Ok(Rc::clone(method));
        }
        if self.decoded.len() >= MAX_METHODS {
            return Err("managed method cache limit");
        }
        let body = method_body(self.emu, self.end, rva)?;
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
        if let Some(region) = &body.finally {
            region.validate(|at| {
                at == body.code.len() || ops.binary_search_by_key(&at, |(pos, _)| *pos).is_ok()
            })?;
        }
        *offset = 0;
        let method = Rc::new(DecodedMethod { body, ops });
        self.decoded.insert(token, Rc::clone(&method));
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
        let method = self.tables.definition(token)?;
        let frame = CallFrame::parse(&self.tables, &method, caller)?;
        self.initialize(method.owner, depth)?;
        let mut offset = 0;
        let mark = self.arrays.mark();
        let result = self
            .method_code(token, method.rva, method.name, &mut offset)
            .and_then(|code| self.evaluate(&code, &frame, depth, &mut offset));
        self.arrays.release(mark);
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
        frame: &CallFrame<'a>,
        depth: usize,
        offset: &mut usize,
    ) -> CliResult<Option<Value<'a>>> {
        let DecodedMethod { body, ops } = code;
        let mut locals = Locals::parse(body, &self.tables)?;
        let instruction = |at: usize| {
            ops.binary_search_by_key(&at, |(pos, _)| *pos)
                .map_err(|_| "branch target is not an instruction")
        };
        let mut continuation = None;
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
                Op::Load(slot) => stack.push(locals.load(*slot)?),
                Op::LocalAddress(slot) => {
                    if !matches!(locals.load(*slot)?, Value::Guid(_)) {
                        return Err("unsupported local address");
                    }
                    stack.push(Value::GuidAddress(*slot));
                }
                Op::Constrained { ty, method } => {
                    self.guid_to_string(*ty, *method, &locals, &mut stack)?;
                }
                Op::Store(slot) => locals.store(*slot, pop(&mut stack)?)?,
                Op::Argument(i) => stack.push(frame.argument(*i)?),
                Op::Length => {
                    let n = match pop(&mut stack)? {
                        Value::Arguments => self.arguments.len(),
                        Value::Bytes(id) => self.arrays.bytes(id)?.len(),
                        _ => return Err("expected managed array"),
                    };
                    stack.push(Value::Int(n as i32));
                }
                Op::Element | Op::Byte => {
                    let i = pop(&mut stack)?.integer()? as usize;
                    let value = match (op, pop(&mut stack)?) {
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
                    let region = body
                        .finally
                        .as_ref()
                        .ok_or("leave outside protected region")?;
                    let handler = region.leave(pc, *target)?;
                    continuation = Some(instruction(*target)?);
                    stack.clear();
                    index = instruction(handler)?;
                    continue;
                }
                Op::EndFinally => {
                    if !stack.is_empty() || !body.finally.as_ref().is_some_and(|r| r.in_handler(pc))
                    {
                        return Err("invalid endfinally");
                    }
                    index = continuation.take().ok_or("missing finally continuation")?;
                    continue;
                }
                Op::Null => stack.push(Value::Null),
                Op::Constant(n) => stack.push(Value::Int(*n)),
                Op::Duplicate => stack.push(*stack.last().ok_or("evaluation stack underflow")?),
                Op::Pop => {
                    pop(&mut stack)?;
                }
                Op::Function(token) => {
                    self.tables.definition(*token)?;
                    stack.push(Value::Function(*token));
                }
                Op::Token(opcode, token) => self.operand(*opcode, *token, &mut stack, depth)?,
                Op::Binary(operation) => {
                    let right = pop(&mut stack)?;
                    let left = pop(&mut stack)?;
                    stack.push(left.binary(*operation, right)?);
                }
                Op::Branch { condition, target } => {
                    let taken = match condition {
                        Branch::Always => true,
                        Branch::If(value) => pop(&mut stack)?.truth()? == *value,
                        Branch::Less | Branch::LessEqual | Branch::Equal | Branch::NotEqual => {
                            let b = pop(&mut stack)?;
                            let order = pop(&mut stack)?.compare(b)?;
                            match condition {
                                Branch::Less => order.is_lt(),
                                Branch::LessEqual => order.is_le(),
                                Branch::Equal => order.is_eq(),
                                _ => order.is_ne(),
                            }
                        }
                    };
                    if taken {
                        if let Some(region) = &body.finally {
                            region.check_transfer(pc, *target, false)?;
                        }
                        index = instruction(*target)?;
                        continue;
                    }
                }
                Op::Return => {
                    if let Some(region) = &body.finally {
                        region.check_return(pc)?;
                    }
                    return frame.finish(&stack);
                }
            }
            if let Some(region) = &body.finally {
                let next = ops.get(index).ok_or("missing ret")?.0;
                region.check_transfer(pc, next, true)?;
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
        depth: usize,
    ) -> CliResult<()> {
        if let Some(operation) = self.arrays.cached(token) {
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
            LDSTR => stack.push(Value::Text(self.tables.string(token)?)),
            NEWARR => {
                self.tables.require_type_ref(token, "System", "Byte")?;
                return self.arrays.bind(token, Operation::Create, stack);
            }
            CALL if is_spec(token) => {
                let (member, arguments) = self.tables.method_spec(token)?;
                if (member.namespace, member.class, member.name)
                    == ("System.Linq", "Enumerable", "Select")
                {
                    return self.select(member, arguments, stack);
                }
                let op = Operation::byte_sequence(&self.tables, member, arguments).inspect_err(
                    |_| {
                        let emu = &*self.emu;
                        log_api!(emu, "unsupported MethodSpec token={token:#010x}");
                    },
                )?;
                return self.arrays.bind(token, op, stack);
            }
            CALL if !is_member(token) => {
                if let Some(import) = self.tables.import(token)? {
                    self.charge_call()?;
                    self.initialize(import.owner, depth)?;
                    return self.console_import(import, stack);
                }
                if self.tables.method(token)?.name == ".cctor" {
                    return Err("explicit initializer calls are unsupported");
                }
                if let Some(value) = self.execute(token, depth + 1, Some(stack))? {
                    stack.push(value);
                }
            }
            NEWOBJ if !is_member(token) => return self.construct(token, depth, stack),
            CALL | NEWOBJ | CALLVIRT => {
                let member = self.tables.member(token)?;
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
                    let op = Operation::copy(&self.tables, member)?;
                    return self.arrays.bind(token, op, stack);
                }
                self.framework(opcode, member, stack)?
            }
            LDSFLD | STSFLD | LDSFLDA => {
                let field = self.tables.field(token)?;
                self.initialize(field.owner, depth)?;
                let default = match field.signature {
                    [
                        FIELD_SIGNATURE,
                        ELEMENT_TYPE_I4 | ELEMENT_TYPE_U4 | ELEMENT_TYPE_BOOLEAN,
                    ] => Value::Int(0),
                    [FIELD_SIGNATURE, ELEMENT_TYPE_VALUETYPE, ty @ ..] => {
                        self.tables.require_class(ty, "System", "DateTime")?;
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
                let slot = self.fields.entry(token).or_insert(default);
                if opcode == STSFLD {
                    let value = pop(stack)?;
                    if let Value::Instance(instance) = value {
                        let [FIELD_SIGNATURE, ELEMENT_TYPE_CLASS, ty @ ..] = field.signature else {
                            return Err("expected instance field type");
                        };
                        let (coded, tail) = compressed(ty)?;
                        if !tail.is_empty() || coded != (instance.owner + 1) << 2 {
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
                        delegates::check_selector(&self.tables, ty)?;
                        *slot = value;
                        return Ok(());
                    }
                    if let Value::Stopwatch(_) = value {
                        let [FIELD_SIGNATURE, ELEMENT_TYPE_CLASS, ty @ ..] = field.signature else {
                            return Err("expected stopwatch field");
                        };
                        self.tables
                            .require_class(ty, "System.Diagnostics", "Stopwatch")?;
                        *slot = value;
                        return Ok(());
                    }
                    match (default, value) {
                        (Value::Int(_), Value::Int(_))
                        | (Value::DateTime(_), Value::DateTime(_))
                        | (
                            Value::Null,
                            Value::Null
                            | Value::Object
                            | Value::Text(_)
                            | Value::Dictionary(_)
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
        const NATIVE_INT: u8 = 0x18;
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
        self.tables.require_type_ref(ty, "System", "Guid")?;
        let Member {
            namespace: "System",
            class: "Object",
            name: "ToString",
            signature: [0x20, 0, ELEMENT_TYPE_STRING],
            parameters: [],
        } = self.tables.member(method)?
        else {
            return Err("unsupported constrained method");
        };
        let Value::GuidAddress(slot) = pop(stack)? else {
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

    fn framework(
        &mut self,
        opcode: u8,
        member: Member<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        // Accept only the modeled framework overloads. Resolving a reference never invokes the host CLR.
        const INSTANCE: u8 = 0x20;
        const BYREF: u8 = 0x10;
        const NATIVE_INT: u8 = 0x18;
        const VAR: u8 = 0x13;
        const VOID: u8 = ELEMENT_TYPE_VOID;
        const INT: u8 = ELEMENT_TYPE_I4;
        const STRING: u8 = ELEMENT_TYPE_STRING;
        const CLASS: u8 = ELEMENT_TYPE_CLASS;
        const DICTIONARY: &str = "Dictionary`2";
        if member.parameters.is_empty()
            && matches!(
                (member.namespace, member.class),
                (
                    "System.IO",
                    "File" | "Stream" | "FileStream" | "BinaryReader" | "BufferedStream"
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
                self.tables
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
            (CALL, "System", "String", "Concat", [0, 3, STRING, STRING, STRING, STRING], []) => {
                let mut parts = [&[][..]; 3];
                for part in parts.iter_mut().rev() {
                    *part = match pop(stack)? {
                        Value::Text(raw) => raw,
                        Value::Null => &[],
                        _ => return Err("expected string operand"),
                    };
                }
                stack.push(Value::Text(self.store_text(parts.concat())?));
                let emu = &*self.emu;
                log_api!(emu, "String.Concat count=3");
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
                self.tables.require_class(ty, "System", "DateTime")?;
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
                    self.tables.class_prefix(ty, "System", "DateTime")?
                else {
                    return Err("invalid DateTime comparison");
                };
                self.tables.require_class(other, "System", "DateTime")?;
                let (Value::DateTime(right), Value::DateTime(left)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected two DateTime values");
                };
                stack.push(Value::Int(i32::from(left < right)));
            }
            (CALL, "System", "Guid", "NewGuid", [0, 0, ELEMENT_TYPE_VALUETYPE, ty @ ..], []) => {
                self.tables.require_class(ty, "System", "Guid")?;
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
                    self.tables.method(token)?.signature
                else {
                    return Err("unsupported event handler signature");
                };
                self.tables.require_class(ty, "System", "EventArgs")?;
                stack.push(Value::EventHandler(token));
            }
            (
                CALLVIRT,
                "System",
                "AppDomain",
                "add_ProcessExit",
                [INSTANCE, 1, VOID, CLASS, ty @ ..],
                [],
            ) => {
                self.tables.require_class(ty, "System", "EventHandler")?;
                let (Value::EventHandler(token), Value::Domain) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected domain and process exit handler");
                };
                self.exit_handlers.push(token);
                let emu = &*self.emu;
                log_api!(emu, "registered ProcessExit method={token:#010x}");
            }
            (
                CALL,
                "System.Reflection",
                "Assembly",
                "GetEntryAssembly",
                [0, 0, CLASS, ty @ ..],
                [],
            ) => {
                self.tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                stack.push(Value::Assembly);
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "get_Location",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                if !matches!(pop(stack)?, Value::Assembly) {
                    return Err("expected entry assembly");
                }
                stack.push(Value::Text(self.location));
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
                stack.push(Value::Object)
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
            ) => {
                let value = pop(stack)?.integer()?;
                let Value::Address(token) = pop(stack)? else {
                    return Err("expected a static field address");
                };
                let slot = self.fields.get_mut(&token).ok_or("invalid field address")?;
                stack.push(Value::Int(slot.integer()?));
                *slot = Value::Int(value);
            }
            (CALL, "System", "AppDomain", "get_CurrentDomain", [0, 0, CLASS, ty @ ..], []) => {
                self.tables.require_class(ty, "System", "AppDomain")?;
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
                if !matches!(self.tables.method(token)?.signature, [0, 2, CLASS, _, ..]) {
                    return Err("unsupported resolver signature");
                }
                stack.push(Value::Resolver(token));
            }
            (
                CALLVIRT,
                "System",
                "AppDomain",
                "add_AssemblyResolve",
                [INSTANCE, 1, VOID, CLASS, _, ..],
                [],
            ) => {
                let (Value::Resolver(token), Value::Domain) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected an app domain and a resolver");
                };
                self.resolvers.push(token);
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
