//! String operations and specialized collections used by managed code.

use std::collections::BTreeMap;

use super::{
    CALL, CALLVIRT, ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_OBJECT as OBJECT,
    ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY, ELEMENT_TYPE_VALUETYPE as VALUE,
    MAX_GENERATED_STRINGS, MAX_STRING_UNITS, NEWOBJ, Runtime, Stack, Value, io, pop,
};
use crate::clr::metadata::Member;
use crate::clr::{
    CliResult, ELEMENT_TYPE_CHAR as CHAR, ELEMENT_TYPE_I4 as INT, ELEMENT_TYPE_VOID as VOID,
    INSTANCE,
};

const SPECIALIZED: &str = "System.Collections.Specialized";
const MAX_DICTIONARIES: usize = 32;
const MAX_ENTRIES: usize = 256;

#[derive(Default)]
pub(super) struct TextState<'a> {
    pub(super) chars: Vec<Vec<u16>>,
    names: Vec<BTreeMap<String, &'a [u8]>>,
    objects: Vec<BTreeMap<&'a [u8], Value<'a>>>,
}

fn utf16(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

// The supported overload substitutes a single string without reinterpreting its contents.
fn format_one(template: &str, value: &str) -> CliResult<Vec<u8>> {
    let mut chars = template.chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        match c {
            '{' => match chars.next() {
                Some('{') => result.push('{'),
                Some('0') if chars.next() == Some('}') => result.push_str(value),
                _ => return Err("unsupported format item"),
            },
            '}' if chars.next() != Some('}') => return Err("unmatched format brace"),
            _ => result.push(c),
        }
        if result.len() > MAX_STRING_UNITS * 4 {
            return Err("formatted string too long");
        }
    }
    Ok(utf16(&result))
}

