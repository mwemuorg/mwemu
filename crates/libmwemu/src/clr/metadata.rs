//! Bounded CLI metadata access (ECMA-335 II.22–24).

use std::ops::Range;
use std::str::from_utf8;

use sha1::{Digest, Sha1};

use super::{
    CliResult, ELEMENT_TYPE_BOOLEAN, ELEMENT_TYPE_BYREF, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_GENERICINST as GENERIC, ELEMENT_TYPE_I, ELEMENT_TYPE_I4,
    ELEMENT_TYPE_OBJECT as OBJECT, ELEMENT_TYPE_PTR, ELEMENT_TYPE_STRING,
    ELEMENT_TYPE_SZARRAY as ARRAY, ELEMENT_TYPE_U, ELEMENT_TYPE_U1,
    ELEMENT_TYPE_VALUETYPE as VALUE_TYPE, ELEMENT_TYPE_VOID, FIELD_SIGNATURE, GENERIC_METHOD,
    INSTANCE, INSTANTIATION, take,
};

const MAX_GENERIC_ARITY: usize = 16;
const MAX_TYPE_NODES: usize = 64;

const MODULE: usize = 0;
const TYPE_REF: usize = 1;
const TYPE_DEF: usize = 2;
const FIELD: usize = 4;
const METHOD_DEF: usize = 6;
const PARAM: usize = 8;
const MEMBER_REF: usize = 10;
const CLASS_LAYOUT: usize = 15;
const STANDALONE_SIG: usize = 17;
const MODULE_REF: usize = 26;
const IMPL_MAP: usize = 28;
const TYPE_SPEC: usize = 27;
const FIELD_RVA: usize = 29;
const ASSEMBLY: usize = 32;
const ASSEMBLY_REF: usize = 35;
const FILE: usize = 38;
const EXPORTED_TYPE: usize = 39;
const MANIFEST_RESOURCE: usize = 40;
const METHOD_SPEC: usize = 43;
const METHOD_SPEC_TOKEN: u32 = (METHOD_SPEC as u32) << TOKEN_SHIFT;
const POINTER_TABLES: u64 = (1 << 3) | (1 << 5) | (1 << 7) | (1 << 19) | (1 << 22);
const MAX_ROWS: usize = 65_536;
const MAX_NAME: usize = 1024;
const MAX_STRING_BYTES: usize = 8192;
const TOKEN_SHIFT: u32 = 24;
pub(super) const METHOD_TOKEN: u32 = (METHOD_DEF as u32) << TOKEN_SHIFT;
const FIELD_TOKEN: u32 = (FIELD as u32) << TOKEN_SHIFT;
pub(super) const MEMBER_TOKEN: u32 = (MEMBER_REF as u32) << TOKEN_SHIFT;
const USER_STRING_TOKEN: u32 = 0x7000_0000;

const METADATA_MAGIC: &[u8] = b"BSJB";
const STREAM_NAME_LIMIT: usize = 32;
const MAX_STREAMS: usize = 64;
const TOKEN_ROW_MASK: u32 = 0x00ff_ffff;
const STATIC: u16 = 0x0010;
const ABSTRACT: u16 = 0x0400;
const PINVOKE_IMPL: u16 = 0x2000;
const CODE_TYPE_MASK: u16 = 0x0003;
const UNMANAGED: u16 = 0x0004;
const WIDE_STRINGS: u8 = 1;
const WIDE_GUIDS: u8 = 2;
const WIDE_BLOBS: u8 = 4;
const EXTRA_DATA: u8 = 0x40;

fn word(bytes: &[u8], offset: usize) -> CliResult<u16> {
    Ok(u16::from_le_bytes(take(bytes, offset)?))
}

fn dword(bytes: &[u8], offset: usize) -> CliResult<u32> {
    Ok(u32::from_le_bytes(take(bytes, offset)?))
}

fn index(bytes: &[u8], offset: usize, width: usize) -> CliResult<usize> {
    if width == 2 {
        Ok(word(bytes, offset)? as usize)
    } else {
        Ok(dword(bytes, offset)? as usize)
    }
}

pub(super) fn compressed(bytes: &[u8]) -> CliResult<(usize, &[u8])> {
    let first = *bytes.first().ok_or("missing blob length")?;
    let (size, width) = match first {
        0..=0x7f => (first as usize, 1),
        0x80..=0xbf => ((u16::from_be_bytes(take(bytes, 0)?) & 0x3fff) as usize, 2),
        0xc0..=0xdf => (
            (u32::from_be_bytes(take(bytes, 0)?) & 0x1fff_ffff) as usize,
            4,
        ),
        _ => return Err("invalid compressed length"),
    };
    Ok((size, &bytes[width..]))
}

pub(super) fn blob(bytes: &[u8]) -> CliResult<(&[u8], &[u8])> {
    let (size, data) = compressed(bytes)?;
    data.split_at_checked(size).ok_or("truncated blob")
}

#[derive(Default)]
pub(super) struct Streams<'a> {
    pub version: &'a [u8],
    pub strings: &'a [u8],
    pub user_strings: &'a [u8],
    tables: &'a [u8],
    blobs: &'a [u8],
}

