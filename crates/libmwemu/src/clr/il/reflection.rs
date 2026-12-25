//! Framework objects used during managed initialization. All state belongs to this invocation.

use std::collections::BTreeMap;

use regex::{Regex, RegexBuilder};

use super::{
    CALL, CALLVIRT, ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_OBJECT as OBJECT, ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY,
    ELEMENT_TYPE_VALUETYPE as VALUE, FIELD_SIGNATURE, LDSFLD, NEWOBJ, Runtime, Stack, TypeIdentity,
    Value, io, pop,
};
use crate::clr::frame::Locals;
use crate::clr::metadata::Member;
use crate::clr::{
    CliResult, ELEMENT_TYPE_BYREF as BYREF, ELEMENT_TYPE_I4 as INT, ELEMENT_TYPE_U1 as BYTE,
    ELEMENT_TYPE_U4 as UINT, ELEMENT_TYPE_VAR as VAR, ELEMENT_TYPE_VOID as VOID, INSTANCE,
};
use crate::winapi::registry_store::REG_DWORD;

const REGEX: &str = "System.Text.RegularExpressions";
const CRYPTO: &str = "System.Security.Cryptography";
const MAX_PATTERNS: usize = 8;
const MAX_PATTERN_BYTES: usize = 1024;
const MAX_REGEX_BYTES: usize = 128 * 1024;
const MAX_MATCHES: usize = 256;

#[derive(Default)]
pub(super) struct Reflection<'a> {
    patterns: Vec<Regex>,
    matches: Vec<Option<BTreeMap<String, &'a [u8]>>>,
    maps: Vec<BTreeMap<[u8; 16], Value<'a>>>,
}

fn compile(pattern: &str, options: i32) -> CliResult<Regex> {
    const IGNORE_CASE: i32 = 1;
    const EXPLICIT_CAPTURE: i32 = 4;
    // The supported surface exposes named captures only. No CLR backtracking
    // engine runs in the host, and no pattern can request unbounded compilation.
    if pattern.len() > MAX_PATTERN_BYTES
        || !pattern.is_ascii()
        || options & !(IGNORE_CASE | EXPLICIT_CAPTURE) != 0
    {
        return Err("unsupported regular expression options or pattern");
    }
    RegexBuilder::new(pattern)
        .size_limit(MAX_REGEX_BYTES)
        .dfa_size_limit(MAX_REGEX_BYTES)
        .case_insensitive(options & IGNORE_CASE != 0)
        .unicode(false)
        .build()
        .map_err(|_| "unsupported regular expression")
}

fn guid(text: &str) -> CliResult<[u8; 16]> {
    if text.len() != 32 {
        return Err("unsupported Guid format");
    }
    let mut bytes = [0; 16];
    if !text.is_ascii() {
        return Err("invalid Guid");
    }
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| "invalid Guid")?;
    }
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    Ok(bytes)
}

impl Reflection<'_> {
    fn pop_pattern(&self, stack: &mut Stack<'_>) -> CliResult<&Regex> {
        let Value::Regex(id) = pop(stack)? else {
            return Err("expected regular expression");
        };
        self.patterns.get(id).ok_or("missing regular expression")
    }
}

