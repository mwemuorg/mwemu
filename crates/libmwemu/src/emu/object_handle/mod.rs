use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use slab::Slab;

use self::internet::InternetHandle;
use self::toolhelp::ToolhelpSnapshot;
use crate::maps::mem64::Permission;
use crate::winapi::common::completion::CompletionState;
use crate::winapi::common::wait::WaitObject;
use crate::winapi::environment_store::Environment;
use crate::winapi::libraries::gdi32::{DeviceContext, GraphicHandle};
use crate::windows::constants::files::STD_INPUT_HANDLE;
use crate::windows::constants::process::OBJ_INHERIT;
use crate::windows::constants::security::{
    GENERIC_ALL, GENERIC_READ, KEY_QUERY_VALUE, MAXIMUM_ALLOWED,
};

pub mod file_handle;
pub mod heap_handle;
mod hive_parser;
pub(crate) mod internet;
pub mod mapping_handle;
mod registry_handle;
mod registry_watch;
pub(crate) mod toolhelp;
mod windows_path;

pub(crate) use file_handle::FileHandle;
pub(crate) use heap_handle::HeapHandle;
pub(crate) use mapping_handle::MappingHandle;

#[derive(Clone)]
pub(crate) struct FileImageSection {
    pub name: String,
    pub no_execute: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SectionHandle {
    pub name: String,
    pub max_size: u64,
    pub protection: u32,
    pub storage: u64,
    pub access: Option<Permission>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FoundFile {
    pub name: String,
    pub attributes: u32,
    pub times: [u64; 3],
    pub size: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum ServiceObject {
    Manager { access: u32 },
    Service { name: String, access: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum NativeObject {
    CsrPort,
    KnownDllDirectory { wow64: bool, access: u32 },
    KnownDllPath { wow64: bool, access: u32 },
    IoCompletion,
    WaitCompletionPacket,
    EtwRegistration,
    ConsoleDevice { access: u32, attributes: u32 },
    CsrClientPort { view_base: u64, storage: u64 },
    SystemVolumeLink { access: u32 },
    Job,
    KsecDevice { access: u32, attributes: u32 },
    CngDevice { access: u32, attributes: u32 },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct HandleGrant {
    access: u32,
    attributes: u32,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RegistryHandle {
    path: String,
    access: Option<u32>,
    tags: u16,
    notifications: Vec<registry_watch::NameNotification>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct ConsoleHandle {
    selector: u32,
    mode: u32,
    attributes: u32,
    standard: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum InheritedHandle {
    Null { access: u32, flags: u32, share: u32 },
    Console { selector: u32, mode: u32 },
    Process { pid: u32, grant: HandleGrant },
}

/// Parent-visible state. A child has its own identity, never a thread in the parent scheduler.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ChildProcess {
    pub pid: u32,
    pub tid: u32,
    pub image: String,
    /// Snapshot the executable at creation. A later rename or replacement cannot change it.
    pub suspend_count: u32,
    pub new_process_group: bool,
    pub ignore_ctrl_c: bool,
    pub pending_image: Option<Vec<u8>>,
    pub depth: u8,
    pub command_line: String,
    pub directory: String,
    pub environment: Environment,
    pub standard_handles: Option<[u64; 3]>,
    pub inherited: BTreeMap<u64, InheritedHandle>,
    pub created_at: u64,
    pub exited_at: u64,
    pub user_ticks: u64,
    pub exit_code: Option<u32>,
}

enum HandleType {
    /// Permanently occupies slab slot 0 so no real handle ever gets the
    /// NULL-like key 0 (guests treat handle 0 as "no handle").
    Reserved,
    FileHandle {
        object: usize,
        attributes: u32,
    },
    MappingHandle(MappingHandle),
    HeapHandle(HeapHandle),
    SectionHandle(SectionHandle),
    Toolhelp(ToolhelpSnapshot),
    Thread(u64, HandleGrant),
    RegistryKey(RegistryHandle),
    FileSearch(VecDeque<FoundFile>),
    Process(u32),
    Ipc,
    ProcessToken(u32),
    Waitable(u64, HandleGrant),
    ProcessAccess(u32, HandleGrant),
    Console(ConsoleHandle),
    DeviceContext(DeviceContext),
    Service(ServiceObject),
    Internet(InternetHandle),
    UrlCacheGroup,
    EventLog {
        source: bool,
        application: bool,
    },
    Graphic(GraphicHandle),
    Native(NativeObject),
    XpressHuffDecompressor,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum MemoryHandle {
    Reserved,
    Heap(HeapHandle),
    Section(SectionHandle),
    Mapping(MappingHandle),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MemoryHandles {
    entries: Vec<(usize, MemoryHandle)>,
    process_heap_key: Option<u32>,
    sections: BTreeMap<u64, SectionHandle>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WindowsHandles {
    entries: Vec<(usize, WindowsHandle)>,
    waitables: BTreeMap<u64, WaitObject>,
    children: BTreeMap<u32, ChildProcess>,
    completions: CompletionState,
    application_events: u32,
}

#[derive(Serialize, Deserialize)]
enum WindowsHandle {
    Toolhelp(ToolhelpSnapshot),
    Thread(u64, HandleGrant),
    RegistryKey(String),
    FileSearch(VecDeque<FoundFile>),
    Process(u32),
    Ipc,
    ProcessToken(u32),
    Waitable(u64, HandleGrant),
    ProcessAccess(u32, HandleGrant),
    Console(ConsoleHandle),
    DeviceContext(DeviceContext),
    RegistryKeyAccess(String, u32),
    Service(ServiceObject),
    Internet(InternetHandle),
    UrlCacheGroup,
    EventLog { source: bool, application: bool },
    Graphic(GraphicHandle),
    Native(NativeObject),
    TaggedRegistryKey(RegistryHandle),
}

// File data and position belong to the open file. Handle attributes belong to each slot.
struct OpenFile {
    file: FileHandle,
    references: usize,
}

pub struct HandleManagement {
    open_files: Slab<OpenFile>,
    pub(crate) completions: CompletionState,
    application_events: u32,
    waitables: BTreeMap<u64, WaitObject>,
    children: BTreeMap<u32, ChildProcess>,
    number_of_handle: usize,
    handle_types: Slab<HandleType>,
    process_heap_key: Option<u32>,
    sections: BTreeMap<u64, SectionHandle>,
}

impl Default for HandleManagement {
    fn default() -> Self {
        Self::new()
    }
}

impl HandleManagement {
    pub fn new() -> Self {
        let mut handle_types = Slab::with_capacity(200);
        handle_types.insert(HandleType::Reserved);
        Self {
            handle_types,
            open_files: Slab::new(),
            number_of_handle: 0,
            process_heap_key: None,
            sections: BTreeMap::new(),
            waitables: BTreeMap::new(),
            children: BTreeMap::new(),
            completions: CompletionState::default(),
            application_events: 0,
        }
    }

    pub(crate) fn memory_snapshot(&self) -> MemoryHandles {
        let entries = self
            .handle_types
            .iter()
            .map(|(key, handle)| {
                let saved = match handle {
                    HandleType::HeapHandle(heap) => MemoryHandle::Heap(heap.clone()),
                    HandleType::SectionHandle(section) => MemoryHandle::Section(section.clone()),
                    HandleType::MappingHandle(mapping) => MemoryHandle::Mapping(mapping.clone()),
                    _ => MemoryHandle::Reserved,
                };
                (key, saved)
            })
            .collect();
        MemoryHandles {
            entries,
            process_heap_key: self.process_heap_key,
            sections: self.sections.clone(),
        }
    }

    pub(crate) fn from_memory_snapshot(snapshot: MemoryHandles) -> Self {
        let handle_types: Slab<_> = snapshot
            .entries
            .into_iter()
            .map(|(key, handle)| {
                let restored = match handle {
                    MemoryHandle::Reserved => HandleType::Reserved,
                    MemoryHandle::Heap(heap) => HandleType::HeapHandle(heap),
                    MemoryHandle::Section(section) => HandleType::SectionHandle(section),
                    MemoryHandle::Mapping(mapping) => HandleType::MappingHandle(mapping),
                };
                (key, restored)
            })
            .collect();
        let number_of_handle = handle_types
            .iter()
            .filter(|(_, h)| !matches!(h, HandleType::Reserved))
            .count();
        Self {
            handle_types,
            open_files: Slab::new(),
            number_of_handle,
            process_heap_key: snapshot.process_heap_key,
            sections: snapshot.sections,
            waitables: BTreeMap::new(),
            children: BTreeMap::new(),
            completions: CompletionState::default(),
            application_events: 0,
        }
    }

    pub(crate) fn windows_snapshot(&self) -> WindowsHandles {
        let entries = self
            .handle_types
            .iter()
            .filter_map(|(key, handle)| {
                let saved = match handle {
                    HandleType::Toolhelp(snapshot) => WindowsHandle::Toolhelp(snapshot.clone()),
                    HandleType::Thread(id, grant) => WindowsHandle::Thread(*id, *grant),
                    HandleType::Process(id) => WindowsHandle::Process(*id),
                    HandleType::ProcessAccess(id, mask) => WindowsHandle::ProcessAccess(*id, *mask),
                    HandleType::Ipc => WindowsHandle::Ipc,
                    HandleType::Waitable(id, grant) => WindowsHandle::Waitable(*id, *grant),
                    HandleType::Console(console) => WindowsHandle::Console(*console),
                    HandleType::UrlCacheGroup => WindowsHandle::UrlCacheGroup,
                    HandleType::Internet(handle) => WindowsHandle::Internet(handle.clone()),
                    HandleType::Native(object) => WindowsHandle::Native(*object),
                    HandleType::Graphic(handle) => WindowsHandle::Graphic(handle.clone()),
                    HandleType::EventLog {
                        source,
                        application,
                    } => WindowsHandle::EventLog {
                        source: *source,
                        application: *application,
                    },
                    HandleType::Service(service) => WindowsHandle::Service(service.clone()),
                    HandleType::DeviceContext(dc) => WindowsHandle::DeviceContext(dc.clone()),
                    HandleType::ProcessToken(rights) => WindowsHandle::ProcessToken(*rights),
                    HandleType::RegistryKey(key) => WindowsHandle::TaggedRegistryKey(key.clone()),
                    HandleType::FileSearch(entries) => WindowsHandle::FileSearch(entries.clone()),
                    _ => return None,
                };
                Some((key, saved))
            })
            .collect();
        // Keep shared targets once, including objects a pending packet retains
        // after the last guest handle has closed.
        WindowsHandles {
            entries,
            waitables: self.waitables.clone(),
            children: self.children.clone(),
            completions: self.completions.clone(),
            application_events: self.application_events,
        }
    }

    pub(crate) fn restore_windows_snapshot(&mut self, snapshot: WindowsHandles) {
        self.waitables = snapshot.waitables;
        self.children = snapshot.children;
        self.completions = snapshot.completions;
        self.application_events = snapshot.application_events;
        // The memory snapshot reserves these keys, keeping older formats unchanged.
        for (key, saved) in snapshot.entries {
            if let Some(handle @ HandleType::Reserved) = self.handle_types.get_mut(key) {
                *handle = match saved {
                    WindowsHandle::Toolhelp(snapshot) => HandleType::Toolhelp(snapshot),
                    WindowsHandle::FileSearch(entries) => HandleType::FileSearch(entries),
                    WindowsHandle::Thread(id, grant) => HandleType::Thread(id, grant),
                    WindowsHandle::Process(id) => HandleType::Process(id),
                    WindowsHandle::ProcessAccess(id, mask) => HandleType::ProcessAccess(id, mask),
                    WindowsHandle::Ipc => HandleType::Ipc,
                    WindowsHandle::Waitable(id, grant) => HandleType::Waitable(id, grant),
                    WindowsHandle::Console(console) => HandleType::Console(console),
                    WindowsHandle::UrlCacheGroup => HandleType::UrlCacheGroup,
                    WindowsHandle::Internet(handle) => HandleType::Internet(handle),
                    WindowsHandle::Native(object) => HandleType::Native(object),
                    WindowsHandle::Graphic(handle) => HandleType::Graphic(handle),
                    WindowsHandle::EventLog {
                        source,
                        application,
                    } => HandleType::EventLog {
                        source,
                        application,
                    },
                    WindowsHandle::Service(service) => HandleType::Service(service),
                    WindowsHandle::DeviceContext(dc) => HandleType::DeviceContext(dc),
                    WindowsHandle::ProcessToken(rights) => HandleType::ProcessToken(rights),
                    WindowsHandle::RegistryKeyAccess(path, access) => {
                        HandleType::RegistryKey(RegistryHandle {
                            path,
                            access: Some(access),
                            tags: 0,
                            notifications: Vec::new(),
                        })
                    }
                    WindowsHandle::RegistryKey(path) => HandleType::RegistryKey(RegistryHandle {
                        path,
                        access: None,
                        tags: 0,
                        notifications: Vec::new(),
                    }),
                    WindowsHandle::TaggedRegistryKey(key) => HandleType::RegistryKey(key),
                };
                self.number_of_handle += 1;
            }
        }
    }

    // Windows reserves the low two bits for application tags. A guest may mask
    // them off before closing one of several simultaneously open objects.
    fn insert_untagged(&mut self, object: HandleType) -> u32 {
        const OBJ_HANDLE_TAGBITS: usize = 0x3;
        let mut skipped = Vec::new();
        while self.handle_types.vacant_key() & OBJ_HANDLE_TAGBITS != 0 {
            skipped.push(self.handle_types.insert(HandleType::Reserved));
        }
        let handle = self.handle_types.insert(object);
        for slot in skipped.into_iter().rev() {
            self.handle_types.remove(slot);
        }
        self.number_of_handle += 1;
        handle as u32
    }

    fn insert_registry_key(&mut self, path: String, access: Option<u32>) -> u32 {
        self.insert_untagged(HandleType::RegistryKey(RegistryHandle {
            path,
            access,
            tags: 0,
            notifications: Vec::new(),
        }))
    }

    pub(crate) fn open_registry_key(&mut self, path: String) -> u32 {
        self.insert_registry_key(path, None)
    }

    pub(crate) fn open_registry_key_access(&mut self, path: String, access: u32) -> u32 {
        self.insert_registry_key(path, Some(access))
    }

    pub(crate) fn registry_can_query(&self, handle: u64) -> bool {
        self.registry_handle(handle).is_some_and(|key| {
            key.access.is_none_or(|mask| {
                mask & (KEY_QUERY_VALUE | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED) != 0
            })
        })
    }

    fn registry_handle(&self, handle: u64) -> Option<&RegistryHandle> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::RegistryKey(key) => Some(key),
            _ => None,
        }
    }

    pub(crate) fn registry_key(&self, handle: u64) -> Option<&str> {
        self.registry_handle(handle).map(|key| key.path.as_str())
    }

    pub(crate) fn registry_tags(&self, handle: u64) -> Option<u16> {
        self.registry_handle(handle).map(|key| key.tags)
    }

    pub(crate) fn registry_tags_mut(&mut self, handle: u64) -> Option<&mut u16> {
        match self.handle_types.get_mut(usize::try_from(handle).ok()?)? {
            HandleType::RegistryKey(key) => Some(&mut key.tags),
            _ => None,
        }
    }

    pub(crate) fn close_registry_key(&mut self, handle: u64) -> bool {
        if self.registry_key(handle).is_none() {
            return false;
        }
        if let HandleType::RegistryKey(key) = self.handle_types.remove(handle as usize) {
            self.finish_registry_notifications(key.notifications);
        }
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn invalidate_registry_key(&mut self, path: &str, include_root: bool) {
        let mut notifications = Vec::new();
        for (_, entry) in &mut self.handle_types {
            if let HandleType::RegistryKey(key) = entry
                && ((include_root && key.path.eq_ignore_ascii_case(path))
                    || registry_watch::descendant(&key.path, path))
            {
                key.path.clear();
                notifications.append(&mut key.notifications);
            }
        }
        self.finish_registry_notifications(notifications);
    }

    pub(crate) fn named_waitable(&self, name: &[u16]) -> Option<u64> {
        self.waitables
            .iter()
            .find_map(|(&id, object)| (object.name.as_deref() == Some(name)).then_some(id))
    }

    pub(crate) fn create_waitable(&mut self, object: WaitObject) -> Option<u64> {
        let id = self
            .waitables
            .last_key_value()
            .map(|(&id, _)| id)
            .unwrap_or(0)
            .checked_add(1)?;
        self.waitables.insert(id, object);
        Some(id)
    }

    pub(crate) fn open_waitable(&mut self, id: u64, access: u32, attributes: u32) -> u64 {
        self.number_of_handle += 1;
        self.handle_types
            .insert(HandleType::Waitable(id, HandleGrant { access, attributes })) as u64
    }

    pub(crate) fn waitable_id(&self, handle: u64) -> Option<u64> {
        self.waitable_handle(handle).map(|(id, _)| id)
    }

    pub(crate) fn waitable_handle(&self, handle: u64) -> Option<(u64, u32)> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Waitable(id, grant) => Some((*id, grant.access)),
            _ => None,
        }
    }

    pub(crate) fn waitable_ref(&self, id: u64) -> Option<&WaitObject> {
        self.waitables.get(&id)
    }

    pub(crate) fn waitables(&self) -> impl Iterator<Item = &WaitObject> {
        self.waitables.values()
    }

    pub(crate) fn waitables_mut(&mut self) -> impl Iterator<Item = &mut WaitObject> {
        self.waitables.values_mut()
    }

    pub(crate) fn waitable(&mut self, id: u64) -> Option<&mut WaitObject> {
        self.waitables.get_mut(&id)
    }

    pub(crate) fn open_process_token(&mut self, rights: u32) -> u32 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::ProcessToken(rights)) as u32
    }

    pub(crate) fn process_token_rights(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::ProcessToken(rights) => Some(*rights),
            _ => None,
        }
    }

    pub(crate) fn console_handle(&mut self, selector: u32, default_mode: u32) -> u64 {
        let mut mode = default_mode;
        for (key, entry) in &self.handle_types {
            if let HandleType::Console(console) = entry {
                if console.standard && console.selector == selector {
                    return key as u64;
                }
                if (console.selector == STD_INPUT_HANDLE) == (selector == STD_INPUT_HANDLE) {
                    mode = console.mode;
                }
            }
        }
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::Console(ConsoleHandle {
            selector,
            mode,
            attributes: 0,
            standard: true,
        })) as u64
    }

    pub(crate) fn detach_console(&mut self) {
        let before = self.handle_types.len();
        self.handle_types
            .retain(|_, entry| !matches!(entry, HandleType::Console(_)));
        self.number_of_handle -= before - self.handle_types.len();
    }

    pub(crate) fn install_inherited_handles(&mut self, child: &ChildProcess) {
        let mut gaps = Vec::new();
        for (&handle, entry) in &child.inherited {
            // A fresh table receives handles in ascending order, preserving their numeric values.
            while self.handle_types.vacant_key() < handle as usize {
                gaps.push(self.handle_types.insert(HandleType::Reserved));
            }
            let object = match *entry {
                InheritedHandle::Null {
                    access,
                    flags,
                    share,
                } => {
                    let file = FileHandle::null_device(r"\??\NUL".into(), access, flags, share);
                    let object = self.open_files.insert(OpenFile {
                        file,
                        references: 1,
                    });
                    HandleType::FileHandle {
                        object,
                        attributes: OBJ_INHERIT,
                    }
                }
                InheritedHandle::Console { selector, mode } => HandleType::Console(ConsoleHandle {
                    selector,
                    mode,
                    attributes: OBJ_INHERIT,
                    standard: child.standard_handles.is_none(),
                }),
                InheritedHandle::Process { pid, grant } => HandleType::ProcessAccess(pid, grant),
            };
            self.handle_types.insert(object);
            self.number_of_handle += 1;
        }
        for slot in gaps.into_iter().rev() {
            self.handle_types.remove(slot);
        }
    }

    pub(crate) fn inherited_handles(
        &self,
        selected: Option<&[u64]>,
    ) -> Option<BTreeMap<u64, InheritedHandle>> {
        let mut handles = BTreeMap::new();
        for (key, entry) in &self.handle_types {
            let handle = key as u64;
            if self
                .handle_attributes(handle)
                .is_none_or(|attr| attr & OBJ_INHERIT == 0)
                || selected.is_some_and(|list| !list.contains(&handle))
            {
                continue;
            }
            let object = match entry {
                HandleType::FileHandle { object, .. } => {
                    let (access, flags, share) =
                        self.open_files.get(*object)?.file.null_parameters()?;
                    InheritedHandle::Null {
                        access,
                        flags,
                        share,
                    }
                }
                HandleType::Console(console) => InheritedHandle::Console {
                    selector: console.selector,
                    mode: console.mode,
                },
                HandleType::ProcessAccess(pid, grant) => InheritedHandle::Process {
                    pid: *pid,
                    grant: *grant,
                },
                _ => return None,
            };
            handles.insert(handle, object);
        }
        Some(handles)
    }

    pub(crate) fn duplicate_console_handle(&mut self, source: u64, attributes: u32) -> Option<u64> {
        let (selector, mode) = self.console(source)?;
        Some(self.insert_untagged(HandleType::Console(ConsoleHandle {
            selector,
            mode,
            attributes,
            standard: false,
        })) as u64)
    }

    pub(crate) fn console(&self, handle: u64) -> Option<(u32, u32)> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Console(console) => Some((console.selector, console.mode)),
            _ => None,
        }
    }

    pub(crate) fn set_console_mode(&mut self, selector: u32, mode: u32) {
        for (_, entry) in &mut self.handle_types {
            if let HandleType::Console(console) = entry
                && (console.selector == STD_INPUT_HANDLE) == (selector == STD_INPUT_HANDLE)
            {
                console.mode = mode;
            }
        }
    }

    pub(crate) fn event_count(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::EventLog { application, .. } => Some(if *application {
                self.application_events
            } else {
                0
            }),
            _ => None,
        }
    }

    pub(crate) fn report_event(&mut self, handle: u64) -> bool {
        if let Ok(key) = usize::try_from(handle)
            && matches!(
                self.handle_types.get(key),
                Some(HandleType::EventLog { source: true, .. })
            )
        {
            self.application_events = self.application_events.saturating_add(1);
            return true;
        }
        false
    }

    pub(crate) fn open_event_log(&mut self, source: bool, application: bool) -> u64 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::EventLog {
            source,
            application,
        }) as u64
    }

    pub(crate) fn is_event_log(&self, handle: u64) -> bool {
        usize::try_from(handle).ok().is_some_and(|key| {
            matches!(
                self.handle_types.get(key),
                Some(HandleType::EventLog { .. })
            )
        })
    }

    pub(crate) fn close_event_log(&mut self, handle: u64, source: bool) -> bool {
        let Ok(key) = usize::try_from(handle) else {
            return false;
        };
        if !matches!(self.handle_types.get(key), Some(HandleType::EventLog { source: actual, .. }) if *actual == source)
        {
            return false;
        }
        self.handle_types.remove(key);
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn open_service_object(&mut self, service: ServiceObject) -> u64 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::Service(service)) as u64
    }

    pub(crate) fn service_manager_access(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Service(ServiceObject::Manager { access }) => Some(*access),
            _ => None,
        }
    }

    pub(crate) fn close_service_object(&mut self, handle: u64) -> bool {
        let Ok(key) = usize::try_from(handle) else {
            return false;
        };
        if !matches!(self.handle_types.get(key), Some(HandleType::Service(_))) {
            return false;
        }
        self.handle_types.remove(key);
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn insert_native_object(&mut self, object: NativeObject) -> u64 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::Native(object)) as u64
    }

    pub(crate) fn native_object(&self, handle: u64) -> Option<NativeObject> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Native(object) => Some(*object),
            _ => None,
        }
    }

    pub(crate) fn insert_graphic(&mut self, graphic: GraphicHandle) -> u64 {
        self.number_of_handle += 1;
        let entry = self.handle_types.vacant_entry();
        let handle = graphic.handle(entry.key());
        entry.insert(HandleType::Graphic(graphic));
        handle
    }

    pub(crate) fn graphic(&self, object: u64) -> Option<&GraphicHandle> {
        let raw = usize::try_from(object).ok()?;
        if let Some(HandleType::Graphic(entry)) = self.handle_types.get(raw) {
            return Some(entry);
        }
        let slot = (object as u16) as usize;
        match self.handle_types.get(slot)? {
            HandleType::Graphic(entry) if entry.handle(slot) == object => Some(entry),
            _ => None,
        }
    }

    pub(crate) fn stock_graphic(&self, stock: i32) -> Option<u64> {
        self.handle_types
            .iter()
            .find_map(|(key, object)| match object {
                HandleType::Graphic(entry) if entry.stock == Some(stock) => Some(entry.handle(key)),
                _ => None,
            })
    }

    pub(crate) fn graphic_in_other_dc(&self, object: u64, owner: u64) -> bool {
        self.handle_types.iter().any(|(key, entry)| {
            key as u64 != owner
                && matches!(entry, HandleType::DeviceContext(dc) if dc.holds_graphic(object))
        })
    }

    pub(crate) fn delete_graphic(&mut self, object: u64) -> bool {
        let Some(entry) = self.graphic(object) else {
            return false;
        };
        if entry.stock.is_some() {
            return true;
        }
        if self.graphic_in_other_dc(object, 0) {
            return false;
        }
        self.handle_types.remove(object as usize);
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn insert_dc(&mut self, dc: DeviceContext) -> u64 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::DeviceContext(dc)) as u64
    }

    pub(crate) fn dc(&mut self, h: u64) -> Option<&mut DeviceContext> {
        match self.handle_types.get_mut(usize::try_from(h).ok()?)? {
            HandleType::DeviceContext(dc) => Some(dc),
            _ => None,
        }
    }

    pub(crate) fn release_dc(&mut self, h: u64, owner: Option<u64>) -> bool {
        if self.dc(h).is_none_or(|dc| dc.window != owner) {
            return false;
        }
        self.handle_types.remove(h as usize);
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn create_decompressor(&mut self) -> u64 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::XpressHuffDecompressor) as u64
    }

    pub(crate) fn is_decompressor(&self, handle: u64) -> bool {
        matches!(
            self.handle_types.get(handle as usize),
            Some(HandleType::XpressHuffDecompressor)
        )
    }

    pub(crate) fn close_decompressor(&mut self, handle: u64) -> bool {
        if !self.is_decompressor(handle) {
            return false;
        }
        self.handle_types.remove(handle as usize);
        self.number_of_handle -= 1;
        true
    }

    pub(crate) fn insert_ipc_handle(&mut self) -> u32 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::Ipc) as u32
    }

    pub(crate) fn child(&self, pid: u32) -> Option<&ChildProcess> {
        self.children.get(&pid)
    }

    pub(crate) fn child_thread_mut(&mut self, tid: u64) -> Option<&mut ChildProcess> {
        self.children
            .values_mut()
            .find(|child| child.tid as u64 == tid)
    }

    pub(crate) fn child_for_handle(&self, handle: u64, thread: bool) -> Option<&ChildProcess> {
        if thread {
            let (id, _) = self.thread_handle(handle)?;
            self.children.values().find(|child| child.tid as u64 == id)
        } else {
            self.child(self.process_handle_id(handle)?)
        }
    }

    pub(crate) fn pending_image_bytes(&self) -> u64 {
        self.children
            .values()
            .filter_map(|child| child.pending_image.as_ref())
            .map(|bytes| bytes.len() as u64)
            .sum()
    }

    pub(crate) fn take_child_image(&mut self, pid: u32) -> Option<(ChildProcess, Vec<u8>)> {
        let child = self.children.get_mut(&pid)?;
        if child.suspend_count != 0 {
            return None;
        }
        let bytes = child.pending_image.take()?;
        Some((child.clone(), bytes))
    }

    pub(crate) fn register_child(&mut self, child: ChildProcess) {
        self.children.insert(child.pid, child);
    }

    pub(crate) fn terminate_child(
        &mut self,
        pid: u32,
        code: u32,
        exited_at: u64,
        user_ticks: u64,
    ) -> bool {
        if let Some(child) = self.children.get_mut(&pid)
            && child.exit_code.is_none()
        {
            child.pending_image = None;
            child.exited_at = exited_at;
            child.user_ticks = user_ticks;
            child.exit_code = Some(code);
            self.completions.child_exited(pid);
            return true;
        }
        false
    }

    fn child_referenced(&self, child: &ChildProcess) -> bool {
        self.handle_types.iter().any(|(_, entry)| match entry {
            HandleType::ProcessAccess(id, _) => *id == child.pid,
            HandleType::Thread(id, _) => *id == child.tid as u64,
            _ => false,
        })
    }

    pub(crate) fn detached_children(&self) -> Vec<u32> {
        self.children
            .values()
            .filter(|child| {
                child.pending_image.is_some()
                    && child.suspend_count == 0
                    && !self.child_referenced(child)
            })
            .map(|child| child.pid)
            .collect()
    }

    pub(crate) fn release_child(&mut self, pid: u32) {
        // Closing the creator's last handle does not cancel a queued process.
        if let Some(child) = self.child(pid)
            && child.pending_image.is_none()
            && !self.child_referenced(child)
        {
            self.children.remove(&pid);
        }
    }

    pub(crate) fn insert_process_handle(&mut self, id: u32, access: u32, attributes: u32) -> u32 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::ProcessAccess(
            id,
            HandleGrant { access, attributes },
        )) as u32
    }

    pub(crate) fn is_console_device(&self, handle: u64) -> bool {
        matches!(
            self.native_object(handle),
            Some(NativeObject::ConsoleDevice { .. })
        )
    }

    pub(crate) fn native_type_name(&self, handle: u64) -> Option<&'static str> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::FileHandle { .. } | HandleType::Console(..) | HandleType::Ipc => {
                Some("File")
            }
            HandleType::SectionHandle(_) | HandleType::MappingHandle(_) => Some("Section"),
            HandleType::Process(_) | HandleType::ProcessAccess(..) => Some("Process"),
            HandleType::Thread(..) => Some("Thread"),
            HandleType::ProcessToken(_) => Some("Token"),
            HandleType::RegistryKey(_) => Some("Key"),
            HandleType::Native(NativeObject::KnownDllDirectory { .. }) => Some("Directory"),
            HandleType::Native(
                NativeObject::KnownDllPath { .. } | NativeObject::SystemVolumeLink { .. },
            ) => Some("SymbolicLink"),
            HandleType::Native(
                NativeObject::ConsoleDevice { .. }
                | NativeObject::KsecDevice { .. }
                | NativeObject::CngDevice { .. },
            ) => Some("File"),
            HandleType::Native(NativeObject::Job) => Some("Job"),
            HandleType::Native(NativeObject::IoCompletion) => Some("IoCompletion"),
            HandleType::Native(NativeObject::WaitCompletionPacket) => Some("WaitCompletionPacket"),
            _ => None,
        }
    }

    pub(crate) fn contains_handle(&self, handle: u64) -> bool {
        handle != 0 && usize::try_from(handle).is_ok_and(|index| self.handle_types.contains(index))
    }

    pub(crate) fn process_handle_id(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Process(id) | HandleType::ProcessAccess(id, _) => Some(*id),
            _ => None,
        }
    }

    pub(crate) fn handle_attributes(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::Thread(_, grant)
            | HandleType::ProcessAccess(_, grant)
            | HandleType::Waitable(_, grant) => Some(grant.attributes),
            HandleType::FileHandle { attributes, .. }
            | HandleType::Native(
                NativeObject::ConsoleDevice { attributes, .. }
                | NativeObject::KsecDevice { attributes, .. }
                | NativeObject::CngDevice { attributes, .. },
            ) => Some(*attributes),
            HandleType::Console(console) => Some(console.attributes),
            HandleType::Process(_) => Some(0),
            _ => None,
        }
    }

    pub(crate) fn set_handle_inherit(&mut self, handle: u64, inherit: bool) -> Option<()> {
        let attributes = match self.handle_types.get_mut(usize::try_from(handle).ok()?)? {
            HandleType::Thread(_, grant)
            | HandleType::ProcessAccess(_, grant)
            | HandleType::Waitable(_, grant) => &mut grant.attributes,
            HandleType::FileHandle { attributes, .. }
            | HandleType::Native(
                NativeObject::ConsoleDevice { attributes, .. }
                | NativeObject::KsecDevice { attributes, .. }
                | NativeObject::CngDevice { attributes, .. },
            ) => attributes,
            HandleType::Console(console) => &mut console.attributes,
            _ => return None,
        };
        if inherit {
            *attributes |= OBJ_INHERIT;
        } else {
            *attributes &= !OBJ_INHERIT;
        }
        Some(())
    }

    pub(crate) fn process_access(&self, handle: u64) -> Option<u32> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::ProcessAccess(_, grant) => Some(grant.access),
            // Old snapshots recorded identity but no granted VM access.
            HandleType::Process(_) => Some(0),
            _ => None,
        }
    }

    pub(crate) fn insert_thread_handle(&mut self, id: u64, access: u32, attributes: u32) -> u32 {
        self.insert_untagged(HandleType::Thread(id, HandleGrant { access, attributes }))
    }

    pub(crate) fn thread_handle(&self, handle: u64) -> Option<(u64, u32)> {
        let key = usize::try_from(handle).ok()?;
        match self.handle_types.get(key) {
            Some(HandleType::Thread(id, grant)) => Some((*id, grant.access)),
            _ => None,
        }
    }

    pub(crate) fn insert_toolhelp_snapshot(&mut self, snapshot: ToolhelpSnapshot) -> u32 {
        let key = self.handle_types.insert(HandleType::Toolhelp(snapshot));
        self.number_of_handle += 1;
        key as u32
    }

    pub(crate) fn toolhelp_snapshot(&self, handle: u64) -> Option<&ToolhelpSnapshot> {
        let key = usize::try_from(handle).ok()?;
        match self.handle_types.get(key) {
            Some(HandleType::Toolhelp(snapshot)) => Some(snapshot),
            _ => None,
        }
    }

    pub(crate) fn toolhelp_snapshot_mut(&mut self, handle: u64) -> Option<&mut ToolhelpSnapshot> {
        let key = usize::try_from(handle).ok()?;
        match self.handle_types.get_mut(key) {
            Some(HandleType::Toolhelp(snapshot)) => Some(snapshot),
            _ => None,
        }
    }

    pub(crate) fn insert_file_search(&mut self, entries: VecDeque<FoundFile>) -> u32 {
        self.number_of_handle += 1;
        self.handle_types.insert(HandleType::FileSearch(entries)) as u32
    }

    pub(crate) fn file_search(&mut self, handle: u64) -> Option<&mut VecDeque<FoundFile>> {
        match self.handle_types.get_mut(usize::try_from(handle).ok()?)? {
            HandleType::FileSearch(entries) => Some(entries),
            _ => None,
        }
    }

    pub(crate) fn close_file_search(&mut self, handle: u64) -> bool {
        if self.file_search(handle).is_none() {
            return false;
        }
        self.handle_types.remove(handle as usize);
        self.number_of_handle -= 1;
        true
    }

    pub fn insert_file_handle(&mut self, file_handle: FileHandle) -> u32 {
        let object = self.open_files.insert(OpenFile {
            file: file_handle,
            references: 1,
        });
        self.insert_untagged(HandleType::FileHandle {
            object,
            attributes: 0,
        })
    }

    pub(crate) fn duplicate_file_handle(&mut self, source: u64, attributes: u32) -> Option<u64> {
        let object = self.file_object(source)?;
        self.open_files.get_mut(object)?.references += 1;
        Some(self.insert_untagged(HandleType::FileHandle { object, attributes }) as u64)
    }

    pub fn insert_mapping_handle(&mut self, mapping_handle: MappingHandle) -> u32 {
        self.insert_untagged(HandleType::MappingHandle(mapping_handle))
    }

    fn file_object(&self, handle: u64) -> Option<usize> {
        match self.handle_types.get(usize::try_from(handle).ok()?)? {
            HandleType::FileHandle { object, .. } => Some(*object),
            _ => None,
        }
    }

    pub(crate) fn is_file_open(&self, name: &str) -> bool {
        self.open_files
            .iter()
            .any(|(_, open)| open.file.guest_name().eq_ignore_ascii_case(name))
    }

    pub(crate) fn file_pending_unlink(&self, handle: u64) -> Option<&FileHandle> {
        let open = self.open_files.get(self.file_object(handle)?)?;
        (open.references == 1 && open.file.posix_delete_pending).then_some(&open.file)
    }

    pub(crate) fn file_handle(&self, handle: u64) -> Option<&FileHandle> {
        let object = self.file_object(handle)?;
        Some(&self.open_files.get(object)?.file)
    }

    pub fn get_mut_file_handle(&mut self, key: u32) -> Option<&mut FileHandle> {
        let object = self.file_object(key as u64)?;
        Some(&mut self.open_files.get_mut(object)?.file)
    }

    pub fn get_mut_mapping_handle(&mut self, key: u32) -> Option<&mut MappingHandle> {
        if let Some(handle_type) = self.handle_types.get_mut(key as usize) {
            match handle_type {
                HandleType::MappingHandle(mh) => Some(mh),
                _ => None,
            }
        } else {
            None
        }
    }

    /// Close one handle and return the closed file only when its last reference is gone.
    pub fn remove_file_handle(&mut self, key: u32) -> Option<FileHandle> {
        let object = self.file_object(key as u64)?;
        self.handle_types.try_remove(key as usize)?;
        self.number_of_handle -= 1;
        self.release_file(object)
    }

    fn release_file(&mut self, object: usize) -> Option<FileHandle> {
        let open = self.open_files.get_mut(object)?;
        open.references -= 1;
        if open.references != 0 {
            return None;
        }
        let mut file = self.open_files.try_remove(object)?.file;
        file.close();
        Some(file)
    }

    pub(crate) fn close_file_handle(&mut self, key: u32) -> bool {
        self.file_object(key as u64).is_some() && self.close_handle(key as u64)
    }

    pub fn remove_mapping_handle(&mut self, key: u32) -> Option<MappingHandle> {
        if !matches!(
            self.handle_types.get(key as usize),
            Some(HandleType::MappingHandle(_))
        ) {
            return None;
        }
        if let Some(handle_type) = self.handle_types.try_remove(key as usize) {
            match handle_type {
                HandleType::MappingHandle(mh) => {
                    self.number_of_handle -= 1;
                    Some(mh)
                }
                _ => {
                    self.handle_types.insert(handle_type);
                    None
                }
            }
        } else {
            None
        }
    }

    pub fn insert_heap_handle(&mut self, heap_handle: HeapHandle) -> u32 {
        let key = self
            .handle_types
            .insert(HandleType::HeapHandle(heap_handle));
        self.number_of_handle += 1;
        key as u32
    }

    pub fn remove_heap_handle(&mut self, key: u32) -> Option<HeapHandle> {
        if !matches!(
            self.handle_types.get(key as usize),
            Some(HandleType::HeapHandle(_))
        ) {
            return None;
        }
        if let Some(handle_type) = self.handle_types.try_remove(key as usize) {
            match handle_type {
                HandleType::HeapHandle(hh) => {
                    self.number_of_handle -= 1;
                    Some(hh)
                }
                _ => {
                    self.handle_types.insert(handle_type);
                    None
                }
            }
        } else {
            None
        }
    }
    /// Return the slab key for the implicit process-heap `HeapHandle`,
    /// creating one (bound to arena 0) on first call. Slot 0 is reserved,
    /// so the first real handle (and thus this key) is always non-zero.
    pub fn get_or_insert_process_heap(&mut self) -> u32 {
        if let Some(k) = self.process_heap_key
            && matches!(
                self.handle_types.get(k as usize),
                Some(HandleType::HeapHandle(_))
            )
        {
            return k;
        }
        for (k, entry) in self.handle_types.iter() {
            if let HandleType::HeapHandle(hh) = entry
                && hh.arena == 0
            {
                let key = k as u32;
                self.process_heap_key = Some(key);
                return key;
            }
        }
        let key = self.insert_heap_handle(HeapHandle::new(0, 0, 0, 0));
        self.process_heap_key = Some(key);
        key
    }

    pub fn is_process_heap(&self, key: u32) -> bool {
        self.process_heap_key == Some(key)
    }

    /// Resolve a guest-visible heap handle (base address or legacy slab key)
    /// to its internal slab key. Tries base_addr lookup first, then falls
    /// back to direct slab key for backwards compatibility with tests.
    pub fn resolve_heap_key(&self, handle: u64) -> Option<u32> {
        if let Some(k) = self.key_for_base_addr(handle) {
            return Some(k);
        }
        if handle <= u32::MAX as u64 {
            let key = handle as u32;
            if matches!(
                self.handle_types.get(key as usize),
                Some(HandleType::HeapHandle(_))
            ) {
                return Some(key);
            }
        }
        None
    }

    /// Resolve a guest-supplied heap handle to its owning `HeapHandle`
    /// allocation context: `(arena_idx, maximum_size)`.
    ///
    /// Tries the value as a slab key first (legacy / test paths that pass
    /// small ints like `0x1234`), then as a real arena base address (the
    /// value `GetProcessHeap`/`HeapCreate` hand to the guest).
    pub fn heap_alloc_context(&self, handle: u64) -> Option<(usize, u64)> {
        if handle <= u32::MAX as u64 {
            let key = handle as u32;
            if let Some(HandleType::HeapHandle(hh)) = self.handle_types.get(key as usize) {
                return Some((hh.arena, hh.maxSZ as u64));
            }
        }
        let key = self.key_for_base_addr(handle)?;
        if let Some(HandleType::HeapHandle(hh)) = self.handle_types.get(key as usize) {
            Some((hh.arena, hh.maxSZ as u64))
        } else {
            None
        }
    }

    /// Resolve a guest-visible heap base address back to its slab key.
    pub fn key_for_base_addr(&self, addr: u64) -> Option<u32> {
        if addr == 0 {
            return None;
        }
        for (k, entry) in self.handle_types.iter() {
            if let HandleType::HeapHandle(hh) = entry
                && hh.base_addr == addr
            {
                return Some(k as u32);
            }
        }
        None
    }

    /// Record the arena base address on a heap handle after creation.
    pub fn set_heap_base_addr(&mut self, key: u32, addr: u64) {
        if let Some(HandleType::HeapHandle(hh)) = self.handle_types.get_mut(key as usize) {
            hh.base_addr = addr;
        }
    }

    /// Return the guest-visible base address for a heap slab key.
    pub fn heap_base_addr(&self, key: u32) -> Option<u64> {
        match self.handle_types.get(key as usize) {
            Some(HandleType::HeapHandle(hh)) if hh.base_addr != 0 => Some(hh.base_addr),
            _ => None,
        }
    }

    pub fn section_handle(&self, key: u64) -> Option<&SectionHandle> {
        let key = usize::try_from(key).ok()?;
        match self.handle_types.get(key) {
            Some(HandleType::SectionHandle(section)) => Some(section),
            _ => None,
        }
    }

    pub fn named_section(&self, name: &str) -> Option<&SectionHandle> {
        self.sections
            .values()
            .find(|section| !name.is_empty() && section.name == name)
    }

    pub fn forget_section(&mut self, storage: u64) {
        self.sections.remove(&storage);
    }

    pub fn section_uses_storage(&self, id: u64) -> bool {
        self.handle_types
            .iter()
            .any(|(_, h)| matches!(h, HandleType::SectionHandle(s) if s.storage == id))
    }

    pub fn close_handle(&mut self, key: u64) -> bool {
        let Ok(key) = usize::try_from(key) else {
            return false;
        };
        if !matches!(
            self.handle_types.get(key),
            Some(
                HandleType::FileHandle { .. }
                    | HandleType::MappingHandle(_)
                    | HandleType::SectionHandle(_)
                    | HandleType::Toolhelp(_)
                    | HandleType::Thread(..)
                    | HandleType::Process(_)
                    | HandleType::ProcessAccess(_, _)
                    | HandleType::Ipc
                    | HandleType::Native(_)
                    | HandleType::Console(_)
                    | HandleType::ProcessToken(_)
                    | HandleType::Waitable(..)
            )
        ) {
            return false;
        }
        match self.handle_types.try_remove(key) {
            Some(HandleType::FileHandle { object, .. }) => {
                self.release_file(object);
            }
            Some(HandleType::Native(NativeObject::Job)) => {
                self.completions.jobs.remove(&(key as u64));
            }
            Some(HandleType::Native(
                NativeObject::IoCompletion | NativeObject::WaitCompletionPacket,
            )) => {
                for id in self.completions.close(key as u64) {
                    self.release_unreferenced_waitable(id);
                }
            }
            Some(HandleType::ProcessAccess(id, _)) => self.release_child(id),
            Some(HandleType::Thread(tid, _)) => {
                if let Some(child) = self.children.values().find(|child| child.tid as u64 == tid) {
                    self.release_child(child.pid);
                }
            }
            Some(HandleType::Waitable(id, _)) => self.release_unreferenced_waitable(id),
            _ => {}
        }
        self.number_of_handle -= 1;
        true
    }

    pub fn insert_section_handle(&mut self, section: SectionHandle) -> u32 {
        self.sections
            .entry(section.storage)
            .or_insert_with(|| section.clone());
        self.insert_untagged(HandleType::SectionHandle(section))
    }

    pub fn get_mut_section_handle(&mut self, key: u32) -> Option<&mut SectionHandle> {
        if let Some(handle_type) = self.handle_types.get_mut(key as usize) {
            match handle_type {
                HandleType::SectionHandle(sh) => Some(sh),
                _ => None,
            }
        } else {
            None
        }
    }

    pub fn remove_section_handle(&mut self, key: u32) -> Option<SectionHandle> {
        if !matches!(
            self.handle_types.get(key as usize),
            Some(HandleType::SectionHandle(_))
        ) {
            return None;
        }
        if let Some(handle_type) = self.handle_types.try_remove(key as usize) {
            match handle_type {
                HandleType::SectionHandle(sh) => {
                    self.number_of_handle -= 1;
                    Some(sh)
                }
                _ => {
                    self.handle_types.insert(handle_type);
                    None
                }
            }
        } else {
            None
        }
    }

    /// Slab keys of every live heap handle. The process-heap key is first
    /// (matches `RtlGetProcessHeaps` semantics).
    pub fn heap_handle_keys(&self) -> Vec<u32> {
        let mut out = Vec::new();
        if let Some(pk) = self.process_heap_key {
            out.push(pk);
        }
        for (k, entry) in self.handle_types.iter() {
            if matches!(entry, HandleType::HeapHandle(_)) && Some(k as u32) != self.process_heap_key
            {
                out.push(k as u32);
            }
        }
        out
    }
}