impl<'a> Streams<'a> {
    pub fn parse(bytes: &'a [u8]) -> CliResult<Self> {
        if !bytes.starts_with(METADATA_MAGIC) {
            return Err("invalid metadata signature");
        }
        let version_size = dword(bytes, 12)? as usize;
        let version = bytes
            .get(16..)
            .and_then(|s| s.get(..version_size))
            .ok_or("truncated version")?;
        let mut streams = Self {
            version,
            ..Self::default()
        };
        let mut cursor = (16 + version.len()).next_multiple_of(4);
        let count = word(bytes, cursor + 2)? as usize;
        cursor += 4;
        if count > MAX_STREAMS {
            return Err("too many metadata streams");
        }
        let mut first_data = bytes.len();
        for _ in 0..count {
            let start = dword(bytes, cursor)? as usize;
            let size = dword(bytes, cursor + 4)? as usize;
            cursor += 8;
            let header = bytes.get(cursor..).ok_or("invalid stream header")?;
            let end = header
                .iter()
                .take(STREAM_NAME_LIMIT)
                .position(|&b| b == 0)
                .ok_or("invalid stream name")?;
            let name = &header[..end];
            cursor += (end + 1).next_multiple_of(4);
            let data = bytes
                .get(start..)
                .and_then(|s| s.get(..size))
                .ok_or("truncated stream")?;
            if !data.is_empty() {
                first_data = first_data.min(start);
            }
            let slot = match name {
                b"#~" => &mut streams.tables,
                b"#Strings" => &mut streams.strings,
                b"#US" => &mut streams.user_strings,
                b"#Blob" => &mut streams.blobs,
                _ => continue,
            };
            if !slot.is_empty() {
                return Err("duplicate metadata stream");
            }
            *slot = data;
        }
        if cursor > first_data {
            return Err("stream data overlaps its directory");
        }
        Ok(streams)
    }

    pub fn tables(&self) -> CliResult<Tables<'a>> {
        Tables::parse(self)
    }
}

#[derive(Clone, Copy, Default)]
struct Table<'a> {
    bytes: &'a [u8],
    width: usize,
}

impl<'a> Table<'a> {
    fn row(self, id: usize) -> CliResult<&'a [u8]> {
        id.checked_sub(1)
            .and_then(|i| self.bytes.chunks_exact(self.width).nth(i))
            .ok_or("invalid metadata row")
    }

    fn len(self) -> usize {
        self.bytes.len() / self.width
    }
}

struct TypeDef {
    fields: Range<usize>,
    methods: Range<usize>,
    initializer: Option<u32>,
}

pub(super) struct Tables<'a> {
    tables: [Table<'a>; METHOD_SPEC + 1],
    strings: &'a [u8],
    user_strings: &'a [u8],
    blobs: &'a [u8],
    string_width: usize,
    blob_width: usize,
    field_width: usize,
    method_width: usize,
    scope_width: usize,
    parent_width: usize,
    method_ref_width: usize,
    forwarded_width: usize,
    module_ref_width: usize,
    types: Vec<TypeDef>,
}

pub(super) struct ExternalMember<'a> {
    pub assembly: &'a str,
    version: &'a [u8],
    key_token: Option<u64>,
    pub namespace: &'a str,
    pub class: &'a str,
    pub name: &'a str,
    pub signature: &'a [u8],
}

// CLI public key tokens identify references. They do not authenticate images.
fn public_key_token(key: &[u8], full_key: bool) -> CliResult<Option<u64>> {
    if key.is_empty() {
        return Ok(None);
    }
    if full_key {
        let digest = Sha1::digest(key);
        let token = digest.last_chunk().ok_or("short assembly key digest")?;
        Ok(Some(u64::from_le_bytes(*token)))
    } else {
        let token = key.try_into().map_err(|_| "invalid public key token")?;
        Ok(Some(u64::from_be_bytes(token)))
    }
}

fn display_name(name: &str, version: &[u8], key: Option<u64>) -> CliResult<String> {
    let ([a, b, c, d], []) = version.as_chunks::<2>() else {
        return Err("invalid assembly version");
    };
    let token = key.map_or_else(|| "null".to_owned(), |value| format!("{value:016x}"));
    Ok(format!(
        "{}, Version={}.{}.{}.{}, Culture=neutral, PublicKeyToken={token}",
        name,
        u16::from_le_bytes(*a),
        u16::from_le_bytes(*b),
        u16::from_le_bytes(*c),
        u16::from_le_bytes(*d)
    ))
}

impl ExternalMember<'_> {
    pub fn display_name(&self) -> CliResult<String> {
        display_name(self.assembly, self.version, self.key_token)
    }
}

pub(super) struct Member<'a> {
    pub namespace: &'a str,
    pub class: &'a str,
    pub name: &'a str,
    pub signature: &'a [u8],
    pub parameters: &'a [u8],
}

pub(super) struct Import<'a> {
    pub library: &'a str,
    pub name: &'a str,
    pub signature: &'a [u8],
    pub owner: usize,
}

pub(super) struct Method<'a> {
    pub rva: u32,
    pub name: &'a str,
    pub signature: &'a [u8],
    pub owner: usize,
}

pub(super) struct Field<'a> {
    pub owner: usize,
    pub signature: &'a [u8],
}

pub(super) fn is_spec(token: u32) -> bool {
    token & !TOKEN_ROW_MASK == METHOD_SPEC_TOKEN
}

pub(super) fn is_member(token: u32) -> bool {
    token & !TOKEN_ROW_MASK == MEMBER_TOKEN
}