impl<'a> Runtime<'_, 'a> {
    pub(super) fn text_call(
        &mut self,
        opcode: u8,
        member: &Member<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<bool> {
        match (
            opcode,
            member.namespace,
            member.class,
            member.name,
            member.signature,
            member.parameters,
        ) {
            (CALL, "System", "String", "IsNullOrEmpty", [0, 1, BOOL, STRING], []) => {
                let empty = match pop(stack)? {
                    Value::Null => true,
                    Value::Text(s) => s.is_empty(),
                    _ => return Err("expected string"),
                };
                stack.push(Value::Int(i32::from(empty)));
            }
            (
                CALLVIRT,
                "System",
                "String",
                "ToLowerInvariant" | "ToLower",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                let mut text = io::utf16(pop(stack)?.text()?)?;
                if !text.is_ascii() {
                    return Err("unsupported non-ASCII case conversion");
                }
                text.make_ascii_lowercase();
                stack.push(Value::Text(self.store_text(utf16(&text))?));
            }
            (
                CALL,
                "System",
                "String",
                "Equals",
                [0, 3, BOOL, STRING, STRING, VALUE, ty @ ..],
                [],
            ) => {
                const INVARIANT_IGNORE_CASE: i32 = 3;
                const ORDINAL: i32 = 4;
                const ORDINAL_IGNORE_CASE: i32 = 5;
                self.module
                    .tables
                    .require_class(ty, "System", "StringComparison")?;
                let comparison = pop(stack)?.integer()?;
                let right = io::utf16(pop(stack)?.text()?)?;
                let left = io::utf16(pop(stack)?.text()?)?;
                let same = match comparison {
                    ORDINAL => left == right,
                    INVARIANT_IGNORE_CASE | ORDINAL_IGNORE_CASE
                        if left.is_ascii() && right.is_ascii() =>
                    {
                        left.eq_ignore_ascii_case(&right)
                    }
                    _ => return Err("unsupported string comparison"),
                };
                stack.push(Value::Int(i32::from(same)));
            }
            (
                CALLVIRT,
                "System",
                "String",
                "Equals" | "Contains",
                [INSTANCE, 1, BOOL, STRING],
                [],
            ) => {
                let other = pop(stack)?;
                let input = pop(stack)?.text()?;
                let result = match (member.name, other) {
                    ("Equals", Value::Null) => false,
                    ("Equals", Value::Text(value)) => input == value,
                    ("Contains", Value::Text(value)) => {
                        io::utf16(input)?.contains(&io::utf16(value)?)
                    }
                    _ => return Err("invalid string comparison"),
                };
                stack.push(Value::Int(i32::from(result)));
            }
            (CALL, "System", "Int32", "Parse", [0, 1, INT, STRING], []) => {
                let input = io::utf16(pop(stack)?.text()?)?;
                stack.push(Value::Int(
                    input.trim().parse().map_err(|_| "invalid Int32 string")?,
                ));
            }
            (CALL, "System", "String", "Format", [0, 2, STRING, STRING, OBJECT], []) => {
                let value = match pop(stack)? {
                    Value::Text(raw) => io::utf16(raw)?,
                    Value::Null => String::new(),
                    _ => return Err("unsupported format argument"),
                };
                let input = io::utf16(pop(stack)?.text()?)?;
                stack.push(Value::Text(self.store_text(format_one(&input, &value)?)?));
            }
            (CALLVIRT, "System", "String", "Trim", [INSTANCE, 0, STRING], []) => {
                let input = io::utf16(pop(stack)?.text()?)?;
                stack.push(Value::Text(self.store_text(utf16(input.trim()))?));
            }
            (
                CALLVIRT,
                "System",
                "String",
                "Split",
                [INSTANCE, 1, ARRAY, STRING, ARRAY, CHAR],
                [],
            )
            | (CALLVIRT, "System", "String", "Trim", [INSTANCE, 1, STRING, ARRAY, CHAR], []) => {
                let Value::Chars(id) = pop(stack)? else {
                    return Err("expected character array");
                };
                let chars = self.text.chars.get(id).ok_or("invalid character array")?;
                let input = io::utf16(pop(stack)?.text()?)?;
                if chars.len() > MAX_ENTRIES
                    || chars.iter().any(|&c| char::from_u32(c as u32).is_none())
                {
                    return Err("unsupported string delimiters");
                }
                let chars = chars.clone();
                let delimiter = |c: char| {
                    if chars.is_empty() {
                        c.is_whitespace()
                    } else {
                        u16::try_from(c).is_ok_and(|unit| chars.contains(&unit))
                    }
                };
                if member.name == "Split" {
                    if self.string_arrays.len() >= MAX_GENERATED_STRINGS {
                        return Err("string array limit");
                    }
                    let values = input
                        .split(delimiter)
                        .map(|part| self.store_text(utf16(part)))
                        .collect::<CliResult<_>>()?;
                    stack.push(Value::Strings(self.string_arrays.len()));
                    self.string_arrays.push(values);
                } else {
                    stack.push(Value::Text(
                        self.store_text(utf16(input.trim_matches(delimiter)))?,
                    ));
                }
            }
            (NEWOBJ, SPECIALIZED, "StringDictionary", ".ctor", [INSTANCE, 0, VOID], []) => {
                if self.text.names.len() >= MAX_DICTIONARIES {
                    return Err("dictionary limit");
                }
                stack.push(Value::StringDictionary(self.text.names.len()));
                self.text.names.push(BTreeMap::new());
            }
            (
                CALLVIRT,
                SPECIALIZED,
                "StringDictionary",
                "Add",
                [INSTANCE, 2, VOID, STRING, STRING],
                [],
            )
            | (
                CALLVIRT,
                SPECIALIZED,
                "StringDictionary",
                "get_Item",
                [INSTANCE, 1, STRING, STRING],
                [],
            ) => {
                let value = if member.name == "Add" {
                    Some(pop(stack)?.text()?)
                } else {
                    None
                };
                let mut key = io::utf16(pop(stack)?.text()?)?;
                if !key.is_ascii() {
                    return Err("unsupported dictionary key");
                }
                key.make_ascii_lowercase();
                let Value::StringDictionary(id) = pop(stack)? else {
                    return Err("expected string dictionary");
                };
                let names = self
                    .text
                    .names
                    .get_mut(id)
                    .ok_or("invalid string dictionary")?;
                if let Some(value) = value {
                    if names.len() >= MAX_ENTRIES || names.contains_key(&key) {
                        return Err("cannot add dictionary key");
                    }
                    names.insert(key, value);
                } else {
                    stack.push(names.get(&key).copied().map_or(Value::Null, Value::Text));
                }
            }
            (NEWOBJ, SPECIALIZED, "HybridDictionary", ".ctor", [INSTANCE, 0, VOID], []) => {
                if self.text.objects.len() >= MAX_DICTIONARIES {
                    return Err("dictionary limit");
                }
                stack.push(Value::HybridDictionary(self.text.objects.len()));
                self.text.objects.push(BTreeMap::new());
            }
            (
                CALLVIRT,
                SPECIALIZED,
                "HybridDictionary",
                "get_Item",
                [INSTANCE, 1, OBJECT, OBJECT],
                [],
            )
            | (
                CALLVIRT,
                SPECIALIZED,
                "HybridDictionary",
                "set_Item",
                [INSTANCE, 2, VOID, OBJECT, OBJECT],
                [],
            ) => {
                let value = if member.name == "set_Item" {
                    Some(pop(stack)?)
                } else {
                    None
                };
                let key = pop(stack)?.text()?;
                let Value::HybridDictionary(id) = pop(stack)? else {
                    return Err("expected hybrid dictionary");
                };
                let objects = self
                    .text
                    .objects
                    .get_mut(id)
                    .ok_or("invalid hybrid dictionary")?;
                if let Some(value) = value {
                    if objects.len() >= MAX_ENTRIES
                        || !matches!(
                            value,
                            Value::Assembly | Value::Loaded(_) | Value::Text(_) | Value::Null
                        )
                    {
                        return Err("unsupported dictionary value");
                    }
                    objects.insert(key, value);
                } else {
                    stack.push(objects.get(key).copied().unwrap_or(Value::Null));
                }
            }
            _ => return Ok(false),
        }
        self.charge_call()?;
        Ok(true)
    }
}
