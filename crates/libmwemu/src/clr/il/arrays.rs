//! Byte arrays, checked Array.Copy overloads and generic sequence comparison.

use std::collections::BTreeMap;

use super::{
    ELEMENT_TYPE_BOOLEAN, ELEMENT_TYPE_CLASS, ELEMENT_TYPE_GENERICINST, LDIND_I4, LDIND_U1,
    LDIND_U2, ModuleId, STIND_I1, STIND_I4, Stack, Value, pop,
};
use crate::clr::metadata::{Member, Tables};
use crate::clr::{
    CliResult, ELEMENT_TYPE_I4, ELEMENT_TYPE_MVAR as METHOD_ARGUMENT, ELEMENT_TYPE_U1 as BYTE,
    ELEMENT_TYPE_VOID, GENERIC_METHOD, INSTANTIATION,
};

const MAX_ARRAY_BYTES: usize = 4 * 1024 * 1024;
const MAX_ARRAYS: usize = 4096;
const MAX_TRANSFER_BYTES: usize = 32 * 1024 * 1024;
const MAX_CALL_SITES: usize = 1024;

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Create,
    Copy,
    CopyRange,
    SequenceEqual,
}

impl Operation {
    pub fn byte_sequence(
        tables: &Tables<'_>,
        member: Member<'_>,
        arguments: &[u8],
    ) -> CliResult<Self> {
        if arguments != [INSTANTIATION, 1, BYTE]
            || !member.parameters.is_empty()
            || (member.namespace, member.class, member.name)
                != ("System.Linq", "Enumerable", "SequenceEqual")
        {
            return Err("unsupported generic managed call");
        }
        let [GENERIC_METHOD, 1, 2, ELEMENT_TYPE_BOOLEAN, parameters @ ..] = member.signature else {
            return Err("unsupported SequenceEqual overload");
        };
        let mut tail = parameters;
        for _ in 0..2 {
            let [ELEMENT_TYPE_GENERICINST, ELEMENT_TYPE_CLASS, rest @ ..] = tail else {
                return Err("expected generic sequence");
            };
            let rest = tables.class_prefix(rest, "System.Collections.Generic", "IEnumerable`1")?;
            let [1, METHOD_ARGUMENT, 0, rest @ ..] = rest else {
                return Err("unexpected sequence argument");
            };
            tail = rest;
        }
        if !tail.is_empty() {
            return Err("unexpected SequenceEqual signature data");
        }
        Ok(Self::SequenceEqual)
    }

    pub fn copy(tables: &Tables<'_>, member: Member<'_>) -> CliResult<Self> {
        let [0, count, ELEMENT_TYPE_VOID, ELEMENT_TYPE_CLASS, rest @ ..] = member.signature else {
            return Err("unsupported Array.Copy signature");
        };
        let rest = tables.class_prefix(rest, "System", "Array")?;
        let (operation, rest) = match (count, rest) {
            (3, [ELEMENT_TYPE_CLASS, tail @ ..]) => (Self::Copy, tail),
            (5, [ELEMENT_TYPE_I4, ELEMENT_TYPE_CLASS, tail @ ..]) => (Self::CopyRange, tail),
            _ => return Err("unsupported Array.Copy parameters"),
        };
        let indices = tables.class_prefix(rest, "System", "Array")?;
        match (operation, indices) {
            (Self::Copy, [ELEMENT_TYPE_I4])
            | (Self::CopyRange, [ELEMENT_TYPE_I4, ELEMENT_TYPE_I4]) => Ok(operation),
            _ => Err("invalid Array.Copy indices"),
        }
    }
}

#[derive(Default)]
pub(super) struct ByteArrays {
    data: Vec<Vec<u8>>,
    allocated: usize,
    transferred: usize,
    operations: BTreeMap<(ModuleId, u32), Operation>,
    retained: usize,
    pub comparisons: usize,
    pub matches: usize,
}

fn index(stack: &mut Stack<'_>) -> CliResult<usize> {
    usize::try_from(pop(stack)?.integer()?).map_err(|_| "negative array index or length")
}

fn array(stack: &mut Stack<'_>) -> CliResult<usize> {
    let Value::Bytes(id) = pop(stack)? else {
        return Err("expected byte array");
    };
    Ok(id)
}

