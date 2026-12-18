//! Shared backing storage for mapped views. Private maps retain their Vec fast path.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::maps::Maps;
use crate::maps::budget::{BackingCharge, GuestMemoryLimitExceeded, MemoryBudget};
use crate::maps::mem64::{Mem64, Permission};
use crate::maps::writes::{BackingLocation, Journal, WriteData, WriteOrigin, WriteSource};

#[derive(Default)]
struct SharedWrites {
    code_dirty: Cell<bool>,
    file_dirty: Cell<bool>,
    source: RefCell<WriteSource>,
}

#[derive(Clone)]
pub struct SharedStorage {
    charge: Rc<BackingCharge>,
    pub(crate) bytes: Rc<RefCell<Vec<u8>>>,
    writes: Rc<SharedWrites>,
}

impl SharedStorage {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            charge: Rc::default(),
            bytes: Rc::new(RefCell::new(bytes)),
            writes: Rc::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.bytes.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn attach_budget(&mut self, budget: &MemoryBudget) {
        let mut charge = BackingCharge::default();
        charge.attach(budget, self.len() as u64);
        self.charge = Rc::new(charge);
    }

    pub(crate) fn grow(&self, len: usize) -> Option<()> {
        let mut bytes = self.bytes.borrow_mut();
        if bytes.len() < len {
            self.charge.check_size(len as u64).ok()?;
            let extra = len - bytes.len();
            bytes.try_reserve_exact(extra).ok()?;
            bytes.resize(len, 0);
            self.charge.record(len as u64);
        }
        Some(())
    }

    pub(super) fn observe(&self, journal: &Weak<RefCell<Journal>>) {
        *self.writes.source.borrow_mut() = WriteSource::new(journal);
    }

    pub(super) fn location(&self, offset: usize) -> Option<BackingLocation> {
        self.writes.source.borrow().location(offset)
    }

    pub(super) fn write(
        &self,
        offset: usize,
        len: usize,
        update: WriteData<'_>,
        origin: WriteOrigin,
    ) {
        let mut bytes = self.bytes.borrow_mut();
        self.writes
            .source
            .borrow()
            .write(&mut bytes[offset..offset + len], offset, update, origin);
        self.writes.code_dirty.set(true);
        self.writes.file_dirty.set(true);
    }

    pub(super) fn has_code_writes(&self) -> bool {
        self.writes.code_dirty.get()
    }

    pub(super) fn take_code_writes(&self) -> bool {
        self.writes.code_dirty.replace(false)
    }

    pub(crate) fn take_file_writes(&self) -> bool {
        self.writes.file_dirty.replace(false)
    }

    pub(crate) fn mark_file_dirty(&self) {
        self.writes.file_dirty.set(true);
    }

    /// Publish only the bytes that became different in a mapped file.
    pub(crate) fn publish_file(&self, data: &[u8], tail: &[u8]) {
        let mut bytes = self.bytes.borrow_mut();
        let source = self.writes.source.borrow();
        let split = data.len();
        let end = split + tail.len();
        let mut changed =
            source.publish_file_changes(&mut bytes[..split], 0, WriteData::Bytes(data));
        changed |=
            source.publish_file_changes(&mut bytes[split..end], split, WriteData::Bytes(tail));
        changed |= source.publish_file_changes(&mut bytes[end..], end, WriteData::Fill(0));
        if changed {
            self.writes.code_dirty.set(true);
        }
    }

    pub fn deep_clone(&self) -> Self {
        let clone = Self::new(self.bytes.borrow().clone());
        clone.writes.code_dirty.set(self.has_code_writes());
        clone.writes.file_dirty.set(self.writes.file_dirty.get());
        clone
    }
}

impl Serialize for SharedStorage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bytes.borrow().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SharedStorage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(Self::new)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SharedView {
    pub storage: u64,
    pub offset: usize,
}

impl Maps {
    pub fn create_shared_storage(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<u64, GuestMemoryLimitExceeded> {
        self.budget.check_growth(bytes.len() as u64)?;
        let id = self
            .shared_stores
            .last_key_value()
            .map_or(1, |(&id, _)| id + 1);
        let mut storage = SharedStorage::new(bytes);
        storage.attach_budget(&self.budget);
        storage.observe(&self.write_journal);
        self.shared_stores.insert(id, storage);
        Ok(id)
    }

    pub fn create_shared_view(
        &mut self,
        name: &str,
        address: u64,
        size: u64,
        storage: u64,
        offset: u64,
        permission: Permission,
    ) -> Result<(), String> {
        let offset = usize::try_from(offset).map_err(|_| "view offset overflow")?;
        let size = usize::try_from(size).map_err(|_| "view size overflow")?;
        let backing = self
            .shared_stores
            .get(&storage)
            .ok_or("unknown section")?
            .clone();
        if offset
            .checked_add(size)
            .is_none_or(|end| end > backing.len())
            || size == 0
            || !self.is_range_free(address, size as u64)
        {
            return Err("invalid view range".into());
        }
        if self.exists_mapname(name) {
            return Err("map name already exists".into());
        }
        self.budget.check_growth(0).map_err(|err| err.to_string())?;
        let mut mem = Mem64::new(
            name.into(),
            address,
            address + size as u64,
            Vec::new(),
            permission,
        );
        mem.bind_shared(SharedView { storage, offset }, backing);
        mem.attach_budget(&self.budget);
        mem.private_writes = WriteSource::new(&self.write_journal);
        let key = self.mem_slab.insert(mem);
        self.maps.insert(address, key);
        self.name_map.insert(name.into(), key);
        self.tlb.get_mut().flush();
        self.note_code_write(address, size as u64);
        Ok(())
    }

    pub(crate) fn attach_backings(&mut self) {
        for storage in self.shared_stores.values_mut() {
            storage.attach_budget(&self.budget);
        }
        for (_, mem) in self.mem_slab.iter_mut() {
            if let Some(view) = mem.shared_view()
                && let Some(backing) = self.shared_stores.get(&view.storage)
            {
                mem.bind_shared(view, backing.clone());
            }
            mem.attach_budget(&self.budget);
        }
    }

    pub(crate) fn clone_for_guest(&self) -> Result<Self, GuestMemoryLimitExceeded> {
        let private: u64 = self
            .mem_slab
            .iter()
            .map(|(_, mem)| mem.private_bytes())
            .sum();
        let shared: u64 = self
            .shared_stores
            .values()
            .map(|store| store.len() as u64)
            .sum();
        self.budget.check_growth(private + shared)?;
        Ok(self.clone_with_budget(self.budget.clone()))
    }

    fn clone_with_budget(&self, budget: MemoryBudget) -> Self {
        let mut clone = Self {
            budget,
            section_commitments: self.section_commitments.clone(),
            buffers: self.buffers.clone(),
            allocations: self.allocations.clone(),
            banzai: self.banzai,
            mem_slab: self.mem_slab.clone(),
            maps: self.maps.clone(),
            name_map: self.name_map.clone(),
            is_64bits: self.is_64bits,
            tlb: self.tlb.clone(),
            max_alloc_size: self.max_alloc_size,
            code_writes: self.code_writes.clone(),
            write_journal: Weak::new(),
            shared_stores: self
                .shared_stores
                .iter()
                .map(|(&id, storage)| (id, storage.deep_clone()))
                .collect::<BTreeMap<_, _>>(),
        };
        clone.attach_backings();
        clone
    }
}

impl Clone for Maps {
    fn clone(&self) -> Self {
        self.clone_with_budget(self.budget.independent())
    }
}
