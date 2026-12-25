use std::collections::{BTreeMap, VecDeque, btree_map::Entry};
use std::error::Error;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Cursor, ErrorKind, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
use std::{env, fs, io};

use super::HandleManagement;
use crate::emu::Emu;
use crate::emu::object_handle::windows_path::WindowsPath;
use crate::winapi::common::files::cleanup::CreatedEntries;
use crate::winapi::common::modules::main_module_path;
use crate::windows::constants::errors::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION,
    ERROR_NOT_LOCKED,
};
use crate::windows::constants::files::*;

pub use crate::windows::constants::files::{
    CREATE_ALWAYS, CREATE_NEW, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TEMPORARY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_OVERLAPPED, FILE_FLAG_POSIX_SEMANTICS, FILE_FLAG_RANDOM_ACCESS,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_FLAG_WRITE_THROUGH, OPEN_ALWAYS, OPEN_EXISTING,
    TRUNCATE_EXISTING,
};
pub use crate::windows::constants::process::INVALID_HANDLE_VALUE;
pub use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE,
};

use ahash::{AHashMap, HashSet, HashSetExt};
use dunce::canonicalize;
use soft_canonicalize::soft_canonicalize;

/// Prefer the native lookup. On case-sensitive hosts, use a stable spelling if several entries match.
fn host_entry(parent: &Path, name: &OsStr) -> io::Result<PathBuf> {
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(_) => return Ok(path),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(path),
        Err(error) => return Err(error),
    };
    let mut best = None;
    for entry in entries {
        let spelling = entry?.file_name();
        if spelling.eq_ignore_ascii_case(name) && best.as_ref().is_none_or(|old| &spelling < old) {
            best = Some(spelling);
        }
    }
    Ok(best.map_or(path, |spelling| parent.join(spelling)))
}

