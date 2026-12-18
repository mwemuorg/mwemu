//! Bounded observation of committed writes to guest memory.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use super::Maps;

/// Host-local backing identity and byte offset. Aliases share an ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackingLocation {
    pub id: u64,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOrigin {
    /// Guest virtual address used by the CPU, an API handler or a host memory accessor.
    Mapped(u64),
    /// Bytes published to mapped pages from a guest file descriptor.
    FileSync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryWrite {
    /// Strictly increasing within this session, starting at one.
    pub generation: u64,
    pub backing: BackingLocation,
    pub len: usize,
    pub origin: WriteOrigin,
    /// At least one byte in the recorded span had a different value.
    pub changed: bool,
}

impl MemoryWrite {
    /// Does this write intersect a range within the same backing, such as a decoded instruction?
    pub fn overlaps(&self, start: BackingLocation, len: usize) -> bool {
        self.backing.id == start.id
            && len != 0
            && self.len != 0
            && self.backing.offset < start.offset.saturating_add(len as u64)
            && start.offset < self.backing.offset.saturating_add(self.len as u64)
    }
}

#[derive(Debug)]
pub struct MemoryWrites {
    pub missed: u64,
    pub writes: Vec<MemoryWrite>,
}

/// Cloning a cursor gives the new reader the same starting position.
#[derive(Clone)]
pub struct MemoryWriteCursor {
    journal: Rc<RefCell<Journal>>,
    position: u64,
}

impl MemoryWriteCursor {
    /// Maximum number of write events retained per observation session.
    pub const CAPACITY: usize = 4096;

    /// Return retained writes in commit order and advance only this reader.
    pub fn read(&mut self) -> MemoryWrites {
        let journal = self.journal.borrow();
        let pending = journal.generation - self.position;
        let count = pending.min(journal.history.len() as u64) as usize;
        let writes = journal
            .history
            .range(journal.history.len() - count..)
            .copied()
            .collect();
        self.position = journal.generation;
        MemoryWrites {
            missed: pending - count as u64,
            writes,
        }
    }

    /// Resolve a guest address (for example an instruction PC) in this session.
    pub fn location(&self, maps: &Maps, address: u64) -> Option<BackingLocation> {
        if !maps.write_journal.ptr_eq(&Rc::downgrade(&self.journal)) {
            return None;
        }
        let map = maps.get_mem_by_addr(address)?;
        map.write_location(address)
    }
}

impl Maps {
    /// Subscribe to future writes. The last cursor's drop releases the history.
    pub fn observe_writes(&mut self) -> MemoryWriteCursor {
        if let Some(journal) = self.write_journal.upgrade() {
            let position = journal.borrow().generation;
            return MemoryWriteCursor { journal, position };
        }
        let journal = Rc::new(RefCell::new(Journal::default()));
        self.attach_write_journal(Rc::downgrade(&journal));
        MemoryWriteCursor {
            journal,
            position: 0,
        }
    }

    pub(crate) fn follow_write_observers(&mut self, current: &Maps) {
        if current.write_journal.strong_count() != 0
            && !self.write_journal.ptr_eq(&current.write_journal)
        {
            self.attach_write_journal(current.write_journal.clone());
        }
    }

    fn attach_write_journal(&mut self, journal: Weak<RefCell<Journal>>) {
        self.write_journal = journal;
        for (_, mem) in &mut self.mem_slab {
            mem.private_writes = WriteSource::new(&self.write_journal);
        }
        for store in self.shared_stores.values() {
            store.observe(&self.write_journal);
        }
    }
}

#[derive(Default)]
pub(super) struct Journal {
    history: VecDeque<MemoryWrite>,
    generation: u64,
}

#[derive(Default)]
pub(super) struct WriteSource {
    journal: Weak<RefCell<Journal>>,
    id: u64,
    offset: u64,
}

// A cloned private map has independent bytes. Its owner can start a new session.
impl Clone for WriteSource {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl WriteSource {
    pub(super) fn new(journal: &Weak<RefCell<Journal>>) -> Self {
        static NEXT_BACKING_ID: AtomicU64 = AtomicU64::new(1);
        if journal.strong_count() == 0 {
            return Self::default();
        }
        Self {
            journal: journal.clone(),
            id: NEXT_BACKING_ID.fetch_add(1, Ordering::Relaxed),
            offset: 0,
        }
    }

    pub(super) fn renew(&mut self) {
        *self = Self::new(&self.journal);
    }

    pub(super) fn tail(&self, offset: usize) -> Self {
        Self {
            journal: self.journal.clone(),
            id: self.id,
            offset: self.offset + offset as u64,
        }
    }

    pub(super) fn location(&self, offset: usize) -> Option<BackingLocation> {
        (self.journal.strong_count() != 0).then(|| BackingLocation {
            id: self.id,
            offset: self.offset + offset as u64,
        })
    }

    pub(super) fn write(
        &self,
        target: &mut [u8],
        offset: usize,
        update: WriteData<'_>,
        origin: WriteOrigin,
    ) {
        let journal = self.journal.upgrade().filter(|_| !target.is_empty());
        let changed = journal.is_some() && update.differs(target);
        update.apply(target);
        if let Some(journal) = journal {
            let mut journal = journal.borrow_mut();
            if journal.history.len() == MemoryWriteCursor::CAPACITY {
                journal.history.pop_front();
            }
            journal.generation += 1;
            let generation = journal.generation;
            journal.history.push_back(MemoryWrite {
                generation,
                backing: BackingLocation {
                    id: self.id,
                    offset: self.offset + offset as u64,
                },
                len: target.len(),
                origin,
                changed,
            });
        }
    }

    /// File synchronization supplies a whole buffer, including untouched bytes.
    pub(super) fn publish_file_changes(
        &self,
        target: &mut [u8],
        offset: usize,
        update: WriteData<'_>,
    ) -> bool {
        if !update.differs(target) {
            return false;
        }
        if self.journal.strong_count() == 0 {
            update.apply(target);
            return true;
        }
        let mut i = 0;
        while i < target.len() {
            if target[i] == update.byte(i) {
                i += 1;
                continue;
            }
            let first = i;
            while i < target.len() && target[i] != update.byte(i) {
                i += 1;
            }
            let part = match update {
                WriteData::Bytes(bytes) => WriteData::Bytes(&bytes[first..i]),
                fill => fill,
            };
            self.write(
                &mut target[first..i],
                offset + first,
                part,
                WriteOrigin::FileSync,
            );
        }
        true
    }
}

#[derive(Clone, Copy)]
pub(super) enum WriteData<'a> {
    Bytes(&'a [u8]),
    Fill(u8),
}

impl WriteData<'_> {
    fn byte(self, index: usize) -> u8 {
        match self {
            Self::Bytes(bytes) => bytes[index],
            Self::Fill(value) => value,
        }
    }

    fn differs(self, target: &[u8]) -> bool {
        match self {
            Self::Bytes(bytes) => target != bytes,
            Self::Fill(value) => target.iter().any(|&byte| byte != value),
        }
    }

    fn apply(self, target: &mut [u8]) {
        match self {
            Self::Bytes(bytes) => target.copy_from_slice(bytes),
            Self::Fill(value) => target.fill(value),
        }
    }
}
