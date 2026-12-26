//! Managed paths, streams and bounded file output within the Windows guest.

use std::fs;
use std::io::{Cursor, ErrorKind, Read, Seek, SeekFrom, Write};

use flate2::{Decompress, FlushDecompress, Status};
use tempfile::NamedTempFile;

use super::{
    CALL, CALLVIRT, ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_STRING as STRING, ELEMENT_TYPE_SZARRAY as ARRAY, MAX_STRING_UNITS, NEWOBJ,
    ReaderSource, Runtime, Stack, Value, pop,
};
use crate::clr::metadata::Member;
use crate::clr::resources;
use crate::clr::{
    CliResult, ELEMENT_TYPE_I4 as INT, ELEMENT_TYPE_I8 as LONG, ELEMENT_TYPE_U1 as BYTE,
    ELEMENT_TYPE_U2 as WORD, ELEMENT_TYPE_U4 as UINT, ELEMENT_TYPE_VALUETYPE as VALUE_TYPE,
    ELEMENT_TYPE_VOID as VOID, INSTANCE, Image, utf16_units,
};
use crate::emu::Emu;
use crate::emu::object_handle::FileHandle;
use crate::winapi::common::file_names;
use crate::winapi::common::files::cleanup::{
    CreatedEntries, MAX_CREATED_ENTRIES, remove_created_tree,
};
use crate::winapi::common::files::information::path_identity;
use crate::winapi::common::files::search;
use crate::winapi::environment_store::{self, MAX_ENVIRONMENT_STRING};
use crate::winapi::log_api;
use crate::windows::constants::files::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_SHARE_READ, OPEN_EXISTING,
};
use crate::windows::constants::security::GENERIC_READ;

const MAX_FILES: usize = 64;
const MAX_IO_CALLS: usize = 262_144;
const MAX_READ_BYTES: usize = 8 * 1024 * 1024;
const MAX_WRITE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct ManagedIo {
    resources: Vec<Option<Cursor<Vec<u8>>>>,
    buffers: Vec<Option<Cursor<Vec<u8>>>>,
    files: Vec<Option<u32>>,
    directory_calls: usize,
    created: CreatedEntries,
    calls: usize,
    seeks: usize,
    read: usize,
    writes: usize,
    written: usize,
}

impl Drop for Runtime<'_, '_> {
    fn drop(&mut self) {
        // Release live handles even when interpretation stops before a guest finally.
        for handle in self.io.files.iter().flatten() {
            self.emu.handle_management.close_file_handle(*handle);
        }
    }
}

pub(super) fn utf16(raw: &[u8]) -> CliResult<String> {
    String::from_utf16(&utf16_units(raw)?).map_err(|_| "invalid managed UTF-16 text")
}

// GetTempPath does not check whether the directory exists or is writable.
pub(super) fn temp_path(emu: &mut Emu) -> CliResult<Vec<u8>> {
    let environment = environment_store::process(emu);
    let variable = ["TMP", "TEMP", "USERPROFILE"].into_iter().find_map(|name| {
        let key: Vec<_> = name.encode_utf16().collect();
        environment
            .get(&key)
            .filter(|v| !v.is_empty())
            .map(|value| (name, value))
    });
    let (source, raw) = match variable {
        Some((name, value)) if value.len() < MAX_ENVIRONMENT_STRING => (name, value.to_vec()),
        Some(_) => return Err("managed temporary path too long"),
        None => (
            "Windows",
            emu.cfg.windows_directory.encode_utf16().collect(),
        ),
    };
    if raw.contains(&0) {
        return Err("invalid managed temporary path");
    }
    let mut path = file_names::absolute_path(&emu.cfg.cwd_path, raw)
        .map_err(|_| "invalid managed temporary path")?;
    const SEP: u16 = b'\\' as u16;
    if !path.ends_with(&[SEP]) {
        path.push(SEP);
    }
    if path.len() >= MAX_ENVIRONMENT_STRING || path.contains(&0) {
        return Err("invalid managed temporary path");
    }
    log_api!(emu, "Path.GetTempPath source={source} units={}", path.len());
    Ok(path.into_iter().flat_map(u16::to_le_bytes).collect())
}

// Path.Combine joins text. It does not resolve relative components or touch the filesystem.
pub(super) fn combine(left: &[u8], right: &[u8]) -> CliResult<Vec<u8>> {
    let mut left = utf16(left)?;
    let right = utf16(right)?;
    if left
        .chars()
        .chain(right.chars())
        .any(|c| c < ' ' || matches!(c, '"' | '<' | '>' | '|'))
    {
        return Err("invalid managed path character");
    }
    let rooted = right.starts_with(['/', '\\'])
        || matches!(right.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    if left.is_empty() || rooted {
        left = right;
    } else if !right.is_empty() {
        if !left.ends_with(['/', '\\', ':']) {
            left.push('\\');
        }
        left.push_str(&right);
    }
    if left.encode_utf16().count() >= MAX_ENVIRONMENT_STRING {
        return Err("managed path too long");
    }
    Ok(left.encode_utf16().flat_map(u16::to_le_bytes).collect())
}

// GetDirectoryName is lexical. A root has no parent, a bare file has the empty parent.
pub(super) fn directory_name(raw: &[u8]) -> CliResult<Option<Vec<u8>>> {
    let path = utf16(raw)?.replace('/', "\\");
    if path.trim().is_empty()
        || path
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | '"' | '|'))
    {
        return Err("invalid path");
    }
    let root = match path.as_bytes() {
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic() => 3,
        [letter, b':', ..] if letter.is_ascii_alphabetic() => 2,
        [b'\\', b'\\', ..] => return Err("unsupported UNC directory name"),
        [b'\\', ..] => 1,
        _ => 0,
    };
    if path.len() == root {
        return Ok(None);
    }
    let end = path.rfind('\\').unwrap_or(root).max(root);
    let parent = &path[..end];
    Ok(Some(
        parent.encode_utf16().flat_map(u16::to_le_bytes).collect(),
    ))
}

