//! Directories created by the guest can contain files supplied by the host.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use super::information::path_identity;
use super::mutation::unlink;
use crate::emu::Emu;
use crate::windows::constants::files::FILE_ATTRIBUTE_READONLY;

pub(crate) const MAX_CREATED_ENTRIES: usize = 256;
pub(crate) type CreatedEntries = BTreeMap<String, (u32, u64)>;

// A caller can attach a populated guest root. Only entries created during
// this invocation are eligible for recursive removal, even inside that jail.
fn removable(
    created: &CreatedEntries,
    emu: &Emu,
    name: &str,
) -> Result<(PathBuf, bool), &'static str> {
    let expected = created
        .get(&name.to_lowercase())
        .ok_or("not a guest temporary entry")?;
    let fs = emu
        .windows_file_system
        .as_ref()
        .ok_or("no guest filesystem")?;
    if fs.has_reparse_component(name).unwrap_or(true)
        || fs
            .file_attributes(name)
            .is_some_and(|a| a.flags & FILE_ATTRIBUTE_READONLY as u32 != 0)
        || emu.handle_management.is_file_open(name)
    {
        return Err("guest temporary entry in use or protected");
    }
    let path = emu
        .guest_operation_path(name, true)
        .map_err(|_| "invalid guest removal path")?;
    let metadata = fs::symlink_metadata(&path).map_err(|_| "missing temporary entry")?;
    if !(metadata.is_file() || metadata.is_dir())
        || metadata.permissions().readonly()
        || path_identity(&path).ok().as_ref() != Some(expected)
    {
        return Err("guest temporary entry was replaced");
    }
    Ok((path, metadata.is_dir()))
}

pub(crate) fn remove_created_tree(
    emu: &mut Emu,
    created: &mut CreatedEntries,
    directory: String,
    recursive: bool,
) -> Result<usize, &'static str> {
    let cwd = emu.cfg.cwd_path.trim_end_matches('\\').to_lowercase();
    if cwd == directory.to_lowercase()
        || cwd.starts_with(&format!("{}\\", directory.to_lowercase()))
    {
        return Err("cannot remove the current directory");
    }
    let mut pending = vec![directory];
    let mut plan = Vec::new();
    // Preflight the complete tree, including virtual mappings. A foreign
    // entry anywhere stops the operation before the first unlink.
    while let Some(name) = pending.pop() {
        let (path, is_dir) = removable(created, emu, &name)?;
        if is_dir {
            let guest = name
                .as_str()
                .try_into()
                .map_err(|_| "invalid directory name")?;
            let mut mapped = false;
            emu.windows_file_system
                .as_ref()
                .ok_or("no guest filesystem")?
                .access_mapped_entries(&guest, |_, _| mapped = true);
            if mapped {
                return Err("directory contains a mapped file");
            }
            for item in fs::read_dir(path).map_err(|_| "cannot list guest directory")? {
                if !recursive || pending.len() + plan.len() + 1 >= created.len() {
                    return Err("nonempty directory or untracked contents");
                }
                let leaf = item
                    .map_err(|_| "cannot inspect guest entry")?
                    .file_name()
                    .into_string()
                    .map_err(|_| "invalid temporary file name")?;
                if leaf.contains(['\\', '/', ':']) {
                    return Err("invalid temporary entry");
                }
                pending.push(format!("{name}\\{leaf}"));
            }
        }
        plan.push((name, is_dir));
    }
    let count = plan.len();
    for (name, is_dir) in plan.into_iter().rev() {
        if removable(created, emu, &name)?.1 != is_dir {
            return Err("guest removal type changed");
        }
        unlink(emu, &name, is_dir).map_err(|_| "guest removal failed")?;
        created.remove(&name.to_lowercase());
    }
    Ok(count)
}
