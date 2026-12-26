//! Bind culture-neutral managed references inside the guest application domain.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::mem;
use std::rc::Rc;

use super::{
    CALL, CALLVIRT, DecodedMethod, ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_OBJECT as OBJECT, ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY,
    Handle, Image, ModuleId, NEWOBJ, Runtime, Stack, Tables, TypeIdentity, Value, io, pop,
};
use crate::clr::frame::Locals;
use crate::clr::metadata::{ExternalMember, Member, Streams};
use crate::clr::{
    AssemblyImage, CliResult, ELEMENT_TYPE_BYREF as BYREF, ELEMENT_TYPE_I4 as INT,
    ELEMENT_TYPE_U1 as BYTE, ELEMENT_TYPE_VAR as VAR, ELEMENT_TYPE_VOID as VOID, INSTANCE,
};
use crate::hooks::{ClrAssembly, ClrAssemblyEvent};
use crate::winapi::{common::modules, environment_store, log_api};

const MAX_DOMAIN_SLOTS: usize = 256;
pub(super) const MAX_IMAGES: usize = 32;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Monitor {
    Object(usize),
    GuidMap(usize),
    CallbackMap(usize),
    Resource(usize),
    Type(TypeIdentity),
}

impl Monitor {
    fn new(value: Value<'_>) -> CliResult<Self> {
        match value {
            Value::Object(id) => Ok(Self::Object(id)),
            Value::Type(handle) => Ok(Self::Type(handle)),
            Value::CallbackMap(id) => Ok(Self::CallbackMap(id)),
            Value::Resource(id) => Ok(Self::Resource(id)),
            Value::GuidMap(id) => Ok(Self::GuidMap(id)),
            _ => Err("expected monitor object"),
        }
    }
}

pub(super) struct Module<'a> {
    pub(super) id: ModuleId,
    pub(super) image: Image<'a>,
    pub(super) tables: Tables<'a>,
    pub(super) location: &'a [u8],
    pub(super) fields: BTreeMap<u32, Value<'a>>,
    pub(super) decoded: BTreeMap<u32, Rc<DecodedMethod>>,
    pub(super) initialized: BTreeSet<usize>,
    entry_observed: bool,
}

impl<'a> Module<'a> {
    pub(super) fn new(
        id: ModuleId,
        image: Image<'a>,
        tables: Tables<'a>,
        location: &'a [u8],
    ) -> Self {
        Self {
            id,
            image,
            tables,
            location,
            fields: BTreeMap::new(),
            decoded: BTreeMap::new(),
            initialized: BTreeSet::new(),
            entry_observed: false,
        }
    }

    pub(super) fn handle(&self, token: u32) -> Handle {
        Handle {
            module: self.id,
            token,
        }
    }

    pub(super) fn assembly(&self) -> Value<'a> {
        self.id.map_or(Value::Assembly, Value::Loaded)
    }
}

impl Value<'_> {
    pub(super) fn assembly_id(self) -> CliResult<ModuleId> {
        match self {
            Self::Assembly => Ok(None),
            Self::Loaded(id) => Ok(Some(id)),
            _ => Err("expected assembly"),
        }
    }
}

// Storage outlives every invocation frame, including callbacks into a waiting module.
pub(super) struct Binding<'a> {
    bytes: &'a [OnceCell<Vec<u8>>],
    files: &'a [OnceCell<AssemblyImage<'a>>],
    images: Vec<(String, &'a AssemblyImage<'a>)>,
    inactive: Vec<Module<'a>>,
    data: BTreeMap<&'a [u8], Value<'a>>,
    monitors: BTreeMap<Monitor, usize>,
}

impl<'a> Binding<'a> {
    pub(super) fn new(
        bytes: &'a [OnceCell<Vec<u8>>],
        files: &'a [OnceCell<AssemblyImage<'a>>],
    ) -> Self {
        Self {
            bytes,
            files,
            images: Vec::new(),
            inactive: Vec::new(),
            data: BTreeMap::new(),
            monitors: BTreeMap::new(),
        }
    }
}