pub(super) fn file_stem(raw: &[u8]) -> CliResult<Vec<u8>> {
    let path = utf16(raw)?;
    if path
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | '"' | '|'))
    {
        return Err("invalid path character");
    }
    let leaf = path.rsplit(['/', '\\', ':']).next().unwrap_or_default();
    let stem = leaf.rsplit_once('.').map_or(leaf, |(stem, _)| stem);
    Ok(stem.encode_utf16().flat_map(u16::to_le_bytes).collect())
}

fn file_name(emu: &Emu, raw: &[u8]) -> CliResult<String> {
    let path = utf16(raw)?;
    if path.is_empty() || path.ends_with(['/', '\\']) || path.contains('\0') {
        return Err("invalid managed file name");
    }
    let (native, leaf) = file_names::native_path(emu, path.encode_utf16().collect())
        .map_err(|_| "invalid managed file path")?;
    let native = String::from_utf16(&native).map_err(|_| "invalid managed file path")?;
    let full = native
        .strip_prefix(r"\??\")
        .ok_or("unsupported file namespace")?;
    let [drive, b':', b'\\', ..] = full.as_bytes() else {
        return Err("expected a guest drive path");
    };
    if !drive.is_ascii_alphabetic() || leaf.is_none() || full[3..].contains(':') {
        return Err("unsupported managed file path");
    }
    Ok(full.to_string())
}

// The guest volume model exposes C: even before its first backing entry exists.
// All remaining components pass through the same jail checks as CreateDirectoryW.
fn guest_directory(
    emu: &Emu,
    raw: &[u8],
    created: &mut CreatedEntries,
    create: bool,
) -> Option<String> {
    const MAX_COMPONENTS: usize = 64;
    let fs = emu.windows_file_system.as_ref()?;
    let name = utf16(raw).ok()?;
    if name.trim().is_empty()
        || name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | '"' | '|' | '*' | '?'))
    {
        return None;
    }
    let full = file_names::absolute_text(emu, &name).ok()?;
    let [drive, b':', b'\\', ..] = full.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic()
        || full[3..].contains(':')
        || full.encode_utf16().count() >= MAX_ENVIRONMENT_STRING
    {
        return None;
    }
    let tail = full[3..].trim_end_matches('\\');
    if tail.split('\\').count() > MAX_COMPONENTS || fs.has_reparse_component(&full).ok()? {
        return None;
    }
    let mut path = full[..3].to_owned();
    match emu.guest_file_metadata(&path) {
        Ok(meta) if meta.is_dir() => {}
        Err(e)
            if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                && drive.eq_ignore_ascii_case(&b'c') =>
        {
            if create {
                fs::create_dir(fs.root().join("c")).ok()?;
            }
        }
        _ => return None,
    }
    for component in tail.split('\\').filter(|s| !s.is_empty()) {
        if !path.ends_with('\\') {
            path.push('\\');
        }
        path.push_str(component);
        if create {
            let entry = emu.guest_operation_path(&path, true).ok()?;
            match fs::create_dir(&entry) {
                Ok(()) => {
                    if created.len() < MAX_CREATED_ENTRIES
                        && let Ok(id) = path_identity(&entry)
                    {
                        created.insert(path.to_lowercase(), id);
                    }
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return None,
            }
        }
        if !emu.guest_file_metadata(&path).ok()?.is_dir() {
            return None;
        }
    }
    Some(path)
}

impl ManagedIo {
    pub(super) fn directory(
        &mut self,
        emu: &Emu,
        path: &[u8],
        create: bool,
    ) -> CliResult<Option<String>> {
        if emu.windows_file_system.is_none() {
            return Err("no guest filesystem");
        }
        if self.directory_calls >= MAX_FILES {
            return Err("managed directory call limit");
        }
        self.directory_calls += 1;
        Ok(guest_directory(emu, path, &mut self.created, create))
    }

    pub(super) fn delete_directory(
        &mut self,
        emu: &mut Emu,
        raw: &[u8],
        recursive: bool,
    ) -> CliResult<()> {
        let directory = self
            .directory(emu, raw, false)?
            .ok_or("missing managed directory")?;
        let count = remove_created_tree(emu, &mut self.created, directory, recursive)?;
        log_api!(
            emu,
            "Directory.Delete recursive={recursive} entries={count}"
        );
        Ok(())
    }

