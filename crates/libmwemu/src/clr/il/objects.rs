//! Objects belong to the invocation. Their type and field tokens belong to one module.

use std::collections::BTreeMap;

use super::{
    CliResult, ELEMENT_TYPE_CLASS, ELEMENT_TYPE_VOID, INSTANCE, Instance, Runtime, Stack, Value,
    pop,
};
use crate::clr::frame::Kind;

const MAX_INSTANCES: usize = 256;
const MAX_FIELDS: usize = 256;

#[derive(Default)]
pub(super) struct Object<'a> {
    pub(super) initialized: bool,
    pub(super) inflater: Option<usize>,
    fields: BTreeMap<u32, Value<'a>>,
}

impl<'a> Runtime<'_, 'a> {
    pub(super) fn construct(
        &mut self,
        token: u32,
        depth: usize,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        let method = self.module.tables.definition(token)?;
        let [INSTANCE, count, ELEMENT_TYPE_VOID, ..] = method.signature else {
            return Err("invalid guest constructor signature");
        };
        if method.name != ".ctor" {
            return Err("expected guest constructor");
        }
        let start = stack
            .len()
            .checked_sub(*count as usize)
            .ok_or("missing constructor arguments")?;
        let owner = method.owner;
        let stream = self.module.tables.derives_from_stream(owner)?;
        self.initialize(owner, depth)?;
        let id = self.instances.len();
        if id >= MAX_INSTANCES {
            return Err("managed instance limit");
        }
        let object = Value::Instance(Instance {
            owner,
            id,
            assembly: self.module.id,
            stream,
        });
        self.instances.push(Object::default());
        if stream
            && self.module.tables.class_name(owner)?
                == (
                    "ICSharpCode.SharpZipLib.Zip.Compression.Streams",
                    "InflaterInputStream",
                )
            && let [
                INSTANCE,
                1,
                ELEMENT_TYPE_VOID,
                ELEMENT_TYPE_CLASS,
                parameter @ ..,
            ] = method.signature
            && self
                .module
                .tables
                .require_class(parameter, "System.IO", "Stream")
                .is_ok()
        {
            // SharpZipLib's default Inflater reads zlib streams. Reuse the bounded
            // stream decoder after resolving the actual class and overload.
            let source = pop(stack)?;
            let stream = self.io.inflater(source)?;
            self.instances[id].inflater = Some(stream);
            self.instances[id].initialized = true;
            stack.push(object);
            return Ok(());
        }
        stack.insert(start, object);
        self.execute(token, depth + 1, Some(stack))?;
        if !self.instances[id].initialized {
            return Err("missing base object initialization");
        }
        stack.push(object);
        Ok(())
    }

    pub(super) fn initialize_instance(&mut self, object: Value<'a>) -> CliResult<()> {
        let Value::Instance(instance) = object else {
            return Err("expected guest instance");
        };
        let target = self
            .instances
            .get_mut(instance.id)
            .ok_or("invalid instance")?;
        if instance.assembly != self.module.id || instance.stream || target.initialized {
            return Err("invalid base object initialization");
        }
        target.initialized = true;
        Ok(())
    }

    pub(super) fn instance_field(
        &mut self,
        token: u32,
        store: bool,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        let field = self.module.tables.field_kind(token, false)?;
        let kind = Kind::field(field.signature, &self.module.tables)?;
        let value = if store {
            Some(kind.assign(pop(stack)?)?)
        } else {
            None
        };
        let Value::Instance(receiver) = pop(stack)? else {
            return Err("expected field receiver");
        };
        if receiver.assembly != self.module.id || receiver.owner != field.owner {
            return Err("incorrect field owner");
        }
        let object = self
            .instances
            .get_mut(receiver.id)
            .ok_or("invalid field receiver")?;
        if let Some(value) = value {
            if object.fields.len() >= MAX_FIELDS && !object.fields.contains_key(&token) {
                return Err("managed field limit");
            }
            if let Value::Bytes(id) = value {
                self.arrays.retain(id)?;
            }
            object.fields.insert(token, value);
        } else {
            stack.push(
                object
                    .fields
                    .get(&token)
                    .copied()
                    .or_else(|| kind.initial())
                    .ok_or("unsupported field type")?,
            );
        }
        Ok(())
    }
}
