//! Generic collections and delegates owned by the guest application domain.

use std::collections::BTreeMap;

use super::{
    CALLVIRT, Callback, CliResult, MAX_GUID_ARRAYS, Member, NEWOBJ, Runtime, Stack, Value, pop,
};
use crate::clr::frame::Locals;
use crate::clr::{
    ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_BYREF as BYREF, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_GENERICINST as GENERIC, ELEMENT_TYPE_I as NATIVE_INT, ELEMENT_TYPE_I4 as INT,
    ELEMENT_TYPE_OBJECT as OBJECT, ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY,
    ELEMENT_TYPE_U1 as BYTE, ELEMENT_TYPE_VALUETYPE as VALUE, ELEMENT_TYPE_VAR as VAR,
    ELEMENT_TYPE_VOID as VOID, GENERIC_METHOD, INSTANCE, INSTANTIATION,
};

const MAX_ENTRIES: usize = 256;
const GENERICS: &str = "System.Collections.Generic";

#[derive(Clone, Copy)]
pub(super) enum Lock {
    Free,
    Read,
    Upgrade,
    Write,
    Upgraded,
}

impl Lock {
    // One cooperative IL thread. A contended or recursive acquisition cannot
    // succeed here. Releasing an upgraded writer restores its outer read lock.
    fn apply(&mut self, operation: &str) -> CliResult<()> {
        *self = match (*self, operation) {
            (Self::Free, "EnterReadLock") => Self::Read,
            (Self::Free, "EnterUpgradeableReadLock") => Self::Upgrade,
            (Self::Free, "EnterWriteLock") => Self::Write,
            (Self::Upgrade, "EnterWriteLock") => Self::Upgraded,
            (Self::Upgraded, "ExitWriteLock") => Self::Upgrade,
            (Self::Read, "ExitReadLock")
            | (Self::Upgrade, "ExitUpgradeableReadLock")
            | (Self::Write, "ExitWriteLock") => Self::Free,
            _ => return Err("unsupported lock transition"),
        };
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sequence<'a> {
    source: Value<'a>,
    callback: Callback,
    filter: bool,
}

impl<'a> Runtime<'_, 'a> {
    fn invoke_callback(
        &mut self,
        callback: Callback,
        mut args: Stack<'a>,
        depth: usize,
    ) -> CliResult<Value<'a>> {
        if let Some(target) = callback.target {
            args.insert(0, Value::Instance(target))
        }
        self.with_module(callback.handle.module, |vm| {
            vm.execute(callback.handle.token, depth + 1, Some(&mut args))
        })?
        .ok_or("callback returned void")
    }

    fn enumerate(
        &mut self,
        mut source: Value<'a>,
        first: Option<Callback>,
        depth: usize,
    ) -> CliResult<Stack<'a>> {
        let mut steps = Vec::new();
        while let Value::Sequence(id) = source {
            let step = *self.sequences.get(id).ok_or("invalid sequence")?;
            steps.push(step);
            source = step.source;
        }
        let input = match source {
            Value::Strings(id) => self
                .string_arrays
                .get(id)
                .ok_or("invalid string sequence")?
                .iter()
                .copied()
                .map(Value::Text)
                .collect(),
            Value::List(id) => self.lists.get(id).ok_or("invalid list")?.clone(),
            _ => return Err("unsupported sequence input"),
        };
        let mut output = Vec::new();
        'item: for mut value in input {
            for step in steps.iter().rev() {
                let next = self.invoke_callback(step.callback, vec![value], depth)?;
                if step.filter {
                    if next.integer()? == 0 {
                        continue 'item;
                    }
                } else {
                    value = next;
                }
            }
            if let Some(test) = first {
                if self.invoke_callback(test, vec![value], depth)?.integer()? != 0 {
                    output.push(value);
                    break;
                }
            } else {
                if output.len() >= MAX_ENTRIES {
                    return Err("sequence length limit");
                }
                output.push(value);
            }
        }
        Ok(output)
    }

    pub(super) fn enumerable(
        &mut self,
        member: Member<'a>,
        arguments: &[u8],
        stack: &mut Stack<'a>,
        depth: usize,
    ) -> CliResult<()> {
        self.charge_call()?;
        let [INSTANTIATION, arity, types @ ..] = arguments else {
            return Err("invalid method arguments");
        };
        if !self
            .module
            .tables
            .skip_types(types, *arity as usize)?
            .is_empty()
        {
            return Err("trailing method arguments");
        }
        let [GENERIC_METHOD, declared, count, ..] = member.signature else {
            return Err("invalid generic method");
        };
        if arity != declared {
            return Err("wrong method arity");
        }
        match (member.name, *arity, *count) {
            ("Where", 1, 2) | ("Select", 2, 2) => {
                let (Value::Delegate(callback), source) = (pop(stack)?, pop(stack)?) else {
                    return Err("missing sequence callback");
                };
                if self.sequences.len() >= MAX_ENTRIES {
                    return Err("sequence limit");
                }
                stack.push(Value::Sequence(self.sequences.len()));
                self.sequences.push(Sequence {
                    source,
                    callback,
                    filter: member.name == "Where",
                });
            }
            ("ToArray", 1, 1) => {
                let [VALUE, ty @ ..] = types else {
                    return Err("unsupported ToArray element");
                };
                self.module.tables.require_class(ty, "System", "Guid")?;
                let values = self.enumerate(pop(stack)?, None, depth)?;
                if self.guids.len() >= MAX_GUID_ARRAYS {
                    return Err("array limit");
                }
                let guids = values
                    .into_iter()
                    .map(|value| match value {
                        Value::Guid(guid) => Ok(guid),
                        _ => Err("expected Guid"),
                    })
                    .collect::<CliResult<_>>()?;
                stack.push(Value::Guids(self.guids.len()));
                self.guids.push(guids);
            }
            ("FirstOrDefault", 1, 2) if types.first() == Some(&CLASS) => {
                let (Value::Delegate(test), source) = (pop(stack)?, pop(stack)?) else {
                    return Err("missing predicate");
                };
                let mut values = self.enumerate(source, Some(test), depth)?;
                stack.push(values.pop().unwrap_or(Value::Null));
            }
            _ => return Err("unsupported sequence operation"),
        }
        Ok(())
    }

    pub(super) fn collection_call(
        &mut self,
        opcode: u8,
        member: &Member<'a>,
        stack: &mut Stack<'a>,
        locals: &mut Locals<'a>,
        depth: usize,
    ) -> CliResult<bool> {
        match (
            opcode,
            member.namespace,
            member.class,
            member.name,
            member.signature,
            member.parameters,
        ) {
            (NEWOBJ, GENERICS, "Dictionary`2", ".ctor", [INSTANCE, 0, VOID], [2, INT, OBJECT]) => {
                if self.int_maps.len() >= MAX_ENTRIES {
                    return Err("managed dictionary limit");
                }
                stack.push(Value::IntMap(self.int_maps.len()));
                self.int_maps.push(BTreeMap::new());
            }
            (
                NEWOBJ,
                GENERICS,
                "List`1",
                ".ctor",
                [INSTANCE, 0, VOID],
                [1, STRING] | [1, CLASS, ..],
            ) => {
                if let [1, CLASS, ty @ ..] = member.parameters
                    && self.module.tables.local_class(ty)?.is_none()
                {
                    return Err("unsupported list item type");
                }
                if self.lists.len() >= MAX_ENTRIES {
                    return Err("managed list limit");
                }
                stack.push(Value::List(self.lists.len()));
                self.lists.push(Vec::new());
            }
            (CALLVIRT, GENERICS, "List`1", "Add", [INSTANCE, 1, VOID, VAR, 0], [1, STRING]) => {
                let value = pop(stack)?;
                let Value::List(id) = pop(stack)? else {
                    return Err("expected list");
                };
                value.text()?;
                let list = self.lists.get_mut(id).ok_or("invalid list")?;
                if list.len() >= MAX_ENTRIES {
                    return Err("managed list limit");
                }
                list.push(value);
            }
            (
                CALLVIRT,
                GENERICS,
                "Dictionary`2",
                "set_Item",
                [INSTANCE, 2, VOID, VAR, 0, VAR, 1],
                [2, INT, OBJECT],
            ) => {
                let value = pop(stack)?;
                let key = pop(stack)?.integer()?;
                let Value::IntMap(id) = pop(stack)? else {
                    return Err("expected integer dictionary");
                };
                let map = self
                    .int_maps
                    .get_mut(id)
                    .ok_or("invalid integer dictionary")?;
                if map.len() >= MAX_ENTRIES && !map.contains_key(&key) {
                    return Err("managed dictionary size limit");
                }
                if let Value::Bytes(id) = value {
                    self.arrays.retain(id)?;
                }
                map.insert(key, value);
            }
            (
                CALLVIRT,
                GENERICS,
                "Dictionary`2",
                "TryGetValue",
                [INSTANCE, 2, BOOL, VAR, 0, BYREF, VAR, 1],
                [2, INT, OBJECT],
            ) => {
                let (Value::LocalAddress(slot), Value::Int(key), Value::IntMap(id)) =
                    (pop(stack)?, pop(stack)?, pop(stack)?)
                else {
                    return Err("invalid dictionary lookup");
                };
                let value = self
                    .int_maps
                    .get(id)
                    .ok_or("invalid integer dictionary")?
                    .get(&key);
                locals.store(slot, value.copied().unwrap_or(Value::Null))?;
                stack.push(Value::Int(i32::from(value.is_some())));
            }
            (
                NEWOBJ,
                "System.Threading",
                "ReaderWriterLockSlim",
                ".ctor",
                [INSTANCE, 0, VOID],
                [],
            ) => {
                if self.locks.len() >= MAX_ENTRIES {
                    return Err("lock limit");
                }
                stack.push(Value::ReaderWriterLock(self.locks.len()));
                self.locks.push(Lock::Free);
            }
            (
                NEWOBJ,
                "System",
                "Func`1" | "Func`2" | "Func`3",
                ".ctor",
                [INSTANCE, 2, VOID, OBJECT, NATIVE_INT],
                [count, types @ ..],
            ) if member.parameters != [2, STRING, STRING] => {
                let Value::Function(token) = pop(stack)? else {
                    return Err("expected callback method");
                };
                let definition = self.module.tables.definition(token)?;
                let [convention, n, result @ ..] = definition.signature else {
                    return Err("expected callback signature");
                };
                let target = match (*convention, pop(stack)?) {
                    (0, Value::Null) => None,
                    (INSTANCE, Value::Instance(target))
                        if target.assembly == self.module.id
                            && target.owner == definition.owner =>
                    {
                        Some(target)
                    }
                    _ => return Err("invalid callback target"),
                };
                if !matches!(
                    (member.class, *count),
                    ("Func`1", 1) | ("Func`2", 2) | ("Func`3", 3)
                ) || *n != count - 1
                {
                    return Err("incompatible callback arity");
                }
                let returns = self.module.tables.skip_types(types, *n as usize)?;
                if !self.module.tables.skip_types(returns, 1)?.is_empty() {
                    return Err("unexpected callback type");
                }
                let parameters = &types[..types.len() - returns.len()];
                let exact = result.starts_with(returns) && &result[returns.len()..] == parameters;
                let array_to_sequence = if let (
                    [ARRAY, CLASS, element @ ..],
                    [GENERIC, CLASS, owner @ ..],
                ) = (result, returns)
                    && *n == 0
                {
                    matches!(self.module.tables.class_prefix(owner, GENERICS, "IEnumerable`1")?, [1, CLASS, item @ ..] if element == item)
                } else {
                    false
                };
                if !exact && !array_to_sequence {
                    return Err("incompatible callback");
                }
                stack.push(Value::Delegate(Callback {
                    handle: self.module.handle(token),
                    target,
                }));
            }
            (
                CALLVIRT,
                GENERICS,
                "List`1",
                "AddRange",
                [INSTANCE, 1, VOID, GENERIC, CLASS, owner @ ..],
                [1, STRING],
            ) => {
                if self
                    .module
                    .tables
                    .class_prefix(owner, GENERICS, "IEnumerable`1")?
                    != [1, VAR, 0]
                {
                    return Err("expected sequence");
                }
                let (source, Value::List(id)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected filtered sequence");
                };
                let values = self.enumerate(source, None, depth)?;
                let list = self.lists.get_mut(id).ok_or("invalid list")?;
                if list.len() + values.len() > MAX_ENTRIES
                    || values.iter().any(|v| !matches!(v, Value::Text(_)))
                {
                    return Err("invalid string list");
                }
                list.extend(values);
            }
            (CALLVIRT, "System", "Func`1" | "Func`2" | "Func`3", "Invoke", sig, [arity, ..]) => {
                if !matches!(
                    sig,
                    [INSTANCE, 0, VAR, 0]
                        | [INSTANCE, 1, VAR, 1, VAR, 0]
                        | [INSTANCE, 2, VAR, 2, VAR, 0, VAR, 1]
                ) || *arity != sig[1] + 1
                {
                    return Err("invalid Func invocation");
                }
                let args = stack.split_off(
                    stack
                        .len()
                        .checked_sub(sig[1] as usize)
                        .ok_or("missing callback arguments")?,
                );
                let Value::Delegate(callback) = pop(stack)? else {
                    return Err("expected delegate");
                };
                stack.push(self.invoke_callback(callback, args, depth)?);
            }
            (
                CALLVIRT,
                "System.Threading",
                "ReaderWriterLockSlim",
                name,
                [INSTANCE, 0, VOID],
                [],
            ) => {
                let Value::ReaderWriterLock(id) = pop(stack)? else {
                    return Err("expected reader/writer lock");
                };
                let lock = self.locks.get_mut(id).ok_or("invalid lock")?;
                lock.apply(name)?;
            }
            (
                CALLVIRT,
                GENERICS,
                "List`1",
                "Add",
                [INSTANCE, 1, VOID, VAR, 0],
                [1, CLASS, ty @ ..],
            ) => {
                let (Value::Instance(instance), Value::List(id)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("invalid list item");
                };
                if instance.assembly != self.module.id
                    || Some(instance.owner) != self.module.tables.local_class(ty)?
                {
                    return Err("wrong list element type");
                }
                let list = self.lists.get_mut(id).ok_or("invalid list")?;
                if list.len() >= MAX_ENTRIES {
                    return Err("list limit");
                }
                list.push(Value::Instance(instance));
            }
            (
                CALLVIRT,
                GENERICS,
                "List`1",
                "ToArray",
                [INSTANCE, 0, ARRAY, VAR, 0],
                [1, CLASS, ty @ ..],
            ) => {
                if self.module.tables.local_class(ty)?.is_none() || self.lists.len() >= MAX_ENTRIES
                {
                    return Err("invalid array");
                }
                let Value::List(id) = pop(stack)? else {
                    return Err("expected list");
                };
                let values = self.lists.get(id).ok_or("invalid list")?.clone();
                stack.push(Value::List(self.lists.len()));
                self.lists.push(values);
            }
            (
                op,
                GENERICS,
                "IDictionary`2" | "Dictionary`2",
                name,
                sig,
                [2, STRING, GENERIC, CLASS, callback @ ..],
            ) => {
                if self
                    .module
                    .tables
                    .class_prefix(callback, "System", "Func`3")?
                    != [3, ARRAY, BYTE, INT, ARRAY, BYTE]
                {
                    return Err("unsupported callback dictionary");
                }
                match (op, name, sig) {
                    (NEWOBJ, ".ctor", [INSTANCE, 0, VOID]) if member.class == "Dictionary`2" => {
                        if self.callbacks.len() >= MAX_ENTRIES {
                            return Err("dictionary limit");
                        }
                        stack.push(Value::CallbackMap(self.callbacks.len()));
                        self.callbacks.push(BTreeMap::new());
                    }
                    (CALLVIRT, "Add" | "set_Item", [INSTANCE, 2, VOID, VAR, 0, VAR, 1]) => {
                        let (Value::Delegate(callback), Value::Text(key), Value::CallbackMap(id)) =
                            (pop(stack)?, pop(stack)?, pop(stack)?)
                        else {
                            return Err("expected delegate entry");
                        };
                        let map = self.callbacks.get_mut(id).ok_or("invalid callback map")?;
                        if map.len() >= MAX_ENTRIES || (name == "Add" && map.contains_key(key)) {
                            return Err("invalid callback entry");
                        }
                        map.insert(key, callback);
                    }
                    (CALLVIRT, "TryGetValue", [INSTANCE, 2, BOOL, VAR, 0, BYREF, VAR, 1]) => {
                        let (Value::LocalAddress(slot), Value::Text(key), Value::CallbackMap(id)) =
                            (pop(stack)?, pop(stack)?, pop(stack)?)
                        else {
                            return Err("invalid callback lookup");
                        };
                        let found = self
                            .callbacks
                            .get(id)
                            .ok_or("invalid callback map")?
                            .get(key)
                            .copied();
                        locals.store(slot, found.map_or(Value::Null, Value::Delegate))?;
                        stack.push(Value::Int(i32::from(found.is_some())));
                    }
                    _ => return Err("unsupported callback map operation"),
                }
            }
            _ => return Ok(false),
        }
        self.charge_call()?;
        Ok(true)
    }
}
