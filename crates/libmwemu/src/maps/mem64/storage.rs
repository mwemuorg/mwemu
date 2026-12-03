use crate::maps::mem64::Mem64;
use crate::maps::shared::{SharedStorage, SharedView};
use crate::maps::writes::{WriteData, WriteOrigin};
use std::borrow::Cow;

impl Mem64 {
    pub(crate) fn bind_shared(&mut self, view: SharedView, storage: SharedStorage) {
        self.mem = Vec::new();
        self.charge.record(0);
        self.view = Some(view);
        self.shared = Some(storage);
    }

    pub(crate) fn shared_view(&self) -> Option<SharedView> {
        self.view
    }

    pub(crate) fn shared_tail(&self, address: u64) -> Option<(SharedView, SharedStorage)> {
        let mut view = self.view?;
        view.offset += (address - self.base_addr) as usize;
        Some((view, self.shared.as_ref()?.clone()))
    }

    pub(crate) fn with_backing<T>(&self, read: impl FnOnce(&[u8]) -> T) -> T {
        if let (Some(view), Some(shared)) = (self.view, &self.shared) {
            let bytes = shared.bytes.borrow();
            read(&bytes[view.offset..view.offset + self.size()])
        } else {
            read(&self.mem)
        }
    }

    /// Inspect backing bytes without applying guest access permissions.
    pub fn get_bytes_range(&self, offset: usize, size: usize) -> Option<Cow<'_, [u8]>> {
        if offset.checked_add(size)? > self.size() {
            return None;
        }
        Some(self.backing_bytes(offset, size))
    }

    pub(crate) fn backing_bytes(&self, offset: usize, size: usize) -> Cow<'_, [u8]> {
        if self.view.is_some() {
            Cow::Owned(self.with_backing(|bytes| bytes[offset..offset + size].to_vec()))
        } else {
            Cow::Borrowed(&self.mem[offset..offset + size])
        }
    }

    pub(crate) fn write_backing(&mut self, offset: usize, bytes: &[u8]) {
        self.update_backing(offset, bytes.len(), WriteData::Bytes(bytes));
    }

    pub(super) fn update_backing(&mut self, offset: usize, len: usize, update: WriteData<'_>) {
        if len == 0 {
            return;
        }
        let origin = WriteOrigin::Mapped(self.base_addr + offset as u64);
        if let (Some(view), Some(shared)) = (self.view, &self.shared) {
            shared.write(view.offset + offset, len, update, origin);
        } else {
            self.private_writes
                .write(&mut self.mem[offset..offset + len], offset, update, origin);
        }
    }
}