    fn write_all(&mut self, emu: &Emu, raw: &[u8], data: &[u8]) -> CliResult<()> {
        if self.writes >= MAX_FILES || data.len() > MAX_WRITE_BYTES - self.written {
            return Err("managed file output limit");
        }
        let name = file_name(emu, raw)?;
        if name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | '"' | '|' | '*' | '?'))
        {
            return Err("invalid output path character");
        }
        let fs = emu
            .windows_file_system
            .as_ref()
            .ok_or("no guest filesystem")?;
        if fs.has_reparse_component(&name).unwrap_or(true)
            || fs
                .file_attributes(&name)
                .is_some_and(|a| a.flags & FILE_ATTRIBUTE_READONLY as u32 != 0)
        {
            return Err("inaccessible managed output path");
        }
        let target = emu
            .guest_operation_path(&name, true)
            .map_err(|_| "invalid guest output path")?;
        if self.files.iter().flatten().any(|key| {
            emu.handle_management
                .file_handle(u64::from(*key))
                .is_some_and(|f| f.get_path() == target)
        }) {
            return Err("managed output conflicts with open input");
        }
        let replace = match fs::symlink_metadata(&target) {
            Ok(m) if m.is_file() && !m.permissions().readonly() => true,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            _ => return Err("invalid managed output file"),
        };
        // Replace a directory entry inside the jail, never truncate a backing
        // inode that could also be reachable through another hard link.
        let parent = target.parent().ok_or("missing guest output directory")?;
        let mut file = NamedTempFile::new_in(parent).map_err(|_| "guest file creation failed")?;
        file.write_all(data)
            .map_err(|_| "guest file write failed")?;
        if replace {
            file.persist(&target)
        } else {
            file.persist_noclobber(&target)
        }
        .map_err(|_| "guest file publication failed")?;
        let key = name.to_lowercase();
        if (!replace || self.created.remove(&key).is_some())
            && self.created.len() < MAX_CREATED_ENTRIES
            && let Ok(id) = path_identity(&target)
        {
            self.created.insert(key, id);
        }
        self.writes += 1;
        self.written += data.len();
        log_api!(
            emu,
            "File.WriteAllBytes bytes={} replace={replace}",
            data.len()
        );
        Ok(())
    }

    fn open(&mut self, emu: &mut Emu, raw: &[u8]) -> CliResult<usize> {
        if self.files.len() >= MAX_FILES {
            return Err("managed file limit");
        }
        let path = file_name(emu, raw)?;
        let metadata = emu
            .guest_file_metadata(&path)
            .map_err(|_| "guest file unavailable")?;
        if !metadata.is_file() {
            return Err("expected a regular guest file");
        }
        let file = FileHandle::new(
            emu,
            path,
            GENERIC_READ,
            OPEN_EXISTING as u32,
            FILE_ATTRIBUTE_NORMAL as u32,
            FILE_SHARE_READ,
        )
        .map_err(|_| "failed to open guest file")?;
        let size = file.file_size;
        let id = self.files.len();
        self.files
            .push(Some(emu.handle_management.insert_file_handle(file)));
        log_api!(emu, "File.OpenRead stream={id} length={size}");
        Ok(id)
    }

    fn key(&self, id: usize) -> CliResult<u32> {
        self.files
            .get(id)
            .copied()
            .flatten()
            .ok_or("invalid or disposed managed stream")
    }

    fn file<'e>(&self, emu: &'e mut Emu, id: usize) -> CliResult<&'e mut FileHandle> {
        emu.handle_management
            .get_mut_file_handle(self.key(id)?)
            .ok_or("invalid managed file handle")
    }

    fn close(&mut self, emu: &mut Emu, id: usize) -> CliResult<()> {
        let slot = self.files.get_mut(id).ok_or("invalid managed stream")?;
        if let Some(handle) = slot.take()
            && !emu.handle_management.close_file_handle(handle)
        {
            return Err("failed to close managed stream");
        }
        Ok(())
    }

    pub(super) fn bytes_read(&self) -> usize {
        self.read
    }

    fn read_byte(&mut self, emu: &mut Emu, id: ReaderSource) -> CliResult<i32> {
        let mut byte = [0];
        let count = self.fill(emu, id, &mut byte)?;
        Ok(if count == 0 { -1 } else { i32::from(byte[0]) })
    }

    fn fill(&mut self, emu: &mut Emu, source: ReaderSource, bytes: &mut [u8]) -> CliResult<usize> {
        let ReaderSource::File(id) = source else {
            if bytes.len() > MAX_READ_BYTES - self.read {
                return Err("managed read limit");
            }
            let n = self
                .memory(source.stream())?
                .read(bytes)
                .map_err(|_| "invalid reader stream")?;
            self.read += n;
            return Ok(n);
        };
        let key = self.key(id)?;
        let mut done = 0;
        while done < bytes.len() {
            let count = read(emu, key, &mut bytes[done..], &mut self.read)?;
            if count == 0 {
                break;
            }
            done += count;
        }
        Ok(done)
    }

    fn read_string(&mut self, emu: &mut Emu, id: ReaderSource) -> CliResult<Vec<u8>> {
        // BinaryReader prefixes its UTF-8 data with the byte length as a 7-bit Int32.
        let mut length = 0usize;
        for shift in (0..=28).step_by(7) {
            let byte =
                usize::try_from(self.read_byte(emu, id)?).map_err(|_| "missing string length")?;
            if shift == 28 && byte > 7 {
                return Err("negative or malformed string length");
            }
            length |= (byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        if length > 3 * MAX_STRING_UNITS {
            return Err("managed string length limit");
        }
        let mut buffer = vec![0; length];
        if self.fill(emu, id, &mut buffer)? != length {
            return Err("short managed string");
        }
        let value = String::from_utf8_lossy(&buffer);
        log_api!(emu, "BinaryReader.ReadString bytes={length}");
        Ok(value.encode_utf16().flat_map(u16::to_le_bytes).collect())
    }

    fn read_int(&mut self, emu: &mut Emu, id: ReaderSource) -> CliResult<i32> {
        let mut bytes = [0; 4];
        if self.fill(emu, id, &mut bytes)? != bytes.len() {
            return Err("unexpected end of managed stream");
        }
        Ok(i32::from_le_bytes(bytes))
    }
}

fn read(emu: &mut Emu, key: u32, buffer: &mut [u8], total: &mut usize) -> CliResult<usize> {
    if buffer.len() > MAX_READ_BYTES - *total {
        return Err("managed stream read limit");
    }
    emu.handle_management
        .check_file_locks(u64::from(key), None, buffer.len(), false)
        .map_err(|_| "managed stream read blocked by file lock")?;
    let file = emu
        .handle_management
        .get_mut_file_handle(key)
        .ok_or("invalid managed file handle")?;
    let position = file.get_position();
    let count = file
        .read(buffer)
        .map_err(|_| "managed stream read failed")?;
    *total += count;
    if count != 0 && (*total <= 64 || count != buffer.len()) {
        log_api!(
            emu,
            "Stream.Read position={position} requested={} bytes={count}",
            buffer.len()
        );
    }
    Ok(count)
}

impl ManagedIo {
    pub(super) fn read_library(&mut self, emu: &mut Emu, path: &str) -> CliResult<Vec<u8>> {
        let path: Vec<_> = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let id = self.open(emu, &path)?;
        let result = (|| {
            let file = emu
                .handle_management
                .get_mut_file_handle(self.key(id)?)
                .ok_or("missing managed DLL handle")?;
            if file.file_size > (MAX_READ_BYTES - self.read) as u64 {
                return Err("managed DLL size limit");
            }
            let mut bytes = vec![0; file.file_size as usize];
            if self.fill(emu, ReaderSource::File(id), &mut bytes)? != bytes.len() {
                return Err("short managed DLL read");
            }
            Ok(bytes)
        })();
        self.close(emu, id)?;
        result
    }

    pub(super) fn open_resource(
        &mut self,
        emu: &Emu,
        image: Image<'_>,
        offset: u32,
    ) -> CliResult<Value<'static>> {
        if self.resources.len() >= MAX_FILES {
            return Err("managed resource stream limit");
        }
        let bytes = image.resource(emu, offset, MAX_READ_BYTES - self.read)?;
        self.read += bytes.len();
        let id = self.resources.len();
        self.resources.push(Some(Cursor::new(bytes)));
        Ok(Value::Resource(id))
    }

    fn memory(&mut self, stream: Value<'_>) -> CliResult<&mut Cursor<Vec<u8>>> {
        let handle = match stream {
            Value::Resource(id) => self.resources.get_mut(id),
            Value::MemoryStream(id) | Value::Deflate(id) => self.buffers.get_mut(id),
            _ => return Err("expected in-memory stream"),
        };
        handle
            .and_then(Option::as_mut)
            .ok_or("closed managed stream")
    }

    fn buffer(&mut self, data: Vec<u8>) -> CliResult<usize> {
        if self.buffers.len() >= MAX_FILES {
            return Err("managed memory stream limit");
        }
        let id = self.buffers.len();
        self.buffers.push(Some(Cursor::new(data)));
        Ok(id)
    }

    fn write_buffer(&mut self, target: usize, data: &[u8]) -> CliResult<()> {
        if data.len() > MAX_WRITE_BYTES - self.written {
            return Err("managed stream write limit");
        }
        let stream = self.memory(Value::MemoryStream(target))?;
        if stream.position() > stream.get_ref().len() as u64 {
            return Err("unsupported sparse stream write");
        }
        stream
            .write_all(data)
            .map_err(|_| "managed stream write failed")?;
        self.written += data.len();
        Ok(())
    }

    fn copy_to(&mut self, source: Value<'_>, target: usize) -> CliResult<()> {
        if matches!(source, Value::MemoryStream(id) if id == target) {
            return Err("cannot copy a stream into itself");
        }
        let mut chunk = [0; 8192];
        loop {
            let count = self
                .memory(source)?
                .read(&mut chunk)
                .map_err(|_| "stream read failed")?;
            if count == 0 {
                return Ok(());
            }
            self.write_buffer(target, &chunk[..count])?;
        }
    }

    pub(super) fn inflater(&mut self, source: Value<'_>) -> CliResult<usize> {
        self.decompress(source, Wrapper::Zlib)
    }

    fn decompress(&mut self, source: Value<'_>, wrapper: Wrapper) -> CliResult<usize> {
        let limit = MAX_READ_BYTES - self.read;
        let input = self.memory(source)?;
        let bytes = input
            .get_ref()
            .get(input.position() as usize..)
            .ok_or("invalid compressed stream position")?;
        let (output, consumed) = inflate(bytes, limit, wrapper)?;
        input.set_position(input.position() + consumed as u64);
        self.read += output.len();
        self.buffer(output)
    }
}