impl<'a> Runtime<'_, 'a> {
    fn regex_match(&mut self, stack: &mut Stack<'a>) -> CliResult<()> {
        let text = pop(stack)?.text()?;
        let pattern = self.reflection.pop_pattern(stack)?;
        if self.reflection.matches.len() >= MAX_MATCHES {
            return Err("managed match limit");
        }
        let value = io::utf16(text)?;
        if !value.is_ascii() {
            return Err("unsupported non-ASCII regex input");
        }
        let captures = pattern.captures(&value).map(|groups| {
            let mut captures: BTreeMap<_, _> = pattern
                .capture_names()
                .flatten()
                .map(|name| {
                    let bytes = groups
                        .name(name)
                        .map_or(&[][..], |g| &text[2 * g.start()..2 * g.end()]);
                    (name.to_owned(), bytes)
                })
                .collect();
            if let Some(full) = groups.get(0) {
                captures.insert("0".to_owned(), &text[2 * full.start()..2 * full.end()]);
            }
            captures
        });
        stack.push(Value::Match(self.reflection.matches.len()));
        self.reflection.matches.push(captures);
        Ok(())
    }

    pub(super) fn reflection_call(
        &mut self,
        opcode: u8,
        member: &Member<'a>,
        stack: &mut Stack<'a>,
        locals: &mut Locals<'a>,
    ) -> CliResult<bool> {
        match (
            opcode,
            member.namespace,
            member.class,
            member.name,
            member.signature,
            member.parameters,
        ) {
            (CALL, "System", "Type", "GetTypeFromHandle", [0, 1, CLASS, ty @ ..], []) => {
                let [VALUE, handle @ ..] = self.module.tables.class_prefix(ty, "System", "Type")?
                else {
                    return Err("invalid runtime type signature");
                };
                self.module
                    .tables
                    .require_class(handle, "System", "RuntimeTypeHandle")?;
                let Value::TypeHandle(handle) = pop(stack)? else {
                    return Err("expected type handle");
                };
                stack.push(Value::Type(handle));
            }
            (CALLVIRT, "System", "Type", "get_Assembly", [INSTANCE, 0, CLASS, ty @ ..], []) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                let Value::Type(TypeIdentity::Definition(handle)) = pop(stack)? else {
                    return Err("expected a type defined in a guest assembly");
                };
                stack.push(handle.module.map_or(Value::Assembly, Value::Loaded));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "get_FullName",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                let id = pop(stack)?.assembly_id()?;
                let name = self.module_by_id(id)?.tables.assembly_display_name()?;
                stack.push(Value::Text(self.store_text(
                    name.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                )?));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "GetManifestResourceNames",
                [INSTANCE, 0, ARRAY, STRING],
                [],
            ) => {
                let id = pop(stack)?.assembly_id()?;
                let mut names = Vec::new();
                for name in self.module_by_id(id)?.tables.resource_names()? {
                    names.push(
                        self.store_text(name.encode_utf16().flat_map(u16::to_le_bytes).collect())?,
                    );
                }
                stack.push(Value::Strings(self.string_arrays.len()));
                self.string_arrays.push(names);
            }
            (CALL, CRYPTO, "MD5", "Create", [0, 0, CLASS, ty @ ..], []) => {
                self.module.tables.require_class(ty, CRYPTO, "MD5")?;
                stack.push(Value::Md5);
            }
            (
                CALLVIRT,
                CRYPTO,
                "HashAlgorithm",
                "ComputeHash",
                [INSTANCE, 1, ARRAY, BYTE, ARRAY, BYTE],
                [],
            ) => {
                let (Value::Bytes(id), Value::Md5) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected hash algorithm and bytes");
                };
                self.arrays.charge(self.arrays.bytes(id)?.len())?;
                let digest = md5::compute(self.arrays.bytes(id)?);
                let result = self.arrays.allocate(digest.len())?;
                self.arrays
                    .range_mut(result, 0, digest.len())?
                    .copy_from_slice(&digest.0);
                stack.push(Value::Bytes(result));
            }
            (LDSFLD, "System", "Guid", "Empty", [FIELD_SIGNATURE, VALUE, ty @ ..], []) => {
                self.module.tables.require_class(ty, "System", "Guid")?;
                stack.push(Value::Guid([0; 16]));
            }
            (
                CALL,
                "System",
                "Guid",
                "op_Equality" | "op_Inequality",
                [0, 2, BOOL, VALUE, types @ ..],
                [],
            ) => {
                let [VALUE, other @ ..] =
                    self.module.tables.class_prefix(types, "System", "Guid")?
                else {
                    return Err("invalid Guid operands");
                };
                self.module.tables.require_class(other, "System", "Guid")?;
                let (Value::Guid(a), Value::Guid(b)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected Guids");
                };
                stack.push(Value::Int(i32::from(
                    (a == b) == (member.name == "op_Equality"),
                )));
            }
            (CALL, "System", "Guid", "ToByteArray", [INSTANCE, 0, ARRAY, BYTE], []) => {
                let Value::LocalAddress(slot) = pop(stack)? else {
                    return Err("expected Guid address");
                };
                let Value::Guid(bytes) = locals.load(slot)? else {
                    return Err("expected Guid");
                };
                let id = self.arrays.allocate(bytes.len())?;
                self.arrays
                    .range_mut(id, 0, bytes.len())?
                    .copy_from_slice(&bytes);
                stack.push(Value::Bytes(id));
            }
            (CALL, "System", "Guid", ".ctor", [INSTANCE, 1, VOID, ARRAY, BYTE], []) => {
                let (Value::Bytes(id), Value::LocalAddress(slot)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected Guid address and bytes");
                };
                let bytes = self
                    .arrays
                    .bytes(id)?
                    .try_into()
                    .map_err(|_| "invalid Guid length")?;
                locals.store(slot, Value::Guid(bytes))?;
            }
            (NEWOBJ, "System", "Guid", ".ctor", [INSTANCE, 1, VOID, ARRAY, BYTE], []) => {
                let Value::Bytes(id) = pop(stack)? else {
                    return Err("expected Guid bytes");
                };
                stack.push(Value::Guid(
                    self.arrays
                        .bytes(id)?
                        .try_into()
                        .map_err(|_| "invalid Guid length")?,
                ));
            }
            (CALL, "System", "Guid", ".ctor", [INSTANCE, 1, VOID, STRING], []) => {
                let value = guid(&io::utf16(pop(stack)?.text()?)?)?;
                let Value::LocalAddress(slot) = pop(stack)? else {
                    return Err("expected Guid address");
                };
                locals.store(slot, Value::Guid(value))?;
            }
            (NEWOBJ, REGEX, "Regex", ".ctor", [INSTANCE, 2, VOID, STRING, VALUE, ty @ ..], []) => {
                self.module
                    .tables
                    .require_class(ty, REGEX, "RegexOptions")?;
                let options = pop(stack)?.integer()?;
                let pattern = io::utf16(pop(stack)?.text()?)?;
                if self.reflection.patterns.len() >= MAX_PATTERNS {
                    return Err("managed pattern limit");
                }
                stack.push(Value::Regex(self.reflection.patterns.len()));
                self.reflection.patterns.push(compile(&pattern, options)?);
            }
            (CALLVIRT, REGEX, "Regex", "IsMatch", [INSTANCE, 1, BOOL, STRING], []) => {
                let text = io::utf16(pop(stack)?.text()?)?;
                let pattern = self.reflection.pop_pattern(stack)?;
                if !text.is_ascii() {
                    return Err("unsupported non-ASCII regex input");
                }
                stack.push(Value::Int(i32::from(pattern.is_match(&text))));
            }
            (CALLVIRT, REGEX, "Regex", "Match", [INSTANCE, 1, CLASS, ty @ .., STRING], []) => {
                self.module.tables.require_class(ty, REGEX, "Match")?;
                self.regex_match(stack)?;
            }
            (CALLVIRT, REGEX, "Group", "get_Success", [INSTANCE, 0, BOOL], []) => {
                let Value::Match(id) = pop(stack)? else {
                    return Err("expected match");
                };
                stack.push(Value::Int(i32::from(
                    self.reflection.matches.get(id).is_some_and(Option::is_some),
                )));
            }
            (CALLVIRT, REGEX, "Match", "get_Groups", [INSTANCE, 0, CLASS, ty @ ..], []) => {
                self.module
                    .tables
                    .require_class(ty, REGEX, "GroupCollection")?;
                let Value::Match(id) = pop(stack)? else {
                    return Err("expected match");
                };
                stack.push(Value::Groups(id));
            }
            (
                CALLVIRT,
                REGEX,
                "GroupCollection",
                "get_Item",
                [INSTANCE, 1, CLASS, ty @ .., index @ (STRING | INT)],
                [],
            ) => {
                self.module.tables.require_class(ty, REGEX, "Group")?;
                let name = match (index, pop(stack)?) {
                    (&STRING, Value::Text(key)) => io::utf16(key)?,
                    (&INT, Value::Int(0)) => "0".to_owned(),
                    _ => return Err("unsupported capture group index"),
                };
                let Value::Groups(id) = pop(stack)? else {
                    return Err("expected group collection");
                };
                let value = self
                    .reflection
                    .matches
                    .get(id)
                    .and_then(Option::as_ref)
                    .and_then(|m| m.get(&name))
                    .copied()
                    .unwrap_or(&[]);
                stack.push(Value::Group(value));
            }
            (CALLVIRT, REGEX, "Capture", "get_Value", [INSTANCE, 0, STRING], []) => {
                let Value::Group(text) = pop(stack)? else {
                    return Err("expected capture");
                };
                stack.push(Value::Text(text));
            }
            (
                LDSFLD,
                "Microsoft.Win32",
                "Registry",
                name,
                [FIELD_SIGNATURE, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "Microsoft.Win32", "RegistryKey")?;
                let key = match name {
                    "CurrentUser" => "HKEY_CURRENT_USER",
                    "LocalMachine" => "HKEY_LOCAL_MACHINE",
                    _ => return Err("unsupported registry hive"),
                };
                stack.push(Value::Registry(self.store_text(
                    key.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                )?));
            }
            (
                CALLVIRT,
                "Microsoft.Win32",
                "RegistryKey",
                "OpenSubKey",
                [INSTANCE, 2, CLASS, ty @ .., STRING, BOOL],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "Microsoft.Win32", "RegistryKey")?;
                let (Value::Int(0), Value::Text(path), Value::Registry(parent)) =
                    (pop(stack)?, pop(stack)?, pop(stack)?)
                else {
                    return Err("expected read-only registry lookup");
                };
                let full = format!("{}\\{}", io::utf16(parent)?, io::utf16(path)?);
                stack.push(if self.emu.registry.key_exists(&full) {
                    Value::Registry(
                        self.store_text(full.encode_utf16().flat_map(u16::to_le_bytes).collect())?,
                    )
                } else {
                    Value::Null
                });
            }
            (
                CALLVIRT,
                "Microsoft.Win32",
                "RegistryKey",
                "GetValue",
                [INSTANCE, 1, OBJECT, STRING],
                [],
            ) => {
                let (Value::Text(name), Value::Registry(path)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected registry value");
                };
                let value = self
                    .emu
                    .registry
                    .get_value(&io::utf16(path)?, &io::utf16(name)?);
                stack.push(match value {
                    None => Value::Null,
                    Some(data) if data.kind == REG_DWORD => Value::BoxedInt(i32::from_le_bytes(
                        data.data.try_into().map_err(|_| "invalid registry DWORD")?,
                    )),
                    _ => return Err("unsupported registry value type"),
                });
            }
            (CALL, "System", "Convert", "ToUInt32", [0, 1, UINT, OBJECT], []) => {
                let Value::BoxedInt(n @ 0..) = pop(stack)? else {
                    return Err("expected nonnegative integer");
                };
                stack.push(Value::Int(n));
            }
            (NEWOBJ, "System", "Nullable`1", ".ctor", [INSTANCE, 1, VOID, VAR, 0], [1, UINT]) => {
                let n = pop(stack)?.integer()?;
                stack.push(Value::NullableUInt(Some(n as u32)));
            }
            (CALL, "System", "Nullable`1", "get_HasValue" | "GetValueOrDefault", _, [1, UINT]) => {
                let Value::LocalAddress(slot) = pop(stack)? else {
                    return Err("expected nullable address");
                };
                let Value::NullableUInt(n) = locals.load(slot)? else {
                    return Err("expected nullable UInt32");
                };
                stack.push(Value::Int(match (member.name, member.signature) {
                    ("get_HasValue", [INSTANCE, 0, BOOL]) => i32::from(n.is_some()),
                    ("GetValueOrDefault", [INSTANCE, 0, VAR, 0]) => n.unwrap_or_default() as i32,
                    _ => return Err("unsupported nullable signature"),
                }));
            }
            (
                op,
                "System.Collections.Generic",
                "Dictionary`2",
                name,
                sig,
                [2, VALUE, args @ ..],
            ) => {
                let [CLASS, result @ ..] =
                    self.module.tables.class_prefix(args, "System", "Guid")?
                else {
                    return Err("unsupported dictionary key type");
                };
                let is_match = self
                    .module
                    .tables
                    .require_class(result, REGEX, "Match")
                    .is_ok();
                let guest_class = self.module.tables.local_class(result)?;
                if guest_class.is_none() && !is_match {
                    self.module
                        .tables
                        .require_class(result, "System.Reflection", "Assembly")?;
                }
                match (op, name, sig) {
                    (NEWOBJ, ".ctor", [INSTANCE, 0, VOID]) => {
                        if self.reflection.maps.len() >= MAX_MATCHES {
                            return Err("Guid dictionary limit");
                        }
                        stack.push(Value::GuidMap(self.reflection.maps.len()));
                        self.reflection.maps.push(BTreeMap::new());
                    }
                    (CALLVIRT, "Add" | "set_Item", [INSTANCE, 2, VOID, VAR, 0, VAR, 1]) => {
                        let (value, Value::Guid(key), Value::GuidMap(id)) =
                            (pop(stack)?, pop(stack)?, pop(stack)?)
                        else {
                            return Err("invalid dictionary assignment");
                        };
                        match (guest_class, is_match, value) {
                            (Some(owner), _, Value::Instance(instance))
                                if instance.owner == owner
                                    && instance.assembly == self.module.id => {}
                            (None, true, Value::Match(_)) | (None, false, Value::Loaded(_)) => {}
                            _ => return Err("unexpected dictionary value"),
                        }
                        let map = self
                            .reflection
                            .maps
                            .get_mut(id)
                            .ok_or("invalid dictionary")?;
                        if (name == "Add" && map.contains_key(&key))
                            || (map.len() >= MAX_MATCHES && !map.contains_key(&key))
                        {
                            return Err("invalid dictionary insertion");
                        }
                        map.insert(key, value);
                    }
                    (CALLVIRT, "ContainsKey", [INSTANCE, 1, BOOL, VAR, 0]) => {
                        let (Value::Guid(key), Value::GuidMap(id)) = (pop(stack)?, pop(stack)?)
                        else {
                            return Err("invalid dictionary key");
                        };
                        let found = self
                            .reflection
                            .maps
                            .get(id)
                            .ok_or("invalid dictionary")?
                            .contains_key(&key);
                        stack.push(Value::Int(i32::from(found)));
                    }
                    (CALLVIRT, "TryGetValue", [INSTANCE, 2, BOOL, VAR, 0, BYREF, VAR, 1]) => {
                        let (Value::LocalAddress(slot), Value::Guid(key), Value::GuidMap(id)) =
                            (pop(stack)?, pop(stack)?, pop(stack)?)
                        else {
                            return Err("invalid dictionary lookup");
                        };
                        let found = self
                            .reflection
                            .maps
                            .get(id)
                            .ok_or("invalid dictionary")?
                            .get(&key)
                            .copied();
                        locals.store(slot, found.unwrap_or(Value::Null))?;
                        stack.push(Value::Int(i32::from(found.is_some())));
                    }
                    _ => return Err("unsupported dictionary operation"),
                }
            }
            _ => return Ok(false),
        }
        self.charge_call()?;
        Ok(true)
    }
}