impl Emu {
    pub(crate) fn guest_file_metadata(&self, name: &str) -> io::Result<fs::Metadata> {
        let fs = self
            .windows_file_system
            .as_ref()
            .ok_or(ErrorKind::NotFound)?;
        let guest = WindowsPath::from_string(name);
        let path = fs
            .translate(&guest)
            .map_err(|error| io::Error::other(error.to_string()))?;
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let parent = fs
                    .translate(&guest.parent())
                    .map_err(|error| io::Error::other(error.to_string()))?;
                if parent.is_dir() {
                    Err(error)
                } else {
                    Err(ErrorKind::NotADirectory.into())
                }
            }
            result => result,
        }
    }

    /// Resolve the parent in the guest jail and keep the leaf as a directory entry.
    pub(crate) fn guest_operation_path(&self, name: &str, write: bool) -> io::Result<PathBuf> {
        let fs = self
            .windows_file_system
            .as_ref()
            .ok_or(ErrorKind::NotFound)?;
        let guest = WindowsPath::from_string(name);
        let leaf = guest
            .leaf()
            .filter(|s| !s.is_empty())
            .ok_or(ErrorKind::PermissionDenied)?;
        if !write {
            return fs
                .translate(&guest)
                .map_err(|e| io::Error::other(e.to_string()));
        }
        if !guest.is_absolute()
            || fs.root().as_os_str().is_empty()
            || fs.mappings.contains_key(&guest)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let parent = fs.rooted_path(&guest.parent())?;
        let parent = fs::canonicalize(parent).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                io::Error::from(ErrorKind::NotADirectory)
            } else {
                e
            }
        })?;
        let root = fs::canonicalize(fs.root())?;
        if !parent.starts_with(&root) || !parent.is_dir() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        // Windows opens DOS device names and alternate streams outside ordinary directory-entry semantics.
        let stem = leaf
            .split('.')
            .next()
            .unwrap_or(leaf)
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if device
            || leaf.ends_with([' ', '.'])
            || leaf.contains([':', '/', '\\'])
            || Path::new(leaf).components().count() != 1
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        host_entry(&parent, OsStr::new(leaf))
    }

    /// Enumerate guest-visible entries, including individually mapped files whose
    /// parent need not exist on the host. A mapping takes precedence over the jail.
    pub(crate) fn guest_directory_entries(
        &self,
        name: &str,
    ) -> io::Result<Vec<(String, fs::Metadata)>> {
        let fs = self
            .windows_file_system
            .as_ref()
            .ok_or(ErrorKind::NotFound)?;
        let guest = WindowsPath::from_string(name);
        let directory = fs
            .translate(&guest)
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut entries = BTreeMap::new();
        fs.access_mapped_entries(&guest, |path, backing| {
            if let Some(name) = path.leaf()
                && let Ok(metadata) = fs::symlink_metadata(backing)
            {
                entries.insert(name.to_lowercase(), (name.to_owned(), metadata));
            }
        });
        match directory.read_dir() {
            Ok(children) => {
                for item in children {
                    let item = item?;
                    if let Some(name) = item.file_name().to_str()
                        && let Entry::Vacant(slot) = entries.entry(name.to_lowercase())
                    {
                        slot.insert((name.to_owned(), fs::symlink_metadata(item.path())?));
                    }
                }
                if name.trim_end_matches('\\').len() > 2 {
                    for (leaf, path) in [(".", guest.clone()), ("..", guest.parent())] {
                        if let Ok(meta) = self.guest_file_metadata(&path.to_string()) {
                            entries.insert(leaf.to_owned(), (leaf.to_owned(), meta));
                        }
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound && !entries.is_empty() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(ErrorKind::NotADirectory.into());
            }
            Err(error) => return Err(error),
        }
        Ok(entries.into_values().collect())
    }

    /// Attach a Windows guest root to this emulator. Restoring a snapshot needs a fresh attachment.
    pub fn init_file_system<P: AsRef<Path>>(&mut self, file_root: Option<P>) -> io::Result<()> {
        self.init_file_system_with_mappings(file_root, Vec::new())
    }

    /// Default file system for an emulation: the `file_root` jail plus the main
    /// image visible at the guest path its loader entry reports, so code that
    /// opens its own module file (GetModuleFileName + CreateFile) reads the real
    /// bytes. Call after the binary is loaded.
    pub fn init_guest_file_system(&mut self) -> io::Result<()> {
        let mut mappings = Vec::new();
        if !self.cfg.filename.is_empty() {
            let guest = main_module_path(self);
            let host = canonicalize(&self.cfg.filename)?;
            let guest = WindowsPath::from_path(&guest).map_err(io::Error::other)?;
            mappings.push((guest, host));
        }
        self.init_file_system_with_mappings(None as Option<PathBuf>, mappings)
    }

    /// Exact mappings expose read-only files, including the main image, outside the writable guest root.
    pub fn init_file_system_with_mappings<P: AsRef<Path>>(
        &mut self,
        file_root: Option<P>,
        mappings: Vec<(WindowsPath, PathBuf)>,
    ) -> io::Result<()> {
        if self.windows_file_system.is_some() {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "guest filesystem already initialized",
            ));
        }
        let path = file_root
            .as_ref()
            .map(AsRef::as_ref)
            .unwrap_or_else(|| Path::new("file_root"));
        if path.as_os_str().is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let root = if path.is_absolute() {
            path.to_owned()
        } else {
            env::current_exe()?
                .parent()
                .ok_or_else(|| io::Error::other("missing executable directory"))?
                .join(path)
        };
        fs::create_dir_all(&root)?;
        let mut fs = FileSystem::new(&root)?;
        for (guest, host) in mappings {
            if !guest.is_absolute() {
                return Err(ErrorKind::InvalidInput.into());
            }
            let source = canonicalize(host)?;
            if !source.is_file() {
                return Err(ErrorKind::InvalidInput.into());
            }
            fs.map(guest, source);
        }
        self.windows_file_system = Some(fs);
        Ok(())
    }
}

enum FileBacking {
    Host(File),
    Guest(Cursor<Vec<u8>>),
    Null,
}

// Represents the state and metadata associated with a Windows file handle
pub struct FileHandle {
    locks: Vec<RangeLock>,
    pub(crate) posix_delete_pending: bool,
    // --- Core File/Directory Info ---
    name: String,  // Original name used to open the handle
    path: PathBuf, // Resolved path
    is_dir: bool,  // Whether this handle represents a directory
    // --- Rust File/ReadDir Objects ---
    file: Option<FileBacking>,
    // --- WinAPI Handle State ---
    access_mode: u32,          // Access flags (e.g., GENERIC_READ, GENERIC_WRITE)
    creation_disposition: u32, // How the file was opened (CREATE_ALWAYS, OPEN_EXISTING, etc.)
    flags_and_attributes: u32, // File attributes and flags (FILE_ATTRIBUTE_HIDDEN, FILE_FLAG_SEQUENTIAL_SCAN, etc.)
    // --- File Position and State ---
    file_position: u64, // Current position in the file (for seeking/reading/writing)
    // Duplicated handles share the enumeration cursor, including its exhausted state.
    pub(crate) directory_filter: Option<String>,
    pub(crate) directory_entries: Option<VecDeque<(String, fs::Metadata)>>,
    // --- Sharing and Security (Simplified for Emulation) ---
    sharing_mode: u32, // Sharing flags (FILE_SHARE_READ, FILE_SHARE_WRITE, etc.)
    // --- Additional State ---
    is_valid: bool, // Whether the handle is considered valid (e.g., not closed)
    is_eof: bool,   // End-of-file flag
    // --- Example: Potential for caching or other emulation-specific data ---
    // cache: Option<SomeCacheType>,
    pub file_size: u64,
}