fn row_id(token: u32, kind: u32) -> CliResult<usize> {
    if token & !TOKEN_ROW_MASK != kind || token & TOKEN_ROW_MASK == 0 {
        return Err("invalid metadata token");
    }
    Ok((token & TOKEN_ROW_MASK) as usize)
}

impl<'a> Tables<'a> {
    fn parse(streams: &Streams<'a>) -> CliResult<Self> {
        let bytes = streams.tables;
        let heaps = *bytes.get(6).ok_or("missing compressed tables")?;
        let valid = u64::from_le_bytes(take(bytes, 8)?);
        if valid & POINTER_TABLES != 0 {
            return Err("indirect metadata tables are unsupported");
        }
        let mut cursor = 24;
        let mut rows = [0usize; 64];
        for (i, count) in rows.iter_mut().enumerate() {
            if valid & (1u64 << i) != 0 {
                *count = dword(bytes, cursor)? as usize;
                cursor += 4;
            }
        }
        if heaps & EXTRA_DATA != 0 {
            cursor += 4;
        }
        if [
            METHOD_DEF,
            TYPE_DEF,
            FIELD,
            FIELD_RVA,
            CLASS_LAYOUT,
            MANIFEST_RESOURCE,
        ]
        .iter()
        .any(|&id| rows[id] > MAX_ROWS)
        {
            return Err("too many rows for the bounded runtime");
        }
        let width = |wide| if wide { 4usize } else { 2 };
        let string = width(heaps & WIDE_STRINGS != 0);
        let guid = width(heaps & WIDE_GUIDS != 0);
        let blob = width(heaps & WIDE_BLOBS != 0);
        let simple = |id: usize| width(rows[id] > u16::MAX as usize);
        let coded = |tags: u32, ids: &[usize]| {
            width(ids.iter().any(|&id| rows[id] >= (1usize << (16 - tags))))
        };
        let scope = coded(2, &[MODULE, MODULE_REF, ASSEMBLY_REF, TYPE_REF]);
        let type_ref = coded(2, &[TYPE_DEF, TYPE_REF, TYPE_SPEC]);
        let parent = coded(3, &[TYPE_DEF, TYPE_REF, MODULE_REF, METHOD_DEF, TYPE_SPEC]);
        let method_ref = coded(1, &[METHOD_DEF, MEMBER_REF]);
        let implementation = coded(2, &[FILE, ASSEMBLY_REF, EXPORTED_TYPE]);
        let custom = coded(
            5,
            &[
                6, 4, 1, 2, 8, 9, 10, 0, 14, 23, 20, 17, 26, 27, 32, 35, 38, 39, 40, 42, 44, 43,
            ],
        );
        // Table order and column sizes follow ECMA-335 II.22. A zero width denotes a rejected pointer table.
        let widths = [
            2 + string + 3 * guid,                                          // Module
            scope + 2 * string,                                             // TypeRef
            4 + 2 * string + type_ref + simple(FIELD) + simple(METHOD_DEF), // TypeDef
            0,
            2 + string + blob, // FieldPtr, Field
            0,
            8 + string + blob + simple(PARAM), // MethodPtr, MethodDef
            0,
            4 + string,                                          // ParamPtr, Param
            simple(TYPE_DEF) + type_ref,                         // InterfaceImpl
            parent + string + blob,                              // MemberRef
            2 + coded(2, &[FIELD, PARAM, 23]) + blob,            // Constant
            custom + coded(3, &[METHOD_DEF, MEMBER_REF]) + blob, // CustomAttribute
            coded(1, &[FIELD, PARAM]) + blob,                    // FieldMarshal
            2 + coded(2, &[TYPE_DEF, METHOD_DEF, 32]) + blob,    // DeclSecurity
            6 + simple(TYPE_DEF),                                // ClassLayout
            4 + simple(FIELD),                                   // FieldLayout
            blob,                                                // StandAloneSig
            simple(TYPE_DEF) + simple(20),                       // EventMap
            0,
            2 + string + type_ref,         // EventPtr, Event
            simple(TYPE_DEF) + simple(23), // PropertyMap
            0,
            2 + string + blob,                            // PropertyPtr, Property
            2 + simple(METHOD_DEF) + coded(1, &[20, 23]), // MethodSemantics
            simple(TYPE_DEF) + 2 * method_ref,            // MethodImpl
            string,                                       // ModuleRef
            blob,                                         // TypeSpec
            2 + coded(1, &[FIELD, METHOD_DEF]) + string + simple(MODULE_REF), // ImplMap
            4 + simple(FIELD),                            // FieldRVA
            8,
            4,                      // ENCLog, ENCMap
            16 + blob + 2 * string, // Assembly
            4,
            12,                                             // AssemblyProcessor, AssemblyOS
            12 + 2 * blob + 2 * string,                     // AssemblyRef
            4 + simple(ASSEMBLY_REF),                       // AssemblyRefProcessor
            12 + simple(ASSEMBLY_REF),                      // AssemblyRefOS
            4 + string + blob,                              // File
            8 + string * 2 + implementation,                // ExportedType
            8 + string + implementation,                    // ManifestResource
            2 * simple(TYPE_DEF),                           // NestedClass
            4 + coded(1, &[TYPE_DEF, METHOD_DEF]) + string, // GenericParam
            method_ref + blob,                              // MethodSpec
        ];
        let mut tables = [Table::default(); METHOD_SPEC + 1];
        for (id, width) in widths.into_iter().enumerate() {
            let size = rows[id].checked_mul(width).ok_or("invalid table size")?;
            let data = bytes
                .get(cursor..)
                .and_then(|tail| tail.get(..size))
                .ok_or("truncated metadata table")?;
            tables[id] = Table { bytes: data, width };
            cursor += size;
        }
        let mut result = Self {
            tables,
            strings: streams.strings,
            user_strings: streams.user_strings,
            blobs: streams.blobs,
            string_width: string,
            blob_width: blob,
            field_width: simple(FIELD),
            method_width: simple(METHOD_DEF),
            scope_width: scope,
            parent_width: parent,
            method_ref_width: method_ref,
            forwarded_width: coded(1, &[FIELD, METHOD_DEF]),
            module_ref_width: simple(MODULE_REF),
            types: Vec::new(),
        };
        result.parse_types()?;
        Ok(result)
    }

