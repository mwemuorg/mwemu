use std::collections::BTreeMap;
use std::mem::replace;
use std::mem::take;

use crate::syscall::linux::constants::errors::{
    EACCES, EEXIST, EINVAL, ENOENT, ENOEXEC, ENOSPC, ENOTDIR,
};

use super::{
    AT_FDCWD, AUXV, LinuxFiles, MAX_NODES, MAX_PATH, MAX_STORAGE, S_IFDIR, S_IFMT, S_IFREG,
    SavedDescriptors,
};

#[derive(Clone, Debug)]
pub(super) struct PendingExec {
    pub inode: u64,
    pub filename: String,
    pub argv: Vec<String>,
    pub envp: Vec<String>,
}

type ExecImage<'a> = (&'a str, &'a [u8], &'a [String], &'a [String]);

#[derive(Debug)]
pub struct LinuxFileContext {
    descriptors: SavedDescriptors,
    cwd: String,
    executable: String,
    args: Vec<String>,
    env: Vec<String>,
    executable_inode: u64,
    mappings: BTreeMap<u64, u64>,
    auxv: Option<Vec<u8>>,
}

impl LinuxFiles {
    /// Install an explicitly supplied read-only guest executable. All paths name guest files.
    pub fn mount_executable(&mut self, path: &str, image: &[u8]) -> Result<(), u64> {
        if !path.starts_with('/')
            || path.ends_with('/')
            || path.len() > MAX_PATH
            || path.split('/').any(|part| part == "." || part == "..")
        {
            return Err(EINVAL);
        }
        if !image.starts_with(b"\x7fELF") {
            return Err(ENOEXEC);
        }
        let path = self.path(AT_FDCWD, path)?;
        if self.paths.contains_key(&path) {
            return Err(EEXIST);
        }
        if image.len() > MAX_STORAGE.saturating_sub(self.allocated) {
            return Err(ENOSPC);
        }
        let mut missing = Vec::new();
        for (index, _) in path.match_indices('/').skip(1) {
            let parent = &path[..index];
            if let Some(node) = self.paths.get(parent).and_then(|id| self.nodes.get(id)) {
                if !node.directory() {
                    return Err(ENOTDIR);
                }
            } else {
                missing.push(parent.to_owned());
            }
        }
        if self.nodes.len() + missing.len() + 1 > MAX_NODES {
            return Err(ENOSPC);
        }
        for dir in missing {
            self.add_node(dir, S_IFDIR | 0o555, Vec::new(), false, true);
        }
        self.add_node(path, S_IFREG | 0o555, image.to_vec(), false, true);
        self.allocated += image.len();
        Ok(())
    }

    pub(crate) fn executable_bytes(&self, path: &str) -> Result<&[u8], u64> {
        let inode = self.lookup(&self.path(AT_FDCWD, path)?)?;
        let node = self.nodes.get(&inode).ok_or(ENOENT)?;
        if node.mode & S_IFMT != S_IFREG || node.mode & 0o111 == 0 {
            return Err(EACCES);
        }
        Ok(&node.bytes)
    }

    pub(crate) fn exec_request(&self) -> Option<ExecImage<'_>> {
        let request = self.pending_exec.as_ref()?;
        let node = self.nodes.get(&request.inode)?;
        Some((&request.filename, &node.bytes, &request.argv, &request.envp))
    }

    pub(super) fn record_exec(&mut self, inode: u64) {
        if self.nodes.get(&inode).is_some_and(|node| node.output)
            && let Some(old) = self.observed_exec.replace(inode)
        {
            self.release(old);
        }
    }

    pub fn begin_child(&mut self) -> LinuxFileContext {
        let descriptors = self.open.inherit();
        for &inode in self.mapping_stores.keys().chain([&self.executable_inode]) {
            *self.saved_inodes.entry(inode).or_default() += 1;
        }
        LinuxFileContext {
            descriptors,
            cwd: self.cwd.clone(),
            executable: self.executable.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            executable_inode: self.executable_inode,
            mappings: self.mapping_stores.clone(),
            auxv: self
                .paths
                .get(AUXV)
                .and_then(|id| self.nodes.get(id))
                .map(|node| node.bytes.clone()),
        }
    }

    fn unpin_context(&mut self, saved: &LinuxFileContext) {
        for &inode in saved.mappings.keys().chain([&saved.executable_inode]) {
            if let Some(count) = self.saved_inodes.get_mut(&inode) {
                *count -= 1;
                if *count == 0 {
                    self.saved_inodes.remove(&inode);
                    self.release(inode);
                }
            }
        }
    }

    pub(crate) fn drop_context(&mut self, saved: LinuxFileContext) {
        self.unpin_context(&saved);
        for inode in self.open.discard(saved.descriptors) {
            self.release(inode);
        }
    }

    pub fn restore_parent(&mut self, saved: LinuxFileContext) {
        let old_image = replace(&mut self.executable_inode, saved.executable_inode);
        let old_mappings = replace(&mut self.mapping_stores, saved.mappings.clone());
        self.unpin_context(&saved);
        self.release(old_image);
        for &inode in old_mappings.keys() {
            self.release(inode);
        }
        self.pending_exec = None;
        self.env = saved.env;
        self.cwd = saved.cwd;
        self.executable = saved.executable;
        self.args = saved.args;
        for inode in self.mapping_stores.keys() {
            if let Some(node) = self.nodes.get_mut(inode) {
                node.mapping_dirty = true;
            }
        }
        if let Some(inode) = self.paths.get(AUXV).copied() {
            if let Some(bytes) = saved.auxv {
                if let Some(node) = self.nodes.get_mut(&inode) {
                    node.bytes = bytes;
                }
            } else {
                self.paths.remove(AUXV);
                self.release(inode);
            }
        }
        for inode in self.open.restore(saved.descriptors) {
            self.release(inode);
        }
    }

    pub fn enter_exec(&mut self) -> Result<(), u64> {
        let request = self.pending_exec.take().ok_or(ENOEXEC)?;
        let node = self.nodes.get(&request.inode).ok_or(ENOENT)?;
        self.executable.clone_from(&node.name);
        self.env = request.envp;
        self.args = request.argv.into_iter().skip(1).collect();
        let old_image = replace(&mut self.executable_inode, request.inode);
        self.record_exec(request.inode);
        self.release(old_image);
        for (inode, _) in take(&mut self.mapping_stores) {
            self.release(inode);
        }
        for fd in self.open.exec_fds() {
            self.close(fd)?;
        }
        Ok(())
    }
}