#[derive(Debug)]
struct RangeLock {
    range: Range<u64>,
    exclusive: bool,
}

impl HandleManagement {
    // Duplicates refer to one open file. Reopening its path creates a different lock owner.
    fn has_conflicting_lock(
        &self,
        owner: usize,
        file: &FileHandle,
        range: Range<u64>,
        conflicts: impl Fn(bool, bool) -> bool,
    ) -> bool {
        self.open_files.iter().any(|(key, open)| {
            let other = &open.file;
            if other.locks.is_empty() || (key != owner && !file.same_file(other)) {
                return false;
            }
            other.locks.iter().any(|lock| {
                lock.range.start < range.end
                    && range.start < lock.range.end
                    && conflicts(key == owner, lock.exclusive)
            })
        })
    }

    pub(crate) fn change_file_lock(
        &mut self,
        handle: u64,
        range: Range<u64>,
        exclusive: bool,
        unlock: bool,
    ) -> Result<(), u64> {
        let owner = self.file_object(handle).ok_or(ERROR_INVALID_HANDLE)?;
        let file = &self.open_files.get(owner).ok_or(ERROR_INVALID_HANDLE)?.file;
        if file.is_dir
            || file.is_null_device()
            || file.access_mode
                & (GENERIC_READ | GENERIC_WRITE | GENERIC_ALL | FILE_READ_DATA | FILE_WRITE_DATA)
                == 0
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        if !unlock
            && self.has_conflicting_lock(owner, file, range.clone(), |same, held_exclusive| {
                exclusive || (!same && held_exclusive)
            })
        {
            return Err(ERROR_LOCK_VIOLATION);
        }
        let locks = &mut self
            .open_files
            .get_mut(owner)
            .ok_or(ERROR_INVALID_HANDLE)?
            .file
            .locks;
        if unlock {
            let index = locks
                .iter()
                .position(|lock| lock.range == range)
                .ok_or(ERROR_NOT_LOCKED)?;
            locks.remove(index);
        } else {
            locks.push(RangeLock { range, exclusive });
        }
        Ok(())
    }

    pub(crate) fn check_file_locks(
        &self,
        handle: u64,
        offset: Option<u64>,
        size: usize,
        write: bool,
    ) -> Result<(), u64> {
        if size == 0 {
            return Ok(());
        }
        let Some(owner) = self.file_object(handle) else {
            return Ok(());
        };
        let file = &self.open_files.get(owner).ok_or(ERROR_INVALID_HANDLE)?.file;
        let start = offset.unwrap_or(file.get_position());
        let end = start
            .checked_add(size as u64)
            .ok_or(ERROR_INVALID_PARAMETER)?;
        if self.has_conflicting_lock(owner, file, start..end, |same, exclusive| {
            if exclusive { !same } else { write }
        }) {
            return Err(ERROR_LOCK_VIOLATION);
        }
        Ok(())
    }
}

impl FileHandle {
    fn same_file(&self, other: &Self) -> bool {
        if self.path.as_os_str().is_empty() {
            other.path.as_os_str().is_empty() && self.name.eq_ignore_ascii_case(&other.name)
        } else {
            self.path == other.path
        }
    }

    // Creates a new FileHandle instance based on a Windows path and parameters
    // This would typically be called from an emulated CreateFile function
    pub fn new(
        emu: &Emu,
        name: String,
        access_mode: u32,
        creation_disposition: u32,
        flags_and_attributes: u32,
        sharing_mode: u32,
    ) -> Result<FileHandle, Box<dyn Error>> {
        Self::open(
            emu,
            name,
            access_mode,
            creation_disposition,
            flags_and_attributes,
            sharing_mode,
        )
        .map(|(file, _)| file)
    }