    fn parse_types(&mut self) -> CliResult<()> {
        let mut method_end = self.tables[METHOD_DEF].len() + 1;
        let mut field_end = self.tables[FIELD].len() + 1;
        let types = self.tables[TYPE_DEF];
        for id in (1..=types.len()).rev() {
            let row = types.row(id)?;
            let method_offset = types.width - self.method_width;
            let fields = index(row, method_offset - self.field_width, self.field_width)?;
            let methods = index(row, method_offset, self.method_width)?;
            if !(1..=method_end).contains(&methods) || !(1..=field_end).contains(&fields) {
                return Err("invalid type member list");
            }
            let mut initializer = None;
            for method in methods..method_end {
                let row = self.tables[METHOD_DEF].row(method)?;
                if self.name(row, 8)? == ".cctor"
                    && initializer.replace(METHOD_TOKEN | method as u32).is_some()
                {
                    return Err("duplicate type initializer");
                }
            }
            self.types.push(TypeDef {
                methods: methods..method_end,
                fields: fields..field_end,
                initializer,
            });
            method_end = methods;
            field_end = fields;
        }
        if method_end != 1 || field_end != 1 || self.name(types.row(1)?, 4)? != "<Module>" {
            return Err("missing module type or owner");
        }
        self.types.reverse();
        Ok(())
    }

