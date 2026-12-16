//! A descriptor number belongs to one process. Its open description survives
//! dup, fork and descriptor reuse until the last reference is closed.

use std::collections::BTreeMap;
use std::mem;

use serde::{Deserialize, Serialize};

use super::{MAX_DESCRIPTORS, O_ACCMODE, OpenFile};
use crate::emu::Emu;
use crate::syscall::linux::constants::errors::{EBADF, EMFILE, ENOSYS, ENOTSOCK};
use crate::syscall::linux::constants::io::*;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Descriptor {
    id: u64,
    close_on_exec: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Resource {
    Node(OpenFile),
    Stream(u32),
    Host { path: String, offset: u64 },
    PipeReader { bytes: Vec<u8> },
    PipeWriter { reader: u64 },
    Event { value: u64, semaphore: bool },
    Socket { local: Vec<u8>, peer: Vec<u8> },
    Epoll,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Description {
    resource: Resource,
    status: u32,
    links: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct SavedDescriptors(BTreeMap<u32, Descriptor>);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct FileTable {
    descriptors: BTreeMap<u32, Descriptor>,
    descriptions: BTreeMap<u64, Description>,
    next: u64,
}

impl Emu {
    // CLONE_VM shares memory. Only CLONE_FILES shares descriptor numbers.
    // Park the inactive tables and keep all open descriptions in one store.
    pub(crate) fn copy_linux_descriptors(&mut self, group: u64) {
        let copy = self.linux_fds_mut().inherit();
        self.processes.linux.parked_files.insert(group, copy);
    }

    pub(crate) fn select_linux_descriptors(&mut self, group: u64) {
        let active = self.processes.linux.active_files;
        if active == group {
            return;
        }
        let Some(mut incoming) = self.processes.linux.parked_files.remove(&group) else {
            return;
        };
        mem::swap(&mut self.linux_fds_mut().descriptors, &mut incoming.0);
        self.processes.linux.active_files = group;
        if self
            .threads
            .iter()
            .any(|t| !t.suspended && t.linux.files == active)
        {
            self.processes.linux.parked_files.insert(active, incoming);
        } else {
            self.release_linux_descriptors(incoming);
        }
    }

    pub(crate) fn release_linux_descriptors(&mut self, saved: SavedDescriptors) {
        let inodes = self.linux_fds_mut().discard(saved);
        if let Some(files) = &mut self.linux_files {
            for inode in inodes {
                files.release(inode);
            }
        }
    }

    pub(crate) fn discard_parked_descriptors(&mut self) {
        for saved in mem::take(&mut self.processes.linux.parked_files).into_values() {
            self.release_linux_descriptors(saved);
        }
    }

    pub(crate) fn linux_fds(&self) -> &FileTable {
        self.linux_files
            .as_ref()
            .map_or(&self.processes.default_fds, |files| &files.open)
    }

    pub(crate) fn linux_fds_mut(&mut self) -> &mut FileTable {
        self.linux_files
            .as_mut()
            .map_or(&mut self.processes.default_fds, |files| &mut files.open)
    }
}

impl FileTable {
    pub(crate) fn with_stdio() -> Self {
        let mut table = Self::default();
        for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
            let mode = if fd == STDIN_FILENO {
                O_RDONLY
            } else {
                O_WRONLY
            };
            table.install(fd, Resource::Stream(fd), mode as u32);
        }
        table
    }

    fn install(&mut self, fd: u32, resource: Resource, flags: u32) -> u64 {
        self.next += 1;
        let id = self.next;
        self.descriptors.insert(
            fd,
            Descriptor {
                id,
                close_on_exec: flags & O_CLOEXEC != 0,
            },
        );
        self.descriptions.insert(
            id,
            Description {
                resource,
                status: flags & !O_CLOEXEC,
                links: 1,
            },
        );
        id
    }

    pub(super) fn insert(&mut self, fd: u32, mut file: OpenFile) {
        let flags = file.flags;
        file.flags &= !O_CLOEXEC;
        self.install(
            fd,
            Resource::Node(file),
            flags & (O_ACCMODE | O_APPEND | O_NONBLOCK | O_CLOEXEC),
        );
    }

    pub(super) fn next_fd(&self) -> Result<u32, u64> {
        (0..MAX_DESCRIPTORS as u32)
            .find(|fd| !self.descriptors.contains_key(fd))
            .ok_or(EMFILE)
    }

    pub(crate) fn allocate(&mut self, resource: Resource, flags: u32) -> u64 {
        let fd = match self.next_fd() {
            Ok(fd) => fd,
            Err(error) => return error,
        };
        self.install(fd, resource, flags);
        fd as u64
    }

    pub(crate) fn pipe(&mut self, flags: u32) -> Result<[u32; 2], u64> {
        let mut free = (0..MAX_DESCRIPTORS as u32).filter(|fd| !self.descriptors.contains_key(fd));
        let input = free.next().ok_or(EMFILE)?;
        let output = free.next().ok_or(EMFILE)?;
        // Keep the peer's description ID. The guest can immediately reuse a closed fd.
        let reader = self.install(input, Resource::PipeReader { bytes: Vec::new() }, flags);
        self.install(
            output,
            Resource::PipeWriter { reader },
            flags | O_WRONLY as u32,
        );
        Ok([input, output])
    }

    pub(super) fn description_id(&self, fd: u32) -> Option<u64> {
        self.descriptors.get(&fd).map(|d| d.id)
    }

    pub(crate) fn resource(&self, fd: u32) -> Option<&Resource> {
        let id = self.description_id(fd)?;
        Some(&self.descriptions.get(&id)?.resource)
    }

    pub(crate) fn resource_mut(&mut self, fd: u32) -> Option<&mut Resource> {
        let id = self.description_id(fd)?;
        self.by_id_mut(id)
    }

    pub(crate) fn by_id_mut(&mut self, id: u64) -> Option<&mut Resource> {
        Some(&mut self.descriptions.get_mut(&id)?.resource)
    }

    pub(crate) fn same_description(&self, a: u32, b: u32) -> bool {
        self.descriptors
            .get(&a)
            .zip(self.descriptors.get(&b))
            .is_some_and(|(first, second)| first.id == second.id)
    }

    pub(crate) fn has_writer(&self, fd: u32) -> bool {
        let Some(input) = self.descriptors.get(&fd) else {
            return false;
        };
        self.descriptions.values().any(
            |entry| matches!(entry.resource, Resource::PipeWriter {reader} if reader == input.id),
        )
    }

    pub(crate) fn socket(&self, fd: u32) -> Result<(), u64> {
        match self.resource(fd) {
            Some(Resource::Socket { .. }) => Ok(()),
            Some(_) => Err(ENOTSOCK),
            None => Err(EBADF),
        }
    }

    pub(crate) fn open_host(&mut self, path: &str, flags: u32) -> u64 {
        self.allocate(
            Resource::Host {
                path: path.to_owned(),
                offset: 0,
            },
            flags,
        )
    }

    pub(crate) fn open_socket(&mut self, kind: u32) -> u64 {
        self.allocate(
            Resource::Socket {
                local: Vec::new(),
                peer: Vec::new(),
            },
            kind & (O_CLOEXEC | O_NONBLOCK) | O_RDWR as u32,
        )
    }

    pub(crate) fn host_path(&self, fd: u32) -> Option<&str> {
        match self.resource(fd)? {
            Resource::Host { path, .. } => Some(path),
            _ => None,
        }
    }

    pub(super) fn get(&self, fd: &u32) -> Option<&OpenFile> {
        match self.resource(*fd)? {
            Resource::Node(file) => Some(file),
            _ => None,
        }
    }

    pub(super) fn get_mut(&mut self, fd: &u32) -> Option<&mut OpenFile> {
        match self.resource_mut(*fd)? {
            Resource::Node(file) => Some(file),
            _ => None,
        }
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &OpenFile> {
        self.descriptions
            .values()
            .filter_map(|description| match &description.resource {
                Resource::Node(file) => Some(file),
                _ => None,
            })
    }

    pub(crate) fn status(&self, fd: u32) -> Result<u32, u64> {
        let descriptor = self.descriptors.get(&fd).ok_or(EBADF)?;
        self.descriptions
            .get(&descriptor.id)
            .map(|entry| entry.status)
            .ok_or(EBADF)
    }

    pub(crate) fn fcntl(&mut self, fd: u32, command: u32, argument: u64) -> Result<u64, u64> {
        let descriptor = self.descriptors.get_mut(&fd).ok_or(EBADF)?;
        match command {
            F_GETFD => Ok(u64::from(descriptor.close_on_exec)),
            F_SETFD => {
                descriptor.close_on_exec = argument & FD_CLOEXEC != 0;
                Ok(0)
            }
            F_GETFL => Ok(self.status(fd)? as u64),
            F_SETFL => {
                const MUTABLE: u32 = O_APPEND | O_NONBLOCK;
                let entry = self.descriptions.get_mut(&descriptor.id).ok_or(EBADF)?;
                entry.status = (entry.status & !MUTABLE) | (argument as u32 & MUTABLE);
                Ok(0)
            }
            _ => Err(ENOSYS),
        }
    }

    pub(super) fn exec_fds(&self) -> Vec<u32> {
        self.descriptors
            .iter()
            .filter_map(|(&fd, d)| d.close_on_exec.then_some(fd))
            .collect()
    }

    fn release(&mut self, descriptor: Descriptor) -> Option<u64> {
        let description = self.descriptions.get_mut(&descriptor.id)?;
        description.links -= 1;
        if description.links != 0 {
            return None;
        }
        match self.descriptions.remove(&descriptor.id)?.resource {
            Resource::Node(file) => Some(file.inode),
            _ => None,
        }
    }

    pub(crate) fn close(&mut self, fd: u32) -> Result<Option<u64>, u64> {
        let descriptor = self.descriptors.remove(&fd).ok_or(EBADF)?;
        Ok(self.release(descriptor))
    }

    pub(crate) fn duplicate(
        &mut self,
        source: u32,
        target: Option<u32>,
        cloexec: bool,
    ) -> Result<(u32, Option<u64>), u64> {
        let id = self.descriptors.get(&source).ok_or(EBADF)?.id;
        let target = match target {
            Some(fd) if fd == source => return Ok((source, None)),
            Some(fd) if fd >= MAX_DESCRIPTORS as u32 => return Err(EBADF),
            Some(fd) => fd,
            None => self.next_fd()?,
        };
        self.descriptions.get_mut(&id).ok_or(EBADF)?.links += 1;
        let old = self.descriptors.insert(
            target,
            Descriptor {
                id,
                close_on_exec: cloexec,
            },
        );
        Ok((target, old.and_then(|descriptor| self.release(descriptor))))
    }

    pub(crate) fn inherit(&mut self) -> SavedDescriptors {
        for fd in self.descriptors.values() {
            if let Some(description) = self.descriptions.get_mut(&fd.id) {
                description.links += 1;
            }
        }
        SavedDescriptors(self.descriptors.clone())
    }

    pub(crate) fn discard(&mut self, saved: SavedDescriptors) -> Vec<u64> {
        saved
            .0
            .into_values()
            .filter_map(|d| self.release(d))
            .collect()
    }

    pub(crate) fn restore(&mut self, saved: SavedDescriptors) -> Vec<u64> {
        let current = mem::replace(&mut self.descriptors, saved.0);
        self.discard(SavedDescriptors(current))
    }
}
