use soft_canonicalize::soft_canonicalize;
use std::io;
use std::path::{Path, PathBuf};

/// Translate a guest Unix path into a host path jailed under `rootfs`.
///
/// Returns `Err(PermissionDenied)` if the resolved path escapes the jail
/// (e.g. via `..` or symlinks).  Returns `Err(NotFound)` when no rootfs
/// is configured — callers should treat that as "file doesn't exist".
pub fn translate_unix(rootfs: &Option<PathBuf>, guest: &str) -> io::Result<PathBuf> {
    let root = rootfs.as_ref().ok_or(io::ErrorKind::NotFound)?;
    let relative = guest.strip_prefix('/').unwrap_or(guest);
    if relative.is_empty() {
        let resolved = soft_canonicalize(root)?;
        return Ok(resolved);
    }

    let root_resolved = soft_canonicalize(root)?;
    let mut path = root_resolved.clone();

    for component in Path::new(relative).components() {
        match component {
            std::path::Component::Normal(name) => {
                path.push(name);
                path = soft_canonicalize(&path)?;
                if !path.starts_with(&root_resolved) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            std::path::Component::ParentDir => {
                path.pop();
                path = soft_canonicalize(&path)?;
                if !path.starts_with(&root_resolved) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            std::path::Component::CurDir => {}
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn no_rootfs_returns_not_found() {
        let result = translate_unix(&None, "/etc/passwd");
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn simple_path_resolves_inside_jail() {
        let tmp = tempfile::tempdir().unwrap();
        let root = soft_canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("lib64")).unwrap();
        fs::write(root.join("lib64/ld.so"), b"fake").unwrap();

        let rootfs = Some(root.clone());
        let resolved = translate_unix(&rootfs, "/lib64/ld.so").unwrap();
        assert!(resolved.starts_with(&root));
        assert!(resolved.ends_with("ld.so"));
    }

    #[test]
    fn dotdot_escape_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir_all(&root).unwrap();

        let rootfs = Some(root);
        let result = translate_unix(&rootfs, "/../../etc/passwd");
        assert!(result.is_err());
    }

    #[test]
    fn root_path_returns_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let rootfs = Some(root.clone());
        let resolved = translate_unix(&rootfs, "/").unwrap();
        assert_eq!(resolved, soft_canonicalize(&root).unwrap());
    }
}