enum Wrapper {
    Raw,
    Zlib,
}

// Read until the decoder confirms the end marker. A short read alone can
// also mean that a manifest resource ended in the middle of a block.
fn inflate(input: &[u8], limit: usize, wrapper: Wrapper) -> CliResult<(Vec<u8>, usize)> {
    let mut decoder = Decompress::new(matches!(wrapper, Wrapper::Zlib));
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let start = decoder.total_in() as usize;
        let status = decoder
            .decompress(&input[start..], &mut chunk, FlushDecompress::None)
            .map_err(|_| "invalid compressed stream")?;
        let end = decoder.total_in() as usize;
        let count = decoder.total_out() as usize - output.len();
        if count > limit - output.len() {
            return Err("managed decompression limit");
        }
        output.extend_from_slice(&chunk[..count]);
        if status == Status::StreamEnd {
            return Ok((output, end));
        }
        if start == end && count == 0 {
            return Err("truncated compressed stream");
        }
    }
}

impl ReaderSource {
    fn stream(self) -> Value<'static> {
        match self {
            Self::File(id) => Value::File(id),
            Self::Resource(id) => Value::Resource(id),
            Self::Memory(id) => Value::MemoryStream(id),
        }
    }
}

fn reader(value: Value<'_>) -> CliResult<ReaderSource> {
    match value {
        Value::Reader(source) => Ok(source),
        _ => Err("expected a binary reader"),
    }
}

