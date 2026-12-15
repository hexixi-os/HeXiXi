use alloc::borrow::Cow;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};

use crate::{Dentry, FileType, MAX_SYMLINK_DEPTH, NAME_MAX, PATH_MAX};

/// A successful name walk, with the parent and basename available for creation.
pub enum PathLookup {
    Existing(Arc<Dentry>),
    Missing { parent: Arc<Dentry>, name: String },
}

/// Resolves `path` starting from `root` (for leading `'/'`) or `cwd` (relative paths).
///
/// Handles `.`, `..` (including mountpoint exit), trailing `/` (requiring directory),
/// mountpoint traversal, and symlink expansion up to [`MAX_SYMLINK_DEPTH`] (returning `ELOOP`).
pub fn resolve_path(
    root: &Arc<Dentry>,
    cwd: &Arc<Dentry>,
    path: &str,
    follow_final: bool,
) -> SysResult<Arc<Dentry>> {
    match resolve_lookup(root, cwd, path, follow_final)? {
        PathLookup::Existing(dentry) => Ok(dentry),
        PathLookup::Missing { .. } => Err(Errno::ENOENT),
    }
}

/// Resolves existing parents and returns a missing final component to create callers.
pub fn resolve_lookup(
    root: &Arc<Dentry>,
    cwd: &Arc<Dentry>,
    path: &str,
    follow_final: bool,
) -> SysResult<PathLookup> {
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    if path.len() >= PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }

    let root = root.effective_dentry();
    let must_be_dir = path.ends_with('/');
    let mut current = if path.starts_with('/') {
        Arc::clone(&root)
    } else {
        cwd.effective_dentry()
    };

    // Borrow the original path. Only symlink expansions need owned
    // components; consume them before resuming the untouched suffix.
    let mut original = path.split('/').filter(|part| !part.is_empty()).peekable();
    let mut expanded = Vec::<String>::new();
    let mut followed = 0usize;

    loop {
        let part = match expanded.pop() {
            Some(target) => Cow::Owned(target),
            None => match original.next() {
                Some(name) => Cow::Borrowed(name),
                None => break,
            },
        };
        if part == "." {
            continue;
        }
        if part == ".." {
            if !Arc::ptr_eq(&current, &root) {
                if let Some(parent) = current.logical_parent() {
                    current = parent.effective_dentry();
                }
            }
            continue;
        }
        if part.len() > NAME_MAX {
            return Err(Errno::ENAMETOOLONG);
        }

        let is_final = expanded.is_empty() && original.peek().is_none();
        let next = match current.lookup_child(&part) {
            Ok(next) => next,
            Err(Errno::ENOENT) if is_final => {
                return Ok(PathLookup::Missing { parent: current, name: part.into_owned() });
            }
            Err(err) => return Err(err),
        };
        let should_follow = !is_final || follow_final || must_be_dir;

        if let Some(inode) = next.inode() {
            let kind = inode.metadata()?.kind;
            if kind == FileType::Symlink && should_follow {
                followed += 1;
                if followed > MAX_SYMLINK_DEPTH {
                    return Err(Errno::ELOOP);
                }
                let target_bytes = inode.readlink_bytes()?;
                let target = core::str::from_utf8(&target_bytes).map_err(|_| Errno::EILSEQ)?;
                if target.is_empty() {
                    return Err(Errno::ENOENT);
                }
                if target.starts_with('/') {
                    current = Arc::clone(&root);
                }
                if target.ends_with('/') {
                    expanded.push(String::from("."));
                }
                for comp in target.rsplit('/').filter(|c| !c.is_empty()) {
                    expanded.push(String::from(comp));
                }
                continue;
            }
            if !is_final && kind != FileType::Directory {
                return Err(Errno::ENOTDIR);
            }
        }

        current = next;
    }

    if must_be_dir {
        let inode = current.inode().ok_or(Errno::ENOENT)?;
        if inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
    }

    Ok(PathLookup::Existing(current))
}

/// Resolves the parent directory of `path` and returns `(parent_dentry, final_component)`.
///
/// Follows symlinks on all parent components, does not follow a symlink at the final component.
pub fn resolve_parent(
    root: &Arc<Dentry>,
    cwd: &Arc<Dentry>,
    path: &str,
) -> SysResult<(Arc<Dentry>, String)> {
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    if path.len() >= PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }

    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Errno::EBUSY);
    }

    let (parent_path, leaf) = match trimmed.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((dir, name)) => (dir, name),
        None => (".", trimmed),
    };

    if leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(Errno::EINVAL);
    }
    if leaf.len() > NAME_MAX {
        return Err(Errno::ENAMETOOLONG);
    }

    let parent = resolve_path(root, cwd, parent_path, true)?;
    let inode = parent.inode().ok_or(Errno::ENOENT)?;
    if inode.metadata()?.kind != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    Ok((parent, String::from(leaf)))
}
