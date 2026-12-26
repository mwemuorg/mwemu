//! Byte arrays in version 2 CLR .resources files. Never deserialize user objects.

use super::{CliResult, take};

const MAGIC: u32 = 0xbeef_cace;
const HEADER_VERSION: u32 = 1;
const RESOURCE_VERSION: u32 = 2;
const BYTE_ARRAY: u32 = 32;
const MAX_ENTRIES: usize = 65_536;
const ALIGNMENT: usize = 8;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> CliResult<&'a [u8]> {
        let (data, tail) = self.0.split_at_checked(n).ok_or("truncated resource set")?;
        self.0 = tail;
        Ok(data)
    }

    fn word(&mut self) -> CliResult<u32> {
        Ok(u32::from_le_bytes(take(self.bytes(size_of::<u32>())?, 0)?))
    }

    fn compact(&mut self) -> CliResult<u32> {
        let mut n = 0;
        for shift in (0..32).step_by(7) {
            let b = self.bytes(1)?[0];
            if shift == 28 && b > 15 {
                break;
            }
            n |= u32::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(n);
            }
        }
        Err("invalid resource length")
    }

    fn name(&mut self) -> CliResult<&'a [u8]> {
        let len = self.compact()? as usize;
        self.bytes(len)
    }
}

pub(super) fn byte_array<'a>(raw: &'a [u8], key: &[u8]) -> CliResult<Option<&'a [u8]>> {
    let mut reader = Reader(raw);
    if reader.word()? != MAGIC || reader.word()? != HEADER_VERSION {
        return Err("unsupported resource header");
    }
    let skip = reader.word()? as usize;
    reader.bytes(skip)?;
    if reader.word()? != RESOURCE_VERSION {
        return Err("unsupported resource version");
    }
    let count = reader.word()? as usize;
    let types = reader.word()? as usize;
    if count > MAX_ENTRIES || types > MAX_ENTRIES {
        return Err("resource table limit");
    }
    for _ in 0..types {
        reader.name()?;
    }
    let pos = raw.len() - reader.0.len();
    reader.bytes(pos.next_multiple_of(ALIGNMENT) - pos)?;
    let table_size = count * size_of::<u32>();
    reader.bytes(table_size)?; // name hashes
    let offsets = reader.bytes(table_size)?;
    let data_offset = reader.word()? as usize;
    let (head, data) = raw
        .split_at_checked(data_offset)
        .ok_or("invalid resource data offset")?;
    let names = head
        .get(raw.len() - reader.0.len()..)
        .ok_or("invalid resource names")?;
    for bytes in offsets.as_chunks::<4>().0 {
        let offset = u32::from_le_bytes(*bytes) as usize;
        let mut item = Reader(names.get(offset..).ok_or("invalid resource name offset")?);
        if item.name()? != key {
            continue;
        }
        let mut value = Reader(
            data.get(item.word()? as usize..)
                .ok_or("invalid resource value offset")?,
        );
        match value.compact()? {
            0 => return Ok(None),
            BYTE_ARRAY => {
                let len = value.word()? as usize;
                return value.bytes(len).map(Some);
            }
            _ => return Err("unsupported resource type"),
        }
    }
    Ok(None)
}