fn stream(value: Value<'_>, class: &str) -> CliResult<usize> {
    match (value, class) {
        (Value::File(id), "FileStream" | "Stream" | "IDisposable")
        | (Value::Buffered(id, _), "BufferedStream" | "Stream" | "IDisposable")
        | (Value::Reader(ReaderSource::File(id)), "BinaryReader" | "IDisposable") => Ok(id),
        _ => Err("invalid managed stream receiver"),
    }
}

impl<'a> Runtime<'_, 'a> {
    pub(super) fn resource_object(&mut self, stack: &mut Stack<'a>) -> CliResult<()> {
        let key = pop(stack)?.text()?;
        let Value::ResourceSet(offset) = pop(stack)? else {
            return Err("expected resource manager");
        };
        let raw = self
            .module
            .image
            .resource(self.emu, offset, MAX_READ_BYTES - self.io.read)?;
        self.io.read += raw.len();
        if let Some(bytes) = resources::byte_array(&raw, key)? {
            let id = self.arrays.allocate(bytes.len())?;
            self.arrays
                .range_mut(id, 0, bytes.len())?
                .copy_from_slice(bytes);
            stack.push(Value::Bytes(id));
        } else {
            stack.push(Value::Null);
        }
        Ok(())
    }

    pub(super) fn get_files(&mut self, stack: &mut Stack<'a>) -> CliResult<()> {
        let pattern = utf16(pop(stack)?.text()?)?;
        let path = utf16(pop(stack)?.text()?)?;
        if path.is_empty() || pattern.is_empty() || pattern.contains(['/', '\\', ':', '\0']) {
            return Err("invalid managed search pattern");
        }
        let prefix = format!("{}\\", path.trim_end_matches(['/', '\\']));
        let entries = self
            .emu
            .guest_directory_entries(&prefix)
            .map_err(|_| "guest directory unavailable")?;
        let mut names = Vec::new();
        for (name, metadata) in entries {
            if metadata.is_file() && search::matches(&pattern, &name, false) {
                let text = format!("{prefix}{name}")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect();
                names.push(self.store_text(text)?);
            }
        }
        stack.push(Value::Strings(self.string_arrays.len()));
        self.string_arrays.push(names);
        Ok(())
    }

    pub(super) fn io_call(
        &mut self,
        opcode: u8,
        member: Member<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        if self.io.calls >= MAX_IO_CALLS {
            return Err("managed stream call limit");
        }
        self.io.calls += 1;
        let class = member.class;
        match (opcode, class, member.name, member.signature) {
            (NEWOBJ, "DeflateStream", ".ctor", [INSTANCE, 2, VOID, CLASS, stream_type @ ..]) => {
                let [VALUE_TYPE, mode @ ..] =
                    self.module
                        .tables
                        .class_prefix(stream_type, "System.IO", "Stream")?
                else {
                    return Err("invalid DeflateStream constructor");
                };
                self.module.tables.require_class(
                    mode,
                    "System.IO.Compression",
                    "CompressionMode",
                )?;
                let (Value::Int(0), source @ (Value::Resource(_) | Value::MemoryStream(_))) =
                    (pop(stack)?, pop(stack)?)
                else {
                    return Err("unsupported compression source or mode");
                };
                let stream = self.io.decompress(source, Wrapper::Raw)?;
                stack.push(Value::Deflate(stream));
            }
            (NEWOBJ, "MemoryStream", ".ctor", [INSTANCE, 1, VOID, ARRAY, BYTE]) => {
                let Value::Bytes(id) = pop(stack)? else {
                    return Err("expected byte array");
                };
                let bytes = self.arrays.bytes(id)?;
                if bytes.len() > MAX_READ_BYTES - self.io.read {
                    return Err("managed stream size limit");
                }
                self.io.read += bytes.len();
                stack.push(Value::MemoryStream(self.io.buffer(bytes.to_vec())?));
            }
            (
                NEWOBJ,
                "FileStream",
                ".ctor",
                [INSTANCE, 4, VOID, STRING, VALUE_TYPE, types @ ..],
            ) => {
                let [VALUE_TYPE, types @ ..] =
                    self.module
                        .tables
                        .class_prefix(types, "System.IO", "FileMode")?
                else {
                    return Err("invalid file mode");
                };
                let [VALUE_TYPE, types @ ..] =
                    self.module
                        .tables
                        .class_prefix(types, "System.IO", "FileAccess")?
                else {
                    return Err("invalid file access");
                };
                self.module
                    .tables
                    .require_class(types, "System.IO", "FileShare")?;
                const OPEN: i32 = 3;
                const READ: i32 = 1;
                if !matches!(
                    (pop(stack)?, pop(stack)?, pop(stack)?),
                    (Value::Int(READ), Value::Int(READ), Value::Int(OPEN))
                ) {
                    return Err("unsupported managed file open mode");
                }
                let path = pop(stack)?.text()?;
                stack.push(Value::File(self.io.open(self.emu, path)?));
            }
            (NEWOBJ, "MemoryStream", ".ctor", [INSTANCE, 0, VOID]) => {
                stack.push(Value::MemoryStream(self.io.buffer(Vec::new())?));
            }
            (CALLVIRT, "Stream" | "MemoryStream", "Flush", [INSTANCE, 0, VOID]) => {
                let receiver = pop(stack)?;
                if !matches!(receiver, Value::MemoryStream(_)) {
                    return Err("unsupported flush receiver");
                }
                self.io
                    .memory(receiver)?
                    .flush()
                    .map_err(|_| "managed stream flush failed")?;
            }
            (CALLVIRT, "Stream", "CopyTo", [INSTANCE, 1, VOID, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "Stream")?;
                let (Value::MemoryStream(dest), src) = (pop(stack)?, pop(stack)?) else {
                    return Err("unsupported CopyTo streams");
                };
                self.io.copy_to(src, dest)?;
            }
            (
                CALLVIRT,
                "Stream" | "MemoryStream",
                "Write",
                [INSTANCE, 3, VOID, ARRAY, BYTE, INT, INT],
            ) => {
                let count = pop(stack)?.integer()? as usize;
                let offset = pop(stack)?.integer()? as usize;
                let (Value::Bytes(array), Value::MemoryStream(target)) = (pop(stack)?, pop(stack)?)
                else {
                    return Err("expected writable memory stream");
                };
                self.io
                    .write_buffer(target, self.arrays.range_mut(array, offset, count)?)?;
            }
            (CALLVIRT, "MemoryStream", "ToArray", [INSTANCE, 0, ARRAY, BYTE]) => {
                let Value::MemoryStream(id) = pop(stack)? else {
                    return Err("expected memory stream");
                };
                let bytes = self.io.memory(Value::MemoryStream(id))?.get_ref();
                let array = self.arrays.allocate(bytes.len())?;
                self.arrays
                    .range_mut(array, 0, bytes.len())?
                    .copy_from_slice(bytes);
                stack.push(Value::Bytes(array));
            }
            (CALL, "File", "WriteAllBytes", [0, 2, VOID, STRING, ARRAY, BYTE]) => {
                let (Value::Bytes(id), Value::Text(path)) = (pop(stack)?, pop(stack)?) else {
                    return Err("expected file name and byte array");
                };
                self.io.write_all(self.emu, path, self.arrays.bytes(id)?)?;
            }
            (CALL, "File", "OpenRead", [0, 1, CLASS, ty @ .., STRING]) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "FileStream")?;
                let Value::Text(path) = pop(stack)? else {
                    return Err("expected file name");
                };
                stack.push(Value::File(self.io.open(self.emu, path)?));
            }
            (NEWOBJ, "BinaryReader", ".ctor", [INSTANCE, 1, VOID, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "Stream")?;
                let source = match pop(stack)? {
                    Value::File(id) => ReaderSource::File(id),
                    Value::Resource(id) => ReaderSource::Resource(id),
                    Value::MemoryStream(id) => ReaderSource::Memory(id),
                    _ => return Err("unsupported reader source"),
                };
                if let ReaderSource::File(id) = source {
                    self.io.key(id)?;
                } else {
                    self.io.memory(source.stream())?;
                }
                stack.push(Value::Reader(source));
            }
            (NEWOBJ, "BufferedStream", ".ctor", [INSTANCE, 2, VOID, CLASS, ty @ .., INT]) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "Stream")?;
                let capacity = pop(stack)?.integer()?;
                let Value::File(id) = pop(stack)? else {
                    return Err("expected file stream");
                };
                if capacity <= 0 {
                    return Err("invalid managed buffer size");
                }
                self.io.key(id)?;
                stack.push(Value::Buffered(id, capacity as usize));
            }
            (CALLVIRT, "BinaryReader", "get_BaseStream", [INSTANCE, 0, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.IO", "Stream")?;
                let source = reader(pop(stack)?)?;
                if let ReaderSource::File(id) = source {
                    self.io.key(id)?;
                } else {
                    self.io.memory(source.stream())?;
                }
                stack.push(source.stream());
            }
            (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream",
                "get_Length" | "get_Position",
                [INSTANCE, 0, LONG],
            ) => {
                let receiver = pop(stack)?;
                if matches!(receiver, Value::Resource(_) | Value::MemoryStream(_)) {
                    let cursor = self.io.memory(receiver)?;
                    let n = if member.name == "get_Length" {
                        cursor.get_ref().len() as u64
                    } else {
                        cursor.position()
                    };
                    stack.push(Value::Long(
                        i64::try_from(n).map_err(|_| "managed stream position overflow")?,
                    ));
                    return Ok(());
                }
                let file = self.io.file(self.emu, stream(receiver, class)?)?;
                let n = if member.name == "get_Length" {
                    file.length()
                        .map_err(|_| "managed stream length unavailable")?
                } else {
                    file.get_position()
                };
                stack.push(Value::Long(
                    i64::try_from(n).map_err(|_| "managed file offset overflow")?,
                ));
            }
            (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream",
                "Seek",
                [INSTANCE, 2, LONG, LONG, VALUE_TYPE, origin_type @ ..],
            ) => {
                self.module
                    .tables
                    .require_class(origin_type, "System.IO", "SeekOrigin")?;
                let origin = pop(stack)?.integer()?;
                let Value::Long(offset) = pop(stack)? else {
                    return Err("expected Int64 offset");
                };
                let receiver = pop(stack)?;
                if matches!(receiver, Value::MemoryStream(_) | Value::Resource(_)) {
                    let cursor = self.io.memory(receiver)?;
                    let from = match origin {
                        0 => SeekFrom::Start(
                            u64::try_from(offset).map_err(|_| "negative managed seek")?,
                        ),
                        1 => SeekFrom::Current(offset),
                        2 => SeekFrom::End(offset),
                        _ => return Err("invalid managed seek origin"),
                    };
                    let pos = cursor.seek(from).map_err(|_| "invalid managed seek")?;
                    if pos > i32::MAX as u64 {
                        return Err("managed stream position overflow");
                    }
                    stack.push(Value::Long(pos as i64));
                    return Ok(());
                }
                let id = stream(receiver, class)?;
                let file = self.io.file(self.emu, id)?;
                let base = match origin {
                    0 => 0,
                    1 => file.get_position(),
                    2 => file
                        .length()
                        .map_err(|_| "managed stream length unavailable")?,
                    _ => return Err("invalid managed seek origin"),
                };
                let position = i64::try_from(base)
                    .ok()
                    .and_then(|b| b.checked_add(offset))
                    .filter(|&p| p >= 0)
                    .ok_or("invalid managed seek position")?;
                file.seek(SeekFrom::Start(position as u64))
                    .map_err(|_| "managed stream seek failed")?;
                stack.push(Value::Long(position));
                self.io.seeks += 1;
                if self.io.seeks <= 16 || self.io.seeks.is_power_of_two() {
                    let emu = &*self.emu;
                    log_api!(
                        emu,
                        "Stream.Seek origin={origin} offset={offset} position={position}"
                    );
                }
            }
            (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream",
                "set_Position",
                [INSTANCE, 1, VOID, LONG],
            ) => {
                let Value::Long(position) = pop(stack)? else {
                    return Err("expected Int64 position");
                };
                let offset =
                    u64::try_from(position).map_err(|_| "negative managed stream position")?;
                let receiver = pop(stack)?;
                if matches!(receiver, Value::MemoryStream(_) | Value::Resource(_)) {
                    self.io.memory(receiver)?.set_position(offset);
                    return Ok(());
                }
                self.io
                    .file(self.emu, stream(receiver, class)?)?
                    .seek(SeekFrom::Start(offset))
                    .map_err(|_| "managed stream seek failed")?;
            }
            (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream",
                "Read",
                [INSTANCE, 3, INT, ARRAY, BYTE, INT, INT],
            ) => {
                let count = pop(stack)?.integer()? as usize;
                let offset = pop(stack)?.integer()? as usize;
                let Value::Bytes(array) = pop(stack)? else {
                    return Err("expected managed byte buffer");
                };
                let receiver = pop(stack)?;
                // A fresh BufferedStream delegates full-buffer reads directly. Smaller
                // reads need read-ahead state shared with subsequent operations.
                if let Value::Buffered(_, capacity) = receiver
                    && count < capacity
                {
                    return Err("buffered read-ahead is unsupported");
                }
                let buffer = self.arrays.range_mut(array, offset, count)?;
                if matches!(
                    receiver,
                    Value::MemoryStream(_) | Value::Resource(_) | Value::Deflate(_)
                ) {
                    let n = self
                        .io
                        .memory(receiver)?
                        .read(buffer)
                        .map_err(|_| "stream read failed")?;
                    stack.push(Value::Int(n as i32));
                    return Ok(());
                }
                let id = stream(receiver, class)?;
                let n = read(self.emu, self.io.key(id)?, buffer, &mut self.io.read)?;
                stack.push(Value::Int(n as i32));
            }
            (CALLVIRT, "Stream" | "FileStream", "ReadByte", [INSTANCE, 0, INT]) => {
                let Value::File(id) = pop(stack)? else {
                    return Err("expected file stream");
                };
                stack.push(Value::Int(
                    self.io.read_byte(self.emu, ReaderSource::File(id))?,
                ));
            }
            (CALLVIRT, "BinaryReader", "ReadBytes", [INSTANCE, 1, ARRAY, BYTE, INT]) => {
                let count =
                    usize::try_from(pop(stack)?.integer()?).map_err(|_| "negative read count")?;
                let id = reader(pop(stack)?)?;
                let array = self.arrays.allocate(count)?;
                let raw = self.arrays.range_mut(array, 0, count)?;
                let n = self.io.fill(self.emu, id, raw)?;
                self.arrays.truncate(array, n)?;
                stack.push(Value::Bytes(array));
                let emu = &*self.emu;
                log_api!(emu, "BinaryReader.ReadBytes requested={count} bytes={n}");
            }
            (CALLVIRT, "BinaryReader", "ReadString", [INSTANCE, 0, STRING]) => {
                let id = reader(pop(stack)?)?;
                let text = self.io.read_string(self.emu, id)?;
                stack.push(Value::Text(self.store_text(text)?));
            }
            (CALLVIRT, "BinaryReader", "ReadUInt16", [INSTANCE, 0, WORD]) => {
                let id = reader(pop(stack)?)?;
                let mut bytes = [0; size_of::<u16>()];
                if self.io.fill(self.emu, id, &mut bytes)? != bytes.len() {
                    return Err("short UInt16 read");
                }
                stack.push(Value::Int(u16::from_le_bytes(bytes) as i32));
            }
            (CALLVIRT, "BinaryReader", "ReadUInt32", [INSTANCE, 0, UINT])
            | (CALLVIRT, "BinaryReader", "ReadInt32", [INSTANCE, 0, INT]) => {
                let id = reader(pop(stack)?)?;
                stack.push(Value::Int(self.io.read_int(self.emu, id)?));
            }
            (CALLVIRT, "BinaryReader", "ReadInt64", [INSTANCE, 0, LONG]) => {
                let mut bytes = [0; size_of::<i64>()];
                if self.io.fill(self.emu, reader(pop(stack)?)?, &mut bytes)? != bytes.len() {
                    return Err("short Int64 read");
                }
                stack.push(Value::Long(i64::from_le_bytes(bytes)));
            }
            (CALLVIRT, "BinaryReader", "ReadBoolean", [INSTANCE, 0, BOOL]) => {
                let n = self.io.read_byte(self.emu, reader(pop(stack)?)?)?;
                if n < 0 {
                    return Err("unexpected end of managed stream");
                }
                stack.push(Value::Int(i32::from(n != 0)));
            }
            (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream" | "BinaryReader" | "IDisposable",
                "Dispose",
                [INSTANCE, 0, VOID],
            )
            | (
                CALLVIRT,
                "Stream" | "FileStream" | "BufferedStream" | "BinaryReader",
                "Close",
                [INSTANCE, 0, VOID],
            ) => match (pop(stack)?, class) {
                (Value::Reader(ReaderSource::Resource(id)), "BinaryReader" | "IDisposable") => {
                    self.io.resources[id] = None
                }
                (Value::Reader(ReaderSource::Memory(id)), "BinaryReader" | "IDisposable") => {
                    self.io.buffers[id] = None
                }
                (Value::Resource(id), "Stream" | "IDisposable") => self.io.resources[id] = None,
                (Value::MemoryStream(id) | Value::Deflate(id), "Stream" | "IDisposable") => {
                    self.io.buffers[id] = None
                }
                (value, _) => self.io.close(self.emu, stream(value, class)?)?,
            },
            (CALL, "Encoding", "get_ASCII", [0, 0, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.Text", "Encoding")?;
                stack.push(Value::Ascii);
            }
            (CALL, "Encoding", "get_Unicode", [0, 0, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.Text", "Encoding")?;
                stack.push(Value::Unicode);
            }
            (CALL, "Encoding", "get_UTF8", [0, 0, CLASS, ty @ ..]) => {
                self.module
                    .tables
                    .require_class(ty, "System.Text", "Encoding")?;
                stack.push(Value::Utf8);
            }
            (CALLVIRT, "Encoding", "GetBytes", [INSTANCE, 1, ARRAY, BYTE, STRING]) => {
                let Value::Text(raw) = pop(stack)? else {
                    return Err("expected managed string");
                };
                let utf8;
                let bytes = match pop(stack)? {
                    Value::Unicode => raw,
                    Value::Ascii => {
                        utf8 = utf16(raw)?
                            .chars()
                            .map(|ch| if ch.is_ascii() { ch } else { '?' })
                            .collect::<String>();
                        utf8.as_bytes()
                    }
                    Value::Utf8 => {
                        utf8 = utf16(raw)?;
                        utf8.as_bytes()
                    }
                    _ => return Err("expected text encoding"),
                };
                let id = self.arrays.allocate(bytes.len())?;
                self.arrays
                    .range_mut(id, 0, bytes.len())?
                    .copy_from_slice(bytes);
                stack.push(Value::Bytes(id));
            }
            _ => {
                let emu = &*self.emu;
                log_api!(
                    emu,
                    "unsupported managed method={}.{}::{}",
                    member.namespace,
                    class,
                    member.name
                );
                return Err("unsupported managed stream method");
            }
        }
        Ok(())
    }
}