fn utf16(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

impl<'a> Runtime<'_, 'a> {
    pub(super) fn module_by_id(&self, id: ModuleId) -> CliResult<&Module<'a>> {
        if self.module.id == id {
            return Ok(&self.module);
        }
        self.binding
            .inactive
            .iter()
            .find(|module| module.id == id)
            .ok_or("unknown assembly context")
    }

    pub(super) fn with_module<T>(
        &mut self,
        id: ModuleId,
        f: impl FnOnce(&mut Self) -> CliResult<T>,
    ) -> CliResult<T> {
        if self.module.id == id {
            return f(self);
        }
        let index = self
            .binding
            .inactive
            .iter()
            .position(|m| m.id == id)
            .ok_or("unknown assembly context")?;
        // Never reorder the saved modules. A nested call can switch back to its caller.
        mem::swap(&mut self.module, &mut self.binding.inactive[index]);
        let result = f(self);
        mem::swap(&mut self.module, &mut self.binding.inactive[index]);
        result
    }

    fn load_assembly(&mut self, raw: Vec<u8>, location: &'a [u8]) -> CliResult<usize> {
        let id = self.binding.images.len();
        let bytes = self.binding.bytes.get(id).ok_or("managed assembly limit")?;
        bytes.set(raw).map_err(|_| "assembly slot already in use")?;
        let (image, metadata) = AssemblyImage::parse(
            bytes.get().ok_or("missing assembly data")?,
            self.emu.cfg.arch.is_64bits(),
        )?;
        let tables = Streams::parse(metadata)?.tables()?;
        let name = tables.assembly_name()?.to_owned();
        let file = self.binding.files.get(id).ok_or("managed assembly limit")?;
        let image = file.get_or_init(|| image);
        self.binding
            .inactive
            .push(Module::new(Some(id), Image::File(image), tables, location));
        if let Some(hook) = &self.emu.hooks.hook_on_clr_assembly {
            let event = if location.is_empty() {
                ClrAssemblyEvent::LoadedFromBytes
            } else {
                ClrAssemblyEvent::LoadedFromFile
            };
            hook(
                self.emu,
                ClrAssembly {
                    event,
                    name: &name,
                    bytes: image.bytes,
                },
            );
        }
        self.binding.images.push((name, image));
        Ok(id)
    }

    pub(super) fn observe_entry(&mut self, token: u32) {
        if let Some(hook) = &self.emu.hooks.hook_on_clr_assembly
            && !self.module.entry_observed
            && let Some(id) = self.module.id
            && let Some((name, image)) = self.binding.images.get(id)
            && !image.is_dll
            && token == image.entry
        {
            self.module.entry_observed = true;
            hook(
                self.emu,
                ClrAssembly {
                    event: ClrAssemblyEvent::EntryPoint,
                    name,
                    bytes: image.bytes,
                },
            );
        }
    }

    fn resolve_library(&mut self, call: &ExternalMember<'_>, depth: usize) -> CliResult<usize> {
        for (id, (name, _)) in self.binding.images.iter().enumerate() {
            if name.eq_ignore_ascii_case(call.assembly)
                && self
                    .module_by_id(Some(id))?
                    .tables
                    .require_identity(call)
                    .is_ok()
            {
                return Ok(id);
            }
        }
        let main = modules::main_module_path(self.emu);
        let (directory, _) = main
            .rsplit_once(['\\', '/'])
            .ok_or("missing assembly directory")?;
        let path = format!("{directory}\\{}.dll", call.assembly);
        match self.emu.guest_file_metadata(&path) {
            Ok(_) => {
                let bytes = self.io.read_library(self.emu, &path)?;
                let location = self.store_text(utf16(&path))?;
                return self.load_assembly(bytes, location);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err("guest library lookup failed"),
        }
        if self.resolvers.is_empty() {
            return Err("guest file unavailable");
        }
        let name = self.store_text(utf16(&call.display_name()?))?;
        let emu = &*self.emu;
        log_api!(
            emu,
            "AssemblyResolve assembly={} handlers={}",
            call.assembly,
            self.resolvers.len()
        );
        for handler in self.resolvers.clone() {
            let mut args = vec![Value::Domain, Value::ResolveArgs(name)];
            let result = self.with_module(handler.module, |vm| {
                vm.execute(handler.token, depth + 1, Some(&mut args))
            })?;
            match result {
                Some(Value::Null) => continue,
                Some(Value::Loaded(id)) => return Ok(id),
                _ => return Err("incompatible resolver result"),
            }
        }
        Err("assembly resolution failed")
    }

    pub(super) fn library_call(
        &mut self,
        opcode: u8,
        token: u32,
        stack: &mut Stack<'a>,
        depth: usize,
    ) -> CliResult<()> {
        self.charge_call()?;
        let call = self.module.tables.external_member(token)?;
        let id = self.resolve_library(&call, depth)?;
        let (_, file) = self
            .binding
            .images
            .get(id)
            .ok_or("missing loaded assembly")?;
        if !file.is_dll {
            return Err("expected managed DLL");
        }
        let tables = &self.module_by_id(Some(id))?.tables;
        tables.require_identity(&call)?;
        let emu = &*self.emu;
        log_api!(
            emu,
            "bound managed assembly={} method={}.{}::{}",
            call.assembly,
            call.namespace,
            call.class,
            call.name
        );
        let target = tables.resolve_method(&self.module.tables, &call)?;
        self.with_module(Some(id), |vm| {
            vm.initialize(0, depth)?;
            if opcode == NEWOBJ {
                return vm.construct(target, depth, stack);
            }
            if let Some(value) = vm.execute(target, depth + 1, Some(stack))? {
                stack.push(value)
            }
            Ok(())
        })
    }

    fn entry_call(
        &mut self,
        id: usize,
        count: Option<usize>,
        depth: usize,
    ) -> CliResult<Value<'a>> {
        let (_, image) = self
            .binding
            .images
            .get(id)
            .ok_or("missing loaded assembly")?;
        if image.is_dll || image.entry == 0 {
            return Err("missing managed entry");
        }
        let token = image.entry;
        let method = self.module_by_id(Some(id))?.tables.method(token)?;
        let parameters = match method.signature {
            [0, 0, VOID | INT] => 0,
            [0, 1, VOID | INT, ARRAY, STRING] => 1,
            _ => return Err("unsupported entry signature"),
        };
        let Some(count) = count else {
            return Ok(Value::Parameters(parameters));
        };
        if count != parameters {
            return Err("wrong entry argument count");
        }
        let result = self.with_module(Some(id), |vm| {
            vm.initialize(0, depth)?;
            vm.execute(token, depth + 1, None)
        })?;
        match result {
            Some(Value::Int(n)) => Ok(Value::BoxedInt(n)),
            None => Ok(Value::Null),
            _ => Err("invalid managed entry result"),
        }
    }

    pub(super) fn assembly_call(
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
            (CALLVIRT, "System", "ResolveEventArgs", "get_Name", [INSTANCE, 0, STRING], []) => {
                let Value::ResolveArgs(name) = pop(stack)? else {
                    return Err("expected resolve event arguments");
                };
                stack.push(Value::Text(name));
            }
            (
                NEWOBJ,
                "System.Reflection",
                "AssemblyName",
                ".ctor",
                [INSTANCE, 1, VOID, STRING],
                [],
            ) => {
                let full = pop(stack)?.text()?;
                let ascii = io::utf16(full)?;
                let (name, suffix) = ascii.split_once(',').unwrap_or((&ascii, ""));
                let neutral = suffix
                    .split_once(", Culture=neutral, PublicKeyToken=")
                    .is_some_and(|(_, token)| {
                        token == "null"
                            || token.len() == 16
                                && token.bytes().all(|byte| byte.is_ascii_hexdigit())
                    });
                if name.is_empty() || !name.is_ascii() || (!suffix.is_empty() && !neutral) {
                    return Err("unsupported assembly identity");
                }
                stack.push(Value::AssemblyName(&full[..name.len() * 2]));
            }
            (CALLVIRT, "System", "AppDomain", "GetData", [INSTANCE, 1, OBJECT, STRING], [])
            | (
                CALLVIRT,
                "System",
                "AppDomain",
                "SetData",
                [INSTANCE, 2, VOID, STRING, OBJECT],
                [],
            ) => {
                let value = if member.name == "SetData" {
                    Some(pop(stack)?)
                } else {
                    None
                };
                let key = pop(stack)?.text()?;
                if !matches!(pop(stack)?, Value::Domain) {
                    return Err("expected application domain");
                }
                if let Some(value) = value {
                    if let Value::Bytes(id) = value {
                        self.arrays.retain(id)?;
                    }
                    if self.binding.data.len() >= MAX_DOMAIN_SLOTS
                        && !self.binding.data.contains_key(key)
                    {
                        return Err("application domain slot limit");
                    }
                    self.binding.data.insert(key, value);
                } else {
                    stack.push(self.binding.data.get(key).copied().unwrap_or(Value::Null));
                }
            }
            (CALLVIRT, "System", "AppDomain", "get_BaseDirectory", [INSTANCE, 0, STRING], []) => {
                if !matches!(pop(stack)?, Value::Domain) {
                    return Err("expected application domain");
                }
                let path = modules::main_module_path(self.emu);
                let end = path
                    .rfind(['\\', '/'])
                    .ok_or("missing assembly directory")?;
                stack.push(Value::Text(self.store_text(utf16(&path[..=end]))?));
            }
            (
                CALL,
                "System",
                "Environment",
                "GetEnvironmentVariable",
                [0, 1, STRING, STRING],
                [],
            ) => {
                let key: Vec<_> = io::utf16(pop(stack)?.text()?)?.encode_utf16().collect();
                let data = environment_store::process(self.emu)
                    .get(&key)
                    .map(|s| s.iter().flat_map(|u| u.to_le_bytes()).collect());
                stack.push(match data {
                    Some(bytes) => Value::Text(self.store_text(bytes)?),
                    None => Value::Null,
                });
            }
            (
                CALLVIRT,
                "System",
                "AppDomain",
                "GetAssemblies",
                [INSTANCE, 0, ARRAY, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                if !matches!(pop(stack)?, Value::Domain) {
                    return Err("expected application domain");
                }
                stack.push(Value::Assemblies(self.binding.images.len() + 1));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "GetName",
                [INSTANCE, 0, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "AssemblyName")?;
                let text = match pop(stack)? {
                    Value::Assembly => utf16(self.module_by_id(None)?.tables.assembly_name()?),
                    Value::Loaded(id) => {
                        utf16(&self.binding.images.get(id).ok_or("unknown assembly")?.0)
                    }
                    _ => return Err("expected assembly"),
                };
                stack.push(Value::AssemblyName(self.store_text(text)?));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "AssemblyName",
                "get_Name",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                let Value::AssemblyName(name) = pop(stack)? else {
                    return Err("expected assembly name");
                };
                stack.push(Value::Text(name));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "AssemblyName",
                "get_CultureInfo",
                [INSTANCE, 0, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Globalization", "CultureInfo")?;
                if !matches!(pop(stack)?, Value::AssemblyName(_)) {
                    return Err("expected assembly name");
                }
                stack.push(Value::Culture);
            }
            (
                CALLVIRT,
                "System.Globalization",
                "CultureInfo",
                "get_Name",
                [INSTANCE, 0, STRING],
                [],
            ) => {
                if !matches!(pop(stack)?, Value::Culture) {
                    return Err("expected invariant culture");
                }
                stack.push(Value::Text(&[]));
            }
            (
                CALL,
                "System.Reflection",
                "Assembly",
                "op_Inequality" | "op_Equality",
                [0, 2, BOOL, CLASS, left @ ..],
                [],
            ) => {
                let [CLASS, right @ ..] =
                    self.module
                        .tables
                        .class_prefix(left, "System.Reflection", "Assembly")?
                else {
                    return Err("expected assembly argument");
                };
                self.module
                    .tables
                    .require_class(right, "System.Reflection", "Assembly")?;
                let id = |value| match value {
                    Value::Null => Ok(None),
                    Value::Assembly => Ok(Some(0)),
                    Value::Loaded(index) => Ok(Some(index + 1)),
                    _ => Err("expected assembly reference"),
                };
                let equal = id(pop(stack)?)? == id(pop(stack)?)?;
                stack.push(Value::Int(i32::from(
                    equal == (member.name == "op_Equality"),
                )));
            }
            (
                CALL,
                "System.Threading",
                "Monitor",
                "Enter",
                [0, 2, VOID, OBJECT, BYREF, BOOL],
                [],
            ) => {
                let Value::LocalAddress(slot) = pop(stack)? else {
                    return Err("invalid monitor arguments");
                };
                let id = Monitor::new(pop(stack)?)?;
                if locals.load(slot)?.integer()? != 0 {
                    return Err("lock already taken");
                }
                locals.store(slot, Value::Int(1))?;
                *self.binding.monitors.entry(id).or_default() += 1;
            }
            (CALL, "System.Threading", "Monitor", "Exit", [0, 1, VOID, OBJECT], []) => {
                let id = Monitor::new(pop(stack)?)?;
                let count = self
                    .binding
                    .monitors
                    .get_mut(&id)
                    .ok_or("unowned monitor")?;
                *count = count.checked_sub(1).ok_or("unowned monitor")?;
            }
            (
                CALLVIRT,
                "System.Collections.Generic",
                "Dictionary`2",
                "ContainsKey",
                [INSTANCE, 1, BOOL, VAR, 0],
                [2, STRING, BOOL | STRING],
            ) => {
                let key = pop(stack)?.text()?;
                let Value::Dictionary(id) = pop(stack)? else {
                    return Err("expected dictionary");
                };
                let dict = self.dictionaries.get(id).ok_or("invalid dictionary")?;
                stack.push(Value::Int(i32::from(dict.contains_key(key))));
            }
            (
                CALLVIRT,
                "System.Collections.Generic",
                "Dictionary`2",
                "TryGetValue",
                [INSTANCE, 2, BOOL, VAR, 0, BYREF, VAR, 1],
                [2, STRING, STRING],
            ) => {
                let Value::LocalAddress(slot) = pop(stack)? else {
                    return Err("expected out parameter");
                };
                let key = pop(stack)?.text()?;
                let Value::Dictionary(id) = pop(stack)? else {
                    return Err("expected dictionary");
                };
                let dict = self.dictionaries.get(id).ok_or("invalid dictionary")?;
                let found = dict.get(key).copied();
                locals.store(slot, found.map_or(Value::Null, Value::Text))?;
                stack.push(Value::Int(i32::from(found.is_some())));
            }
            (
                CALLVIRT,
                "System.Reflection",
                "Assembly",
                "get_EntryPoint",
                [INSTANCE, 0, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "MethodInfo")?;
                let Value::Loaded(id) = pop(stack)? else {
                    return Err("expected loaded assembly");
                };
                let image = self
                    .binding
                    .images
                    .get(id)
                    .ok_or("invalid loaded assembly")?
                    .1;
                stack.push(if image.entry == 0 {
                    Value::Null
                } else {
                    Value::Entry(id)
                });
            }
            (
                CALLVIRT,
                "System.Reflection",
                "MethodBase",
                "GetParameters",
                [INSTANCE, 0, ARRAY, CLASS, ty @ ..],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "ParameterInfo")?;
                let Value::Entry(id) = pop(stack)? else {
                    return Err("expected managed entry point");
                };
                stack.push(self.entry_call(id, None, depth)?);
            }
            (
                CALLVIRT,
                "System.Reflection",
                "MethodBase",
                "Invoke",
                [INSTANCE, 2, OBJECT, OBJECT, ARRAY, OBJECT],
                [],
            ) => {
                let count = match pop(stack)? {
                    Value::Null => 0,
                    Value::Objects(id) => match self.objects.get(id).map(Vec::as_slice) {
                        Some([]) => 0,
                        Some([Value::Arguments]) => 1,
                        _ => return Err("unsupported entry arguments"),
                    },
                    _ => return Err("expected argument array"),
                };
                let (Value::Null, Value::Entry(id)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected static entry point");
                };
                stack.push(self.entry_call(id, Some(count), depth)?);
            }
            (
                CALL,
                "System.Reflection",
                "Assembly",
                "Load",
                [0, 1, CLASS, ty @ .., ARRAY, BYTE],
                [],
            ) => {
                self.module
                    .tables
                    .require_class(ty, "System.Reflection", "Assembly")?;
                let Value::Bytes(id) = pop(stack)? else {
                    return Err("expected assembly bytes");
                };
                self.arrays.charge(self.arrays.bytes(id)?.len())?;
                let bytes = self.arrays.bytes(id)?.to_vec();
                let id = self.load_assembly(bytes, &[])?;
                stack.push(Value::Loaded(id));
            }
            _ => return Ok(false),
        }
        self.charge_call()?;
        Ok(true)
    }
}