    pub(crate) fn open(
        emu: &Emu,
        name: String,
        access_mode: u32,
        creation_disposition: u32,
        flags_and_attributes: u32,
        sharing_mode: u32,
    ) -> Result<(Self, bool), Box<dyn Error>> {
        let windows_path = WindowsPath::from_path(&name)?;
        let fs = emu
            .windows_file_system
            .as_ref()
            .ok_or_else(|| io::Error::from(ErrorKind::NotFound))?;
        if fs.mappings.contains_key(&windows_path) {
            const MAPPED_ACCESS: u32 =
                GENERIC_READ | GENERIC_EXECUTE | FILE_GENERIC_READ | FILE_EXECUTE;
            if access_mode & !MAPPED_ACCESS != 0
                || creation_disposition as usize != OPEN_EXISTING
                || flags_and_attributes as usize & FILE_FLAG_DELETE_ON_CLOSE != 0
            {
                return Err(io::Error::from(ErrorKind::PermissionDenied).into());
            }
        }
        let resolved_path = fs.translate(&windows_path)?;

        // Reading is always allowed on the host side; writing needs a write
        // access right or a disposition that creates or truncates.
        const WRITE_ACCESS: u32 = GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA | FILE_APPEND_DATA;
        let allow_directory = flags_and_attributes as usize & FILE_FLAG_BACKUP_SEMANTICS != 0
            && creation_disposition as usize == OPEN_EXISTING;
        let mut options = File::options();
        #[cfg(windows)]
        if allow_directory {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS as u32);
        }
        options.read(true).write(
            access_mode & WRITE_ACCESS != 0
                || matches!(
                    creation_disposition as usize,
                    CREATE_NEW | CREATE_ALWAYS | OPEN_ALWAYS | TRUNCATE_EXISTING
                ),
        );
        #[cfg(windows)]
        if access_mode & FILE_WRITE_ATTRIBUTES != 0
            && access_mode & WRITE_ACCESS == 0
            && creation_disposition as usize == OPEN_EXISTING
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(access_mode);
        }
        let reports_existing = match creation_disposition as usize {
            CREATE_ALWAYS | OPEN_ALWAYS => true,
            CREATE_NEW | OPEN_EXISTING | TRUNCATE_EXISTING => false,
            _ => {
                return Err(Box::new(io::Error::new(
                    ErrorKind::InvalidInput,
                    "Unknown or unsupported access mode",
                )));
            }
        };
        let mut opened_existing = false;
        let opened = if reports_existing {
            match options.clone().create_new(true).open(&resolved_path) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    opened_existing = true;
                    options
                        .truncate(creation_disposition as usize == CREATE_ALWAYS)
                        .open(&resolved_path)
                }
                result => result,
            }
        } else {
            options
                .create_new(creation_disposition as usize == CREATE_NEW)
                .truncate(creation_disposition as usize == TRUNCATE_EXISTING)
                .open(&resolved_path)
        };
        let opened_file = opened.map_err(|error| {
            if error.kind() == ErrorKind::NotFound
                && resolved_path.parent().is_some_and(|p| !p.is_dir())
            {
                io::Error::from(ErrorKind::NotADirectory)
            } else {
                error
            }
        })?;

        let metadata = opened_file.metadata()?;
        let is_dir = metadata.is_dir();
        if is_dir && !allow_directory {
            return Err(io::Error::from(ErrorKind::PermissionDenied).into());
        }
        let file = Some(FileBacking::Host(opened_file));
        let file_size = metadata.len();
        Ok((
            FileHandle {
                name,
                path: resolved_path,
                is_dir,
                file,
                access_mode,
                creation_disposition,
                flags_and_attributes,
                locks: Vec::new(),
                posix_delete_pending: false,
                file_position: 0,
                directory_filter: None,
                directory_entries: None,
                sharing_mode,
                is_valid: true, // Assume valid upon creation
                is_eof: false,  // Assume not at EOF initially
                file_size,
            },
            opened_existing,
        ))
    }

    pub(crate) fn from_guest_bytes(
        name: String,
        bytes: Vec<u8>,
        access_mode: u32,
        flags_and_attributes: u32,
        sharing_mode: u32,
    ) -> Self {
        let size = bytes.len() as u64;
        Self::virtual_file(
            name,
            FileBacking::Guest(Cursor::new(bytes)),
            size,
            access_mode,
            flags_and_attributes,
            sharing_mode,
        )
    }

    pub(crate) fn null_device(name: String, access: u32, attributes: u32, share: u32) -> Self {
        Self::virtual_file(name, FileBacking::Null, 0, access, attributes, share)
    }

    pub(super) fn null_parameters(&self) -> Option<(u32, u32, u32)> {
        self.is_null_device().then_some((
            self.access_mode,
            self.flags_and_attributes,
            self.sharing_mode,
        ))
    }

    pub(crate) fn is_null_device(&self) -> bool {
        matches!(self.file, Some(FileBacking::Null))
    }

    fn virtual_file(
        name: String,
        backing: FileBacking,
        size: u64,
        access_mode: u32,
        flags_and_attributes: u32,
        sharing_mode: u32,
    ) -> Self {
        Self {
            name,
            path: PathBuf::new(),
            is_dir: false,
            file_size: size,
            file: Some(backing),
            access_mode,
            creation_disposition: OPEN_EXISTING as u32,
            flags_and_attributes,
            locks: Vec::new(),
            posix_delete_pending: false,
            file_position: 0,
            directory_filter: None,
            directory_entries: None,
            sharing_mode,
            is_valid: true,
            is_eof: false,
        }
    }

    /// Read backing bytes without changing the guest file position.
    pub fn mapping_bytes(&self, size: usize) -> io::Result<Vec<u8>> {
        if self.is_null_device() {
            return Err(ErrorKind::Unsupported.into());
        }
        if !self.is_valid || self.is_dir {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid file handle",
            ));
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(io::Error::other)?;
        bytes.resize(size, 0);
        if let Some(FileBacking::Guest(cursor)) = &self.file {
            let source = cursor.get_ref();
            let count = bytes.len().min(source.len());
            bytes[..count].copy_from_slice(&source[..count]);
            return Ok(bytes);
        }
        let mut file = self.open_file()?.try_clone()?;
        let position = self.file_position;
        file.seek(SeekFrom::Start(0))?;
        let result: io::Result<()> = (|| {
            let mut read = 0;
            while read < size {
                let n = file.read(&mut bytes[read..])?;
                if n == 0 {
                    break;
                }
                read += n;
            }
            Ok(())
        })();
        let restore = file.seek(SeekFrom::Start(position));
        result?;
        restore?;
        Ok(bytes)
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize, io::Error> {
        self.require_access(GENERIC_READ | GENERIC_ALL | FILE_READ_DATA)?;
        if !self.is_valid {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Invalid handle or operation for directory",
            ));
        }
        let bytes_read = match &mut self.file {
            Some(FileBacking::Host(file)) => file.read(buffer)?,
            Some(FileBacking::Guest(file)) => file.read(buffer)?,
            Some(FileBacking::Null) => 0,
            None => return Err(ErrorKind::InvalidInput.into()),
        };
        self.file_position += bytes_read as u64;
        self.is_eof = self.file_position >= self.file_size && bytes_read == 0;
        Ok(bytes_read)
    }

    pub fn write(&mut self, buffer: &[u8]) -> Result<usize, io::Error> {
        self.require_access(GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA)?;
        if !self.is_valid || self.is_dir {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Invalid handle or operation for directory",
            ));
        }
        if self.is_null_device() {
            return Ok(buffer.len());
        }
        if let Some(FileBacking::Host(ref mut f)) = self.file {
            let bytes_written = f.write(buffer)?;
            self.file_position += bytes_written as u64;
            self.file_size = self.file_size.max(self.file_position);
            self.is_eof = false; // Writing typically means not at EOF
            Ok(bytes_written)
        } else {
            Err(io::Error::new(
                ErrorKind::InvalidInput,
                "No file object associated",
            ))
        }
    }

    pub fn seek(&mut self, pos: SeekFrom) -> Result<u64, io::Error> {
        if !self.is_valid || self.is_dir {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Invalid handle or operation for directory",
            ));
        }
        let new_pos = match &mut self.file {
            Some(FileBacking::Host(file)) => file.seek(pos)?,
            Some(FileBacking::Guest(file)) => file.seek(pos)?,
            Some(FileBacking::Null) => return Err(ErrorKind::Unsupported.into()),
            None => return Err(ErrorKind::InvalidInput.into()),
        };
        self.file_position = new_pos;
        self.is_eof = false;
        Ok(new_pos)
    }

    pub fn close(&mut self) {
        // Release resources
        self.file.take(); // Drops the File, closing it
        self.is_valid = false;
        // Other cleanup if necessary
    }

    pub(crate) fn open_file(&self) -> io::Result<&File> {
        match &self.file {
            Some(FileBacking::Host(file)) if self.is_valid => Ok(file),
            Some(FileBacking::Guest(_) | FileBacking::Null) => Err(ErrorKind::Unsupported.into()),
            _ => Err(ErrorKind::InvalidInput.into()),
        }
    }

    pub(crate) fn require_directory_read(&self) -> io::Result<()> {
        if !self.is_dir {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.require_access(GENERIC_READ | GENERIC_ALL | FILE_LIST_DIRECTORY)
    }

    pub(crate) fn require_access(&self, access: u32) -> io::Result<()> {
        if self.access_mode & access == 0 {
            Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "File access was not granted",
            ))
        } else {
            Ok(())
        }
    }

    pub fn flush(&self) -> io::Result<()> {
        self.require_access(GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA)?;
        self.open_file()?.sync_all()
    }

    pub fn set_end_of_file(&mut self) -> io::Result<()> {
        self.set_length(self.file_position)
    }

    pub(crate) fn set_length(&mut self, length: u64) -> io::Result<()> {
        self.require_access(GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA)?;
        self.open_file()?.set_len(length)?;
        self.file_size = length;
        self.is_eof = self.file_position >= length;
        Ok(())
    }

    pub(crate) fn guest_name(&self) -> &str {
        &self.name
    }

    /// Current size of the file.
    pub fn length(&self) -> io::Result<u64> {
        if self.is_null_device() {
            return Ok(0);
        }
        if let Some(FileBacking::Guest(file)) = &self.file {
            return Ok(file.get_ref().len() as u64);
        }
        Ok(self.open_file()?.metadata()?.len())
    }

    /// Creation, last access and last write time of the file.
    pub fn times(&self) -> io::Result<[SystemTime; 3]> {
        let metadata = self.open_file()?.metadata()?;
        let written = metadata.modified()?;
        // not every host file system records creation and access times
        Ok([
            metadata.created().unwrap_or(written),
            metadata.accessed().unwrap_or(written),
            written,
        ])
    }

    /// Change the file times; None keeps a time. Hosts without a settable
    /// creation time ignore `created`.
    pub fn set_times(
        &self,
        created: Option<SystemTime>,
        accessed: Option<SystemTime>,
        written: Option<SystemTime>,
    ) -> io::Result<()> {
        self.require_access(GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_ATTRIBUTES)?;
        let mut times = fs::FileTimes::new();
        if let Some(time) = accessed {
            times = times.set_accessed(time);
        }
        if let Some(time) = written {
            times = times.set_modified(time);
        }

        #[cfg(target_os = "macos")]
        if let Some(time) = created {
            use std::os::macos::fs::FileTimesExt;
            times = times.set_created(time);
        }

        #[cfg(windows)]
        if let Some(time) = created {
            use std::os::windows::fs::FileTimesExt;
            times = times.set_created(time);
        }

        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = created;
        self.open_file()?.set_times(times)
    }

    // Getter methods
    pub fn is_valid(&self) -> bool {
        self.is_valid
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub fn get_path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn is_overlapped(&self) -> bool {
        self.flags_and_attributes as usize & FILE_FLAG_OVERLAPPED != 0
    }

    pub fn get_position(&self) -> u64 {
        self.file_position
    }

    pub fn is_eof(&self) -> bool {
        self.is_eof
    }

    // Setter for file_position (e.g., from SetFilePointer)
    pub fn set_position(&mut self, pos: u64) {
        let _ = self.seek(SeekFrom::Start(pos));
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GuestFileAttributes {
    pub flags: u32,
    pub changed: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct GuestDacl {
    // A null DACL and a present ACL with zero entries have different semantics.
    pub acl: Option<Vec<u8>>,
    pub protected: bool,
}

#[derive(Debug, Clone)]
pub struct FileSystem {
    root: PathBuf,
    mappings: AHashMap<WindowsPath, PathBuf>,
    // DOS attributes belong to this guest drive, even on hosts without DOS flags.
    attributes: AHashMap<WindowsPath, GuestFileAttributes>,
    dacls: AHashMap<WindowsPath, GuestDacl>,
    pub(crate) created_entries: CreatedEntries,
}

impl FileSystem {
    /// Creates a new FileSystem with the given root directory
    pub fn new<P: AsRef<Path>>(root: P) -> io::Result<Self> {
        let root = canonicalize(root)?;
        if !root.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            root,
            mappings: AHashMap::with_capacity(10),
            attributes: AHashMap::new(),
            dacls: AHashMap::new(),
            created_entries: CreatedEntries::new(),
        })
    }

    pub(crate) fn file_dacl(&self, name: &str) -> Option<&GuestDacl> {
        self.dacls.get(&WindowsPath::from_string(name))
    }

    pub(crate) fn set_file_dacl(&mut self, name: &str, dacl: GuestDacl) {
        self.dacls.insert(WindowsPath::from_string(name), dacl);
    }

    pub(crate) fn remove_file_dacl(&mut self, name: &str) -> Option<GuestDacl> {
        self.dacls.remove(&WindowsPath::from_string(name))
    }

    pub(crate) fn file_attributes(&self, name: &str) -> Option<GuestFileAttributes> {
        self.attributes
            .get(&WindowsPath::from_string(name))
            .copied()
    }

    pub(crate) fn set_file_attributes(
        &mut self,
        name: &str,
        attributes: Option<GuestFileAttributes>,
    ) {
        let path = WindowsPath::from_string(name);
        if let Some(value) = attributes {
            self.attributes.insert(path, value);
        } else {
            self.attributes.remove(&path);
        }
    }

    /// Checks if a path is an escaping relative path (starts with ".." or is empty)
    pub fn is_escaping_relative_path<P: AsRef<Path>>(path: P) -> bool {
        let path = path.as_ref();
        path.as_os_str().is_empty()
            || path
                .components()
                .next()
                .map(|c| c == Component::ParentDir)
                .unwrap_or(false)
    }

    /// Checks if target is a subpath of root
    pub fn is_subpath<P1: AsRef<Path>, P2: AsRef<Path>>(
        normal_root: P1,
        normal_target: P2,
    ) -> bool {
        let normal_root = normal_root.as_ref();
        let normal_target = normal_target.as_ref();

        if let Some(relative_path) = Self::relative(normal_target, normal_root) {
            !Self::is_escaping_relative_path(relative_path)
        } else {
            false
        }
    }

    /// Lists available drives in the filesystem
    pub fn list_drives(&self) -> io::Result<HashSet<char>> {
        let mut drives = HashSet::with_capacity(2);

        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let filename = entry.file_name();

            if let Some(filename_str) = filename.to_str()
                && filename_str.len() == 1
                && let Some(ch) = filename_str.chars().next()
            {
                drives.insert(ch.to_ascii_lowercase());
            }
        }

        Ok(drives)
    }

    /// Translates a WindowsPath to a local filesystem path
    pub fn translate(&self, win_path: &WindowsPath) -> Result<PathBuf, Box<dyn Error>> {
        if !win_path.is_absolute() {
            return Err(format!("Only absolute paths can be translated: {}", win_path).into());
        }

        if let Some(mapped_path) = self.mappings.get(win_path) {
            return Ok(mapped_path.clone());
        }
        Ok(self.rooted_path(win_path)?)
    }

    fn rooted_path(&self, guest: &WindowsPath) -> io::Result<PathBuf> {
        let portable = guest.to_portable_path();
        let mut components = portable.iter();
        let drive = components.next().ok_or(ErrorKind::InvalidInput)?;
        let root = soft_canonicalize(&self.root)?;
        let drive_root = soft_canonicalize(host_entry(&root, drive)?)?;
        if !drive_root.starts_with(&root) {
            return Err(ErrorKind::PermissionDenied.into());
        }

        let mut path = drive_root.clone();
        for name in components {
            path = soft_canonicalize(host_entry(&path, name)?)?;
            if !path.starts_with(&drive_root) {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        Ok(path)
    }

    /// Inspect each guest component before normal path resolution can follow a link.
    pub(crate) fn has_reparse_component(&self, name: &str) -> io::Result<bool> {
        let guest = WindowsPath::from_string(name);
        if self.mappings.contains_key(&guest) {
            // An explicit mapping is a guest file, not a redirect in the guest namespace.
            return Ok(false);
        }
        let mut path = self.root.clone();
        for part in guest.to_portable_path().components() {
            let Component::Normal(name) = part else {
                return Err(ErrorKind::InvalidInput.into());
            };
            path = host_entry(&path, name)?;
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            };
            if metadata.is_symlink() {
                return Ok(true);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Accesses all mapped entries that are children of the given WindowsPath
    pub fn access_mapped_entries<F>(&self, win_path: &WindowsPath, mut accessor: F)
    where
        F: FnMut(&WindowsPath, &PathBuf),
    {
        for (mapped_path, local_path) in &self.mappings {
            if !mapped_path.is_empty() {
                let parent = mapped_path.parent();
                if parent == *win_path {
                    accessor(mapped_path, local_path);
                }
            }
        }
    }

    /// Converts a local path to a WindowsPath relative to the filesystem root
    ///
    /// Given:
    /// - root: `/tmp/vfs`
    /// - local_path: `/tmp/vfs/c/Windows/System32`
    ///
    /// Returns: `c:\Windows\System32`
    pub fn local_to_windows_path<P: AsRef<Path>>(
        &self,
        local_path: P,
    ) -> Result<WindowsPath, Box<dyn Error>> {
        let local_path = local_path.as_ref();

        // Handle empty path
        if local_path.as_os_str().is_empty() {
            return Err("Path is empty".into());
        }

        // Get the absolute path (use soft_canonicalize to resolve symlinks consistently)
        // This is important on macOS where /var is a symlink to /private/var
        let abs_local_path = soft_canonicalize(local_path)?;
        let abs_root = soft_canonicalize(&self.root)?;

        // Strip the root prefix to get the relative path
        let relative = abs_local_path
            .strip_prefix(&abs_root)
            .map_err(|_| format!("Path {:?} is not under root {:?}", abs_local_path, abs_root))?;

        // Get the components of the relative path
        let mut components = relative.components();

        // The first component should be the drive letter
        let drive = components
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .and_then(|s| s.chars().next())
            .ok_or("Path does not contain a drive letter component")?;

        // Validate that the drive is a single alphabetic character
        if !drive.is_ascii_alphabetic() {
            return Err(format!("Invalid drive letter: {}", drive).into());
        }

        // Build the Windows path string from remaining components
        let mut path_str = format!("{}:", drive.to_ascii_lowercase());
        for component in components {
            if let Some(s) = component.as_os_str().to_str() {
                path_str.push('\\');
                path_str.push_str(s);
            }
        }

        // If there are no additional components, add the root slash
        if !path_str.contains('\\') {
            path_str.push('\\');
        }

        Ok(WindowsPath::from_string(&path_str))
    }

    /// Maps a WindowsPath to a local filesystem path
    pub fn map(&mut self, src: WindowsPath, dest: PathBuf) {
        self.mappings.insert(src, dest);
    }

    /// Returns the root path of the filesystem
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn relative<P1: AsRef<Path>, P2: AsRef<Path>>(path: P1, base: P2) -> Option<PathBuf> {
        let path = path.as_ref();
        let base = base.as_ref();

        // Convert both paths to absolute and canonicalize if possible
        let abs_path = soft_canonicalize(path).ok()?;
        let abs_base = soft_canonicalize(base).ok()?;

        // Strip prefix if path starts with base
        if abs_path.starts_with(&abs_base) {
            let remainder = abs_path.strip_prefix(&abs_base).ok()?;
            Some(PathBuf::from(remainder))
        } else {
            // Return the path as-is if it's not under the base
            None
        }
    }
}

pub struct FileSystemBuilder {
    root: Option<PathBuf>,
    initial_mappings: Vec<(WindowsPath, PathBuf)>,
}

impl Default for FileSystemBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystemBuilder {
    pub fn new() -> Self {
        Self {
            root: None,
            initial_mappings: Vec::new(),
        }
    }

    pub fn with_root<P: Into<PathBuf>>(mut self, root: P) -> Self {
        self.root = Some(root.into());
        self
    }

    pub fn with_mapping(mut self, src: WindowsPath, dest: PathBuf) -> Self {
        self.initial_mappings.push((src, dest));
        self
    }

    pub fn build(self) -> io::Result<FileSystem> {
        let root = self
            .root
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Root path not set"))?;

        let mut fs = match FileSystem::new(&root) {
            Ok(fs) => fs,
            Err(err) => {
                log::error!("Failed to initialize filesystem with err: {}", err);
                log::error!(
                    "Please check the file location: {}",
                    root.to_str().unwrap_or("<non-utf8>")
                );
                return Err(err);
            }
        };

        for (src, dest) in self.initial_mappings {
            fs.map(src, dest);
        }

        Ok(fs)
    }
}

#[cfg(test)]
mod tests {
    use super::FileSystem;
    use crate::emu::object_handle::windows_path::WindowsPath;
    use crate::emu32;
    use dunce::canonicalize;
    use std::{fs, io::ErrorKind, path::Path};
    use tempfile::tempdir;

    #[test]
    fn file_system_creation() {
        let temp_dir = tempdir().unwrap();
        let fs = FileSystem::new(temp_dir.path()).unwrap();
        assert!(fs.root().exists());
    }

    #[test]
    fn is_escaping_relative_path() {
        assert!(FileSystem::is_escaping_relative_path(""));
        assert!(FileSystem::is_escaping_relative_path(".."));
        assert!(FileSystem::is_escaping_relative_path("../test"));
        assert!(!FileSystem::is_escaping_relative_path("test"));
        assert!(!FileSystem::is_escaping_relative_path("test/path"));
    }

    #[test]
    fn is_subpath() {
        let base = Path::new("/home/user");
        let sub = Path::new("/home/user/documents");
        let not_sub = Path::new("/home/other");

        assert!(FileSystem::is_subpath(base, sub));
        assert!(!FileSystem::is_subpath(base, not_sub));
    }

    #[test]
    fn mapping() {
        let temp_dir = tempdir().unwrap();
        let mut fs = FileSystem::new(temp_dir.path()).unwrap();

        let win_path = WindowsPath::from_string("C:\\Windows\\System32");
        let local_path = temp_dir.path().join("system32");

        fs.map(win_path.clone(), local_path.clone());

        let translated = fs.translate(&win_path).unwrap();
        assert_eq!(translated, local_path);
    }

    #[test]
    fn local_to_windows_path() {
        let temp_dir = tempdir().unwrap();
        let fs = FileSystem::new(temp_dir.path()).unwrap();

        // Create a test directory structure
        let drive_c = temp_dir.path().join("c");
        fs::create_dir_all(&drive_c).unwrap();
        let windows_dir = drive_c.join("Windows");
        fs::create_dir_all(&windows_dir).unwrap();
        assert!(drive_c.exists());
        assert!(windows_dir.exists());

        let windows_path = fs.local_to_windows_path(&windows_dir);
        assert!(windows_path.is_ok());
        let unpack_windows_path = windows_path.unwrap();
        assert_eq!(unpack_windows_path.get_drive(), Some('c'));
        assert_eq!(unpack_windows_path.leaf(), Some("windows"));
    }

    #[test]
    fn guest_root_is_attached_once_per_instance() {
        let dir = tempdir().unwrap();
        let mut emu = emu32();
        assert_eq!(
            emu.init_file_system(Some("")).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        emu.init_file_system(Some(dir.path())).unwrap();
        assert_eq!(
            emu.windows_file_system.as_ref().unwrap().root(),
            canonicalize(dir.path()).unwrap()
        );
        assert_eq!(
            emu.init_file_system(Some(dir.path())).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
    }
}
