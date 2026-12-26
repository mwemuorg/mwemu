//! Managed delegates and lazy string projections.

use super::{
    CliResult, ELEMENT_TYPE_CLASS as CLASS, ELEMENT_TYPE_GENERICINST as GENERIC,
    ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY, MAX_STRING_UNITS, Member,
    Runtime, Selector, Stack, Tables, Value, pop,
};
use crate::clr::{ELEMENT_TYPE_MVAR as METHOD_ARGUMENT, GENERIC_METHOD, INSTANCE, INSTANTIATION};
use crate::winapi::log_api;

pub(super) fn check_selector(tables: &Tables<'_>, ty: &[u8]) -> CliResult<()> {
    if tables.class_prefix(ty, "System", "Func`2")? != [2, STRING, STRING] {
        return Err("unsupported selector type");
    }
    Ok(())
}

fn enumerable<'s>(tables: &Tables<'_>, ty: &'s [u8]) -> CliResult<&'s [u8]> {
    let [GENERIC, CLASS, rest @ ..] = ty else {
        return Err("expected generic sequence");
    };
    tables.class_prefix(rest, "System.Collections.Generic", "IEnumerable`1")
}

impl<'a> Runtime<'_, 'a> {
    pub(super) fn bind_selector(&self, stack: &mut Stack<'a>) -> CliResult<()> {
        let (Value::Function(method), Value::Instance(target)) = (pop(stack)?, pop(stack)?) else {
            return Err("expected closed instance delegate");
        };
        let definition = self.module.tables.definition(method)?;
        if definition.owner != target.owner
            || definition.signature != [INSTANCE, 1, STRING, STRING]
            || target.assembly != self.module.id
            || !self.instances.get(target.id).is_some_and(|o| o.initialized)
        {
            return Err("incompatible string selector");
        }
        stack.push(Value::Selector(Selector { target, method }));
        Ok(())
    }

    pub(super) fn select(
        &mut self,
        member: Member<'a>,
        arguments: &[u8],
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        self.charge_call()?;
        if !member.parameters.is_empty() || arguments != [INSTANTIATION, 2, STRING, STRING] {
            return Err("unsupported Select instantiation");
        }
        let [GENERIC_METHOD, 2, 2, parameters @ ..] = member.signature else {
            return Err("unsupported Select overload");
        };
        let mut tail = parameters;
        for expected in [1, 0] {
            let [1, METHOD_ARGUMENT, index, rest @ ..] = enumerable(&self.module.tables, tail)?
            else {
                return Err("expected method argument in Select");
            };
            if *index != expected {
                return Err("invalid Select sequence type");
            }
            tail = rest;
        }
        let [GENERIC, CLASS, ty @ ..] = tail else {
            return Err("expected generic selector");
        };
        if self.module.tables.class_prefix(ty, "System", "Func`2")?
            != [2, METHOD_ARGUMENT, 0, METHOD_ARGUMENT, 1]
        {
            return Err("invalid Select delegate signature");
        }
        let (Value::Selector(selector), Value::Arguments) = (pop(stack)?, pop(stack)?) else {
            return Err("expected string array and selector");
        };
        stack.push(Value::Projection(selector));
        Ok(())
    }

    pub(super) fn join(
        &mut self,
        signature: &[u8],
        depth: usize,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        self.charge_call()?;
        let source = pop(stack)?;
        let projection = match (signature, source) {
            ([0, 2, STRING, STRING, ARRAY, STRING], Value::Arguments) => None,
            ([0, 2, STRING, STRING, ty @ ..], source)
                if enumerable(&self.module.tables, ty)? == [1, STRING] =>
            {
                match source {
                    Value::Projection(projection) => Some(projection),
                    Value::Arguments => None,
                    _ => return Err("expected string sequence"),
                }
            }
            _ => return Err("unsupported String.Join signature or array"),
        };
        let separator = match pop(stack)? {
            Value::Text(raw) => raw,
            Value::Null => &[],
            _ => return Err("expected separator string"),
        };
        let mut joined = Vec::new();
        for (i, arg) in self.arguments.iter().enumerate() {
            let text = if let Some(selector) = projection {
                let mut args = vec![Value::Instance(selector.target), Value::Text(arg)];
                match self.execute(selector.method, depth + 1, Some(&mut args))? {
                    Some(Value::Text(result)) => result,
                    Some(Value::Null) => &[],
                    _ => return Err("invalid selector result"),
                }
            } else {
                arg.as_slice()
            };
            let prefix = if i == 0 { &[][..] } else { separator };
            if joined.len() + prefix.len() + text.len() > MAX_STRING_UNITS * 2 {
                return Err("managed string length limit");
            }
            joined.extend_from_slice(prefix);
            joined.extend_from_slice(text);
        }
        let emu = &*self.emu;
        log_api!(
            emu,
            "String.Join inputs={} projected={}",
            self.arguments.len(),
            projection.is_some()
        );
        stack.push(Value::Text(self.store_text(joined)?));
        Ok(())
    }
}