    fn name(&self, row: &[u8], offset: usize) -> CliResult<&'a str> {
        let start = index(row, offset, self.string_width)?;
        let rest = self.strings.get(start..).ok_or("invalid string index")?;
        let end = rest
            .iter()
            .take(MAX_NAME)
            .position(|&b| b == 0)
            .ok_or("unterminated name")?;
        from_utf8(&rest[..end]).map_err(|_| "invalid UTF-8 name")
    }

    fn signature(&self, row: &[u8], offset: usize) -> CliResult<&'a [u8]> {
        let at = index(row, offset, self.blob_width)?;
        Ok(blob(self.blobs.get(at..).ok_or("invalid signature index")?)?.0)
    }

    pub fn local_signature(&self, token: u32) -> CliResult<&'a [u8]> {
        let id = row_id(token, (STANDALONE_SIG as u32) << TOKEN_SHIFT)?;
        self.signature(self.tables[STANDALONE_SIG].row(id)?, 0)
    }

    pub fn check_catch_type(&self, token: u32) -> CliResult<()> {
        let table = (token >> TOKEN_SHIFT) as usize;
        if !matches!(table, TYPE_DEF | TYPE_REF | TYPE_SPEC) {
            return Err("invalid exception type");
        }
        self.tables[table].row((token & TOKEN_ROW_MASK) as usize)?;
        Ok(())
    }

    pub fn check_type(&self, coded: usize) -> CliResult<()> {
        let table = match coded & 3 {
            0 => TYPE_DEF,
            1 => TYPE_REF,
            2 => TYPE_SPEC,
            _ => return Err("invalid TypeDefOrRef"),
        };
        self.tables[table].row(coded >> 2)?;
        Ok(())
    }

    pub fn initializer(&self, owner: usize) -> Option<u32> {
        self.types.get(owner)?.initializer
    }

    pub fn import(&self, token: u32) -> CliResult<Option<Import<'a>>> {
        const MAX_IMPORTS: usize = 256;
        const PRESERVE_SIG: u16 = 0x80;
        const CALL_CONV_WINAPI: u16 = 0x100;
        let id = row_id(token, METHOD_TOKEN)?;
        let method = self.tables[METHOD_DEF].row(id)?;
        let flags = word(method, 6)?;
        if flags & PINVOKE_IMPL == 0 {
            return Ok(None);
        }
        let imports = self.tables[IMPL_MAP];
        if flags & (STATIC | ABSTRACT) != STATIC
            || dword(method, 0)? != 0
            || word(method, 4)? != PRESERVE_SIG
            || imports.len() > MAX_IMPORTS
        {
            return Err("unsupported P/Invoke declaration");
        }
        let mut result = None;
        for row in imports.bytes.chunks_exact(imports.width) {
            let forwarded = index(row, 2, self.forwarded_width)?;
            if forwarded != (id << 1) | 1 {
                continue;
            }
            if word(row, 0)? != CALL_CONV_WINAPI || result.is_some() {
                return Err("invalid or unsupported import mapping");
            }
            let name_at = 2 + self.forwarded_width;
            let module = index(row, name_at + self.string_width, self.module_ref_width)?;
            result = Some(Import {
                library: self.name(self.tables[MODULE_REF].row(module)?, 0)?,
                name: self.name(row, name_at)?,
                signature: self.signature(method, 8 + self.string_width)?,
                owner: self.types.partition_point(|t| t.methods.end <= id),
            });
        }
        result.map(Some).ok_or("missing import mapping")
    }

    pub fn method(&self, token: u32) -> CliResult<Method<'a>> {
        let method = self.definition(token)?;
        if method.signature.first() != Some(&0) {
            return Err("expected a static managed IL method");
        }
        Ok(method)
    }

    pub fn definition(&self, token: u32) -> CliResult<Method<'a>> {
        self.method_definition(token, false)
    }

    pub fn local_spec(&self, token: u32) -> CliResult<Option<(u32, &'a [u8])>> {
        let row = self.tables[METHOD_SPEC].row(row_id(token, METHOD_SPEC_TOKEN)?)?;
        let target = index(row, 0, self.method_ref_width)?;
        if target & 1 != 0 {
            return Ok(None);
        }
        if target >> 1 > TOKEN_ROW_MASK as usize {
            return Err("invalid MethodSpec target");
        }
        let [INSTANTIATION, 1, ty @ ..] = self.signature(row, self.method_ref_width)? else {
            return Err("expected one generic method argument");
        };
        Ok(Some((METHOD_TOKEN | (target >> 1) as u32, ty)))
    }

    pub fn method_definition(&self, token: u32, generic: bool) -> CliResult<Method<'a>> {
        let id = row_id(token, METHOD_TOKEN)?;
        let row = self.tables[METHOD_DEF].row(id)?;
        let flags = word(row, 6)?;
        let signature = self.signature(row, 8 + self.string_width)?;
        let mut convention = if flags & STATIC == 0 { INSTANCE } else { 0 };
        if generic {
            convention |= GENERIC_METHOD;
            if signature.get(1) != Some(&1) {
                return Err("invalid generic arity");
            }
        }
        if flags & (ABSTRACT | PINVOKE_IMPL) != 0
            || word(row, 4)? & (CODE_TYPE_MASK | UNMANAGED) != 0
            || signature.first() != Some(&convention)
        {
            return Err("expected a managed IL method");
        }
        Ok(Method {
            rva: dword(row, 0)?,
            name: self.name(row, 8)?,
            signature,
            owner: self.types.partition_point(|t| t.methods.end <= id),
        })
    }

    pub fn class_name(&self, owner: usize) -> CliResult<(&'a str, &'a str)> {
        let row = self.tables[TYPE_DEF].row(owner + 1)?;
        Ok((self.name(row, 4 + self.string_width)?, self.name(row, 4)?))
    }

    pub fn derives_from_stream(&self, owner: usize) -> CliResult<bool> {
        const ABSTRACT_OR_INTERFACE: u32 = 0xa0;
        let row = self.tables[TYPE_DEF].row(owner + 1)?;
        let start = 4 + 2 * self.string_width;
        let end = row.len() - self.method_width - self.field_width;
        let base = index(row, start, end - start)?;
        if owner == 0 || dword(row, 0)? & ABSTRACT_OR_INTERFACE != 0 || base & 3 != 1 {
            return Err("unsupported managed base type");
        }
        match self.external_type(base >> 2)? {
            ("System", "Object") => Ok(false),
            ("System.IO", "Stream") => Ok(true),
            _ => Err("unsupported managed base type"),
        }
    }

    pub fn field(&self, token: u32) -> CliResult<Field<'a>> {
        self.field_kind(token, true)
    }

    pub fn field_kind(&self, token: u32, is_static: bool) -> CliResult<Field<'a>> {
        let id = row_id(token, FIELD_TOKEN)?;
        let row = self.tables[FIELD].row(id)?;
        if (word(row, 0)? & STATIC != 0) != is_static {
            return Err("field storage class mismatch");
        }
        Ok(Field {
            owner: self.types.partition_point(|t| t.fields.end <= id),
            signature: self.signature(row, 2 + self.string_width)?,
        })
    }

    // FieldRVA has no size column. The declared field type bounds the bytes
    // that RuntimeHelpers.InitializeArray may copy, even inside a larger map.
    pub fn field_data(&self, token: u32) -> CliResult<(u32, usize)> {
        const HAS_FIELD_RVA: u16 = 0x100;
        let id = row_id(token, FIELD_TOKEN)?;
        let field = self.field(token)?;
        if word(self.tables[FIELD].row(id)?, 0)? & HAS_FIELD_RVA == 0 {
            return Err("field has no initial data");
        }
        let size = match field.signature {
            [FIELD_SIGNATURE, 4 | 5] => 1,
            [FIELD_SIGNATURE, 6 | 7] => 2,
            [FIELD_SIGNATURE, 8 | 9] => 4,
            [FIELD_SIGNATURE, 10 | 11] => 8,
            [FIELD_SIGNATURE, VALUE_TYPE, ty @ ..] => {
                let (coded, tail) = compressed(ty)?;
                if !tail.is_empty() || coded & 3 != 0 {
                    return Err("expected a local value type");
                }
                self.layout_size(coded >> 2)?
            }
            _ => return Err("unsupported field initializer"),
        };
        let table = self.tables[FIELD_RVA];
        for row in table.bytes.chunks_exact(table.width) {
            if index(row, 4, self.field_width)? == id {
                return Ok((dword(row, 0)?, size));
            }
        }
        Err("missing FieldRVA")
    }

    fn layout_size(&self, id: usize) -> CliResult<usize> {
        let ty = self.tables[TYPE_DEF].row(id)?;
        let extends = 4 + 2 * self.string_width;
        let width = ty.len() - extends - self.field_width - self.method_width;
        let parent = index(ty, extends, width)?;
        if parent & 3 != 1
            || self.external_type(parent >> 2)? != ("System", "ValueType")
            || !self.types[id - 1].fields.is_empty()
        {
            return Err("expected an opaque value type");
        }
        let table = self.tables[CLASS_LAYOUT];
        for row in table.bytes.chunks_exact(table.width) {
            if index(row, 6, table.width - 6)? == id {
                return Ok(dword(row, 2)? as usize);
            }
        }
        Err("missing ClassLayout")
    }

    pub fn resource_names(&self) -> CliResult<Vec<&'a str>> {
        let table = self.tables[MANIFEST_RESOURCE];
        table
            .bytes
            .chunks_exact(table.width)
            .map(|row| self.name(row, 8))
            .collect()
    }

    pub fn is_type_definition(&self, token: u32) -> bool {
        row_id(token, (TYPE_DEF as u32) << TOKEN_SHIFT).is_ok_and(|id| id <= self.types.len())
    }

    pub fn local_class(&self, ty: &[u8]) -> CliResult<Option<usize>> {
        let (coded, tail) = compressed(ty)?;
        if !tail.is_empty() || coded & 3 != 0 {
            return Ok(None);
        }
        self.check_type(coded)?;
        Ok(Some((coded >> 2) - 1))
    }

    pub fn int_enum(&self, coded: usize) -> CliResult<bool> {
        if coded & 3 != 0 {
            return Ok(false);
        }
        let id = coded >> 2;
        let row = self.tables[TYPE_DEF].row(id)?;
        let start = 4 + 2 * self.string_width;
        let end = row.len() - self.method_width - self.field_width;
        let base = index(row, start, end - start)?;
        if base & 3 != 1 || self.external_type(base >> 2)? != ("System", "Enum") {
            return Ok(false);
        }
        let fields = &self.types[id - 1].fields;
        if fields.is_empty() {
            return Ok(false);
        }
        let field = self.tables[FIELD].row(fields.start)?;
        Ok(self.name(field, 2)? == "value__"
            && self.signature(field, 2 + self.string_width)? == [FIELD_SIGNATURE, ELEMENT_TYPE_I4])
    }

    pub fn skip_types<'s>(&self, mut data: &'s [u8], mut count: usize) -> CliResult<&'s [u8]> {
        for _ in 0..MAX_TYPE_NODES {
            if count == 0 {
                return Ok(data);
            }
            let (&element, rest) = data.split_first().ok_or("truncated type")?;
            data = rest;
            count -= 1;
            match element {
                VALUE_TYPE | CLASS => {
                    let (coded, tail) = compressed(data)?;
                    self.check_type(coded)?;
                    data = tail;
                }
                ARRAY => count += 1,
                GENERIC => {
                    let [CLASS, owner @ ..] = data else {
                        return Err("expected generic class");
                    };
                    let (coded, args) = compressed(owner)?;
                    self.check_type(coded)?;
                    let (arity, tail) = compressed(args)?;
                    if arity == 0 || arity > MAX_GENERIC_ARITY {
                        return Err("unsupported generic arity");
                    }
                    count += arity;
                    data = tail;
                }
                ELEMENT_TYPE_BOOLEAN..=ELEMENT_TYPE_STRING | OBJECT => {}
                _ => return Err("unsupported generic argument"),
            }
        }
        Err("managed type complexity limit")
    }

    pub fn type_spec(&self, token: u32) -> CliResult<&'a [u8]> {
        let row = self.tables[TYPE_SPEC].row(row_id(token, (TYPE_SPEC as u32) << TOKEN_SHIFT)?)?;
        self.signature(row, 0)
    }

    pub fn nullable_u32(&self, token: u32) -> CliResult<()> {
        let row = self.tables[TYPE_SPEC].row(row_id(token, (TYPE_SPEC as u32) << TOKEN_SHIFT)?)?;
        let [GENERIC, VALUE_TYPE, owner @ ..] = self.signature(row, 0)? else {
            return Err("expected generic value type");
        };
        if self.class_prefix(owner, "System", "Nullable`1")? != [1, 9] {
            return Err("unsupported Nullable type");
        }
        Ok(())
    }

    pub fn assembly_display_name(&self) -> CliResult<String> {
        let row = self.tables[ASSEMBLY].row(1)?;
        if !self
            .name(row, 16 + self.blob_width + self.string_width)?
            .is_empty()
        {
            return Err("unsupported assembly identity");
        }
        display_name(
            self.assembly_name()?,
            &row[4..12],
            public_key_token(self.signature(row, 16)?, true)?,
        )
    }

    pub fn resource_offset(&self, name: &str) -> CliResult<Option<u32>> {
        let table = self.tables[MANIFEST_RESOURCE];
        for row in table.bytes.chunks_exact(table.width) {
            if self.name(row, 8)? == name {
                if row[8 + self.string_width..].iter().any(|&byte| byte != 0) {
                    return Err("external manifest resource");
                }
                return Ok(Some(dword(row, 0)?));
            }
        }
        Ok(None)
    }

    pub fn string(&self, token: u32) -> CliResult<&'a [u8]> {
        let offset = row_id(token, USER_STRING_TOKEN)?;
        let (data, _) = blob(
            self.user_strings
                .get(offset..)
                .ok_or("invalid user string")?,
        )?;
        let (_, text) = data.split_last().ok_or("missing user string terminator")?;
        if text.len() > MAX_STRING_BYTES || !text.len().is_multiple_of(2) {
            return Err("unsupported user string length");
        }
        Ok(text)
    }

    pub fn external_member(&self, token: u32) -> CliResult<ExternalMember<'a>> {
        let row = self.tables[MEMBER_REF].row(row_id(token, MEMBER_TOKEN)?)?;
        let parent = index(row, 0, self.parent_width)?;
        if parent & 7 != 1 {
            return Err("unsupported assembly reference");
        }
        let ty = self.tables[TYPE_REF].row(parent >> 3)?;
        let scope = index(ty, 0, self.scope_width)?;
        if scope & 3 != 2 {
            return Err("unsupported type scope");
        }
        let reference = self.tables[ASSEMBLY_REF].row(scope >> 2)?;
        let name_offset = 12 + self.blob_width;
        let assembly = self.name(reference, name_offset)?;
        if assembly.is_empty()
            || !assembly
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            || assembly.starts_with('.')
            || assembly.ends_with('.')
            || !self
                .name(reference, name_offset + self.string_width)?
                .is_empty()
        {
            return Err("unsupported assembly identity");
        }
        const ASSEMBLY_PUBLIC_KEY: u32 = 1;
        let full_key = dword(reference, 8)? & ASSEMBLY_PUBLIC_KEY != 0;
        Ok(ExternalMember {
            assembly,
            key_token: public_key_token(self.signature(reference, 12)?, full_key)?,

            version: &reference[..8],
            namespace: self.name(ty, self.scope_width + self.string_width)?,
            class: self.name(ty, self.scope_width)?,
            name: self.name(row, self.parent_width)?,
            signature: self.signature(row, self.parent_width + self.string_width)?,
        })
    }

    pub fn assembly_name(&self) -> CliResult<&'a str> {
        self.name(self.tables[ASSEMBLY].row(1)?, 16 + self.blob_width)
    }

    pub fn require_identity(&self, call: &ExternalMember<'_>) -> CliResult<()> {
        let assembly = self.tables[ASSEMBLY].row(1)?;
        let name = 16 + self.blob_width;
        if self.tables[ASSEMBLY].len() != 1
            || !self
                .name(assembly, name)?
                .eq_ignore_ascii_case(call.assembly)
            || &assembly[4..12] != call.version
            || !self.name(assembly, name + self.string_width)?.is_empty()
            || public_key_token(self.signature(assembly, 16)?, true)? != call.key_token
        {
            return Err("assembly identity mismatch");
        }
        Ok(())
    }

    // Coded type references are local to each metadata stream. Compare named
    // types at equivalent positions, including arguments of generic types.
    fn signature_matches(&self, left: &[u8], caller: &Tables<'_>, right: &[u8]) -> CliResult<bool> {
        let ([conv, n, aa @ ..], [other, m, bb @ ..]) = (left, right) else {
            return Err("short method signature");
        };
        if conv != other || n != m {
            return Ok(false);
        }
        let (mut a, mut b) = (aa, bb);
        let mut remaining = *n as usize + 1;
        while remaining > 0 {
            let (Some((&ty, aa)), Some((&kind, bb))) = (a.split_first(), b.split_first()) else {
                return Err("missing parameter type");
            };
            if ty != kind {
                return Ok(false);
            }
            a = aa;
            b = bb;
            match ty {
                ELEMENT_TYPE_PTR | ELEMENT_TYPE_BYREF | ARRAY => continue,
                VALUE_TYPE | CLASS | GENERIC => {
                    if ty == GENERIC {
                        let (Some((&k, r)), Some((&other, s))) = (a.split_first(), b.split_first())
                        else {
                            return Err("missing generic type");
                        };
                        if k != other || !matches!(k, VALUE_TYPE | CLASS) {
                            return Ok(false);
                        }
                        a = r;
                        b = s;
                    }
                    let (l, r) = compressed(a)?;
                    let (m, s) = compressed(b)?;
                    if l & 3 != 1
                        || m & 3 != 1
                        || self.external_type(l >> 2)? != caller.external_type(m >> 2)?
                    {
                        return Ok(false);
                    }
                    a = r;
                    b = s;
                    if ty == GENERIC {
                        let (n, r) = compressed(a)?;
                        let (m, s) = compressed(b)?;
                        if n != m || n == 0 || n > MAX_GENERIC_ARITY {
                            return Ok(false);
                        }
                        remaining += n;
                        a = r;
                        b = s;
                    }
                }
                ELEMENT_TYPE_VOID..=ELEMENT_TYPE_STRING
                | ELEMENT_TYPE_I
                | ELEMENT_TYPE_U
                | OBJECT => {}
                _ => return Ok(false),
            }
            remaining -= 1;
        }
        Ok(a.is_empty() && b.is_empty())
    }

    pub fn resolve_method(&self, caller: &Tables<'_>, call: &ExternalMember<'_>) -> CliResult<u32> {
        const PUBLIC_TYPE: u32 = 1;
        const VISIBILITY_MASK: u32 = 7;
        const PUBLIC_METHOD: u16 = 6;
        const ACCESS_MASK: u16 = 7;
        for (i, ty) in self.types.iter().enumerate().skip(1) {
            let row = self.tables[TYPE_DEF].row(i + 1)?;
            if dword(row, 0)? & VISIBILITY_MASK != PUBLIC_TYPE
                || self.name(row, 4)? != call.class
                || self.name(row, 4 + self.string_width)? != call.namespace
            {
                continue;
            }
            for id in ty.methods.clone() {
                let row = self.tables[METHOD_DEF].row(id)?;
                if word(row, 6)? & ACCESS_MASK == PUBLIC_METHOD
                    && self.name(row, 8)? == call.name
                    && self.signature_matches(
                        self.signature(row, 8 + self.string_width)?,
                        caller,
                        call.signature,
                    )?
                {
                    return Ok(METHOD_TOKEN | id as u32);
                }
            }
        }
        Err("no matching public method")
    }

    pub fn member(&self, token: u32) -> CliResult<Member<'a>> {
        let row = self.tables[MEMBER_REF].row(row_id(token, MEMBER_TOKEN)?)?;
        let parent = index(row, 0, self.parent_width)?;
        let (type_id, parameters) = match parent & 7 {
            1 => (parent >> 3, &[][..]), // TypeRef
            4 => {
                let spec = self.tables[TYPE_SPEC].row(parent >> 3)?;
                let [GENERIC, kind @ (CLASS | VALUE_TYPE), rest @ ..] = self.signature(spec, 0)?
                else {
                    return Err("unsupported generic type");
                };
                let (coded, args) = compressed(rest)?;
                if coded & 3 != 1 {
                    return Err("unsupported generic owner");
                }
                if *kind == VALUE_TYPE
                    && self.external_type(coded >> 2)? != ("System", "Nullable`1")
                {
                    return Err("unsupported generic value type");
                }
                (coded >> 2, args)
            }
            _ => return Err("unsupported MemberRef parent"),
        };
        let (namespace, class) = self.external_type(type_id)?;
        Ok(Member {
            namespace,
            class,
            name: self.name(row, self.parent_width)?,
            signature: self.signature(row, self.parent_width + self.string_width)?,
            parameters,
        })
    }

    pub fn method_spec(&self, token: u32) -> CliResult<(Member<'a>, &'a [u8])> {
        let row = self.tables[METHOD_SPEC].row(row_id(token, METHOD_SPEC_TOKEN)?)?;
        let method = index(row, 0, self.method_ref_width)?;
        if method & 1 == 0 || method >> 1 > TOKEN_ROW_MASK as usize {
            return Err("unsupported MethodSpec target");
        }
        let member = self.member(MEMBER_TOKEN | (method >> 1) as u32)?;
        Ok((member, self.signature(row, self.method_ref_width)?))
    }

    pub fn class_prefix<'s>(
        &self,
        encoded: &'s [u8],
        namespace: &str,
        class: &str,
    ) -> CliResult<&'s [u8]> {
        let (coded, tail) = compressed(encoded)?;
        if coded & 3 != 1 || self.external_type(coded >> 2)? != (namespace, class) {
            return Err("unexpected framework class");
        }
        Ok(tail)
    }

    pub fn require_class(&self, encoded: &[u8], namespace: &str, class: &str) -> CliResult<()> {
        if !self.class_prefix(encoded, namespace, class)?.is_empty() {
            return Err("trailing type signature data");
        }
        Ok(())
    }

    pub fn require_byte_array(&self, token: u32) -> CliResult<()> {
        const BYTE_ARRAY: &[u8] = &[ARRAY, ELEMENT_TYPE_U1];
        let row = self.tables[TYPE_SPEC].row(row_id(token, (TYPE_SPEC as u32) << TOKEN_SHIFT)?)?;
        if self.signature(row, 0)? != BYTE_ARRAY {
            return Err("expected byte array type");
        }
        Ok(())
    }

    pub fn require_type_ref(&self, token: u32, namespace: &str, class: &str) -> CliResult<()> {
        let id = row_id(token, (TYPE_REF as u32) << TOKEN_SHIFT)?;
        if self.external_type(id)? != (namespace, class) {
            return Err("unexpected framework type");
        }
        Ok(())
    }

    pub fn external_type(&self, type_id: usize) -> CliResult<(&'a str, &'a str)> {
        let ty = self.tables[TYPE_REF].row(type_id)?;
        let scope = index(ty, 0, self.scope_width)?;
        if scope & 3 != 2 {
            return Err("expected external type");
        }
        let assembly = self.tables[ASSEMBLY_REF].row(scope >> 2)?;
        let assembly_name = self.name(assembly, 12 + self.blob_width)?;
        let namespace = self.name(ty, self.scope_width + self.string_width)?;
        let class = self.name(ty, self.scope_width)?;
        if namespace == "System.Linq" && class == "Enumerable" {
            return match assembly_name {
                "System.Core" | "System.Linq" => Ok((namespace, class)),
                _ => Err("unsupported assembly reference"),
            };
        }
        if !matches!(
            assembly_name,
            "mscorlib"
                | "System.Core"
                | "System"
                | "System.Runtime"
                | "System.Collections"
                | "System.Windows.Forms"
                | "System.IO"
                | "System.IO.FileSystem"
                | "System.Text.Encoding"
                | "System.Threading"
                | "System.Diagnostics.TraceSource"
        ) {
            return Err("unsupported assembly reference");
        }
        Ok((namespace, class))
    }
}