impl ByteArrays {
    pub(super) fn indirect(
        &mut self,
        opcode: u8,
        stack: &mut Stack<'_>,
        is64: bool,
    ) -> CliResult<()> {
        let store = matches!(opcode, STIND_I1 | STIND_I4);
        let width = match opcode {
            LDIND_U1 | STIND_I1 => 1,
            LDIND_U2 => 2,
            LDIND_I4 | STIND_I4 => 4,
            _ => return Err("invalid indirect instruction"),
        };
        let mut bytes = [0; size_of::<i32>()];
        if store {
            bytes = pop(stack)?.integer()?.to_le_bytes();
        }
        let Value::Pointer(id, index) = pop(stack)? else {
            return Err("expected byte array address");
        };
        if store {
            self.range_mut(id, index, width)?
                .copy_from_slice(&bytes[..width]);
        } else {
            // The GC rounds a pinned object's allocation to the guest pointer size.
            // Only a load starting in the array can observe its zero-filled tail.
            let data = self.bytes(id)?;
            let alignment = if is64 {
                size_of::<u64>()
            } else {
                size_of::<u32>()
            };
            if index >= data.len() || index + width > data.len().next_multiple_of(alignment) {
                return Err("indirect read outside managed allocation");
            }
            let count = width.min(data.len() - index);
            bytes[..count].copy_from_slice(&data[index..index + count]);
            stack.push(Value::Int(i32::from_le_bytes(bytes)));
        }
        Ok(())
    }

    pub fn mark(&self) -> usize {
        self.data.len()
    }

    pub(super) fn retain(&mut self, id: usize) -> CliResult<()> {
        self.bytes(id)?;
        self.retained = self.retained.max(id + 1);
        Ok(())
    }

    pub fn release(&mut self, mark: usize) {
        self.data.truncate(mark.max(self.retained));
    }

    pub fn allocate(&mut self, size: usize) -> CliResult<usize> {
        if self.data.len() >= MAX_ARRAYS || size > MAX_ARRAY_BYTES - self.allocated {
            return Err("managed byte array limit");
        }
        self.allocated += size;
        let id = self.data.len();
        self.data.push(vec![0; size]);
        Ok(id)
    }

    pub fn bytes(&self, id: usize) -> CliResult<&[u8]> {
        self.data
            .get(id)
            .map(Vec::as_slice)
            .ok_or("invalid managed byte array")
    }

    // A short read shrinks the visible array. Allocation remains charged.
    pub fn truncate(&mut self, id: usize, n: usize) -> CliResult<()> {
        self.data
            .get_mut(id)
            .ok_or("invalid managed byte array")?
            .truncate(n);
        Ok(())
    }

    pub fn range_mut(&mut self, id: usize, offset: usize, count: usize) -> CliResult<&mut [u8]> {
        self.data
            .get_mut(id)
            .and_then(|v| v.get_mut(offset..))
            .and_then(|tail| tail.get_mut(..count))
            .ok_or("invalid managed byte range")
    }

    pub(super) fn charge(&mut self, n: usize) -> CliResult<()> {
        if n > MAX_TRANSFER_BYTES - self.transferred {
            return Err("array operation limit");
        }
        self.transferred += n;
        Ok(())
    }

    fn copy(&mut self, stack: &mut Stack<'_>, indexed: bool) -> CliResult<()> {
        let count = index(stack)?;
        let dst = if indexed { index(stack)? } else { 0 };
        let destination = array(stack)?;
        let src = if indexed { index(stack)? } else { 0 };
        let source = array(stack)?;
        let src_end = src.checked_add(count).ok_or("source range overflow")?;
        let dst_end = dst.checked_add(count).ok_or("destination range overflow")?;
        if src_end > self.bytes(source)?.len() || dst_end > self.bytes(destination)?.len() {
            return Err("array copy out of range");
        }
        self.charge(count)?;
        if source == destination {
            self.data[source].copy_within(src..src_end, dst);
        } else {
            let [from, to] = self
                .data
                .get_disjoint_mut([source, destination])
                .map_err(|_| "invalid array copy")?;
            to[dst..dst_end].copy_from_slice(&from[src..src_end]);
        }
        Ok(())
    }

    pub fn cached(&self, module: ModuleId, token: u32) -> Option<Operation> {
        self.operations.get(&(module, token)).copied()
    }

    pub fn bind(
        &mut self,
        module: ModuleId,
        token: u32,
        op: Operation,
        stack: &mut Stack<'_>,
    ) -> CliResult<()> {
        if self.operations.len() >= MAX_CALL_SITES {
            return Err("too many managed array call sites");
        }
        self.operations.insert((module, token), op);
        self.execute(op, stack)
    }

    pub fn execute(&mut self, op: Operation, stack: &mut Stack<'_>) -> CliResult<()> {
        match op {
            Operation::Create => {
                let len = index(stack)?;
                stack.push(Value::Bytes(self.allocate(len)?));
            }
            Operation::Copy => self.copy(stack, false)?,
            Operation::CopyRange => self.copy(stack, true)?,
            Operation::SequenceEqual => {
                let right = array(stack)?;
                let left = array(stack)?;
                self.charge(self.bytes(left)?.len().min(self.bytes(right)?.len()))?;
                let equal = self.bytes(left)? == self.bytes(right)?;
                self.comparisons += 1;
                self.matches += usize::from(equal);
                stack.push(Value::Int(i32::from(equal)));
            }
        }
        Ok(())
    }
}
