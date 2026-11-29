use hx_abi::Errno;
use hx_abi::SysResult;
use super::directory::{DirectoryIdentity, DirectoryLocation};
use super::ext4;
use super::mount::resolve_mount;
use super::overlay::overlay_get;
use super::symlink::Symlink;
use super::{exists, find_symlink, has_ext4, path_is_directory, path_mode_owner, EXT4};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;

/// 在 open_dyn 等入口识别根目录路径。
pub fn is_root_path(name: &str) -> bool {
    let n = name.trim_start_matches("./").trim_start_matches('/');
    n.is_empty() || n == "."
}

pub(super) fn is_legacy_basic_mnt(name: &str) -> bool {
    let script = match name {
        "mnt" | "basic/mnt" => "basic_testcode.sh",
        "musl/basic/mnt" => "musl/basic_testcode.sh",
        "glibc/basic/mnt" => "glibc/basic_testcode.sh",
        _ => return false,
    };
    lower_inode(name).map_or(false, |inode| inode.is_file()) && exists(script)
}

/// An upper-layer directory has its own children. A whiteout or regular file
/// at an ancestor likewise makes the corresponding lower subtree unreachable.
pub(super) fn lower_inode(name: &str) -> Option<ext4::Inode> {
    let fs = EXT4.as_ref()?;
    if lower_ancestor_is_hidden(name) {
        return None;
    }
    fs.lookup(name)
}

pub(super) fn lower_ancestor_is_hidden(name: &str) -> bool {
    let mut path = name;
    while let Some((parent, _)) = path.rsplit_once('/') {
        if overlay_get(parent).is_some() {
            return true;
        }
        path = parent;
    }
    false
}

pub(super) fn lower_symlink(name: &str) -> SysResult<Option<Arc<Symlink>>> {
    let lower = EXT4
        .as_ref()
        .zip(lower_inode(name).filter(ext4::Inode::is_symlink));
    lower.map(|(fs, inode)| Symlink::lower(fs, &inode)).transpose()
}

pub(super) fn lower_dir_has_entries(path: &str) -> bool {
    match EXT4.as_ref().zip(lower_inode(path).filter(ext4::Inode::is_dir)) {
        Some((fs, inode)) => fs
            .list_dir(&inode)
            .iter()
            .any(|(child, _, _)| child != "." && child != ".."),
        None => false,
    }
}

pub(super) fn require_parent_directories(name: &str) -> SysResult<()> {
    for (separator, _) in name.match_indices('/') {
        if !path_is_directory(&name[..separator])? {
            return Err(Errno::ENOTDIR); // ENOTDIR
        }
    }
    Ok(())
}

pub fn require_directory(name: &str) -> SysResult<()> {
    require_parent_directories(name)?;
    if path_is_directory(name)? {
        Ok(())
    } else {
        Err(Errno::ENOTDIR) // ENOTDIR
    }
}

pub fn directory_is_live(directory: &DirectoryLocation) -> bool {
    let path = directory.path();
    match &directory.identity {
        DirectoryIdentity::Permanent => true,
        DirectoryIdentity::Proc(opened) => opened.upgrade().map_or(false, |opened| {
            crate::task::pid2process(opened.getpid())
                .map_or(false, |current| Arc::ptr_eq(&opened, &current))
        }),
        DirectoryIdentity::Lower => overlay_get(&path).is_none() && !lower_ancestor_is_hidden(&path),
        DirectoryIdentity::Upper(opened) => opened.is_live(),
        DirectoryIdentity::Persistent(_, node) => node.linked(),
    }
}

pub(super) fn parent_inherited_gid_and_mode(
    full_path: &str,
    mut permissions: u16,
    is_dir: bool,
) -> (u16, Option<u32>) {
    let parent = full_path.rsplit_once('/').map_or("", |(p, _)| p);
    if let Ok((pmode, _, pgid)) = path_mode_owner(parent) {
        if pmode & 0o2000 != 0 {
            if is_dir {
                permissions |= 0o2000;
            } else if permissions & 0o2000 != 0 {
                let keep_sgid = crate::task::current_task()
                    .and_then(|t| t.process.upgrade())
                    .map_or(true, |p| {
                        let inner = p.inner_exclusive_access();
                        inner.euid == 0 || inner.egid == pgid || inner.groups.contains(&pgid)
                    });
                if !keep_sgid {
                    permissions &= !0o2000;
                }
            }
            return (permissions, Some(pgid));
        }
    }
    (permissions, None)
}

pub(super) fn is_virtual_namespace(path: &str) -> bool {
    resolve_mount(path).map_or(false, |(mount, _)| mount.fs.is_virtual_namespace())
}

/// Walk components in order so a link target changes the meaning of a later `..`.
pub fn resolve_from(name: &str, base: &str, follow_final: bool) -> SysResult<String> {
    resolve_from_in_root(name, base, "", follow_final)
}

pub(crate) fn resolve_from_in_root(
    name: &str,
    base: &str,
    root: &str,
    follow_final: bool,
) -> SysResult<String> {
    let mut resolved = String::new();
    if name.starts_with('/') {
        resolved.push_str(root);
    } else {
        resolved.push_str(base);
    }
    let mut remaining: VecDeque<_> = name
        .split('/')
        .filter(|part| !part.is_empty())
        .map(String::from)
        .collect();
    let mut followed = 0;
    while let Some(part) = remaining.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            if !root.is_empty() && resolved == root {
                continue;
            }
            resolved.truncate(resolved.rfind('/').unwrap_or(0));
            continue;
        }
        let parent_end = resolved.len();
        if !resolved.is_empty() {
            resolved.push('/');
        }
        if part.len() > 255 || resolved.len() + part.len() >= 4096 {
            return Err(Errno::ENAMETOOLONG);
        }
        resolved.push_str(&part);
        let hierarchical = has_ext4() || is_virtual_namespace(&resolved);
        if (follow_final || !remaining.is_empty()) && hierarchical {
            if let Some(link) = find_symlink(&resolved)? {
                followed += 1;
                if followed > 40 {
                    return Err(Errno::ELOOP);
                }
                let target =
                    core::str::from_utf8(link.link_target().unwrap()).map_err(|_| Errno::EILSEQ)?;
                if target.starts_with('/') {
                    resolved.clear();
                    resolved.push_str(root);
                } else {
                    resolved.truncate(parent_end);
                }
                if target.ends_with('/') {
                    remaining.push_front(String::from("."));
                }
                for part in target.rsplit('/').filter(|part| !part.is_empty()) {
                    remaining.push_front(String::from(part));
                }
                continue;
            }
        }
        if !remaining.is_empty() && hierarchical && !path_is_directory(&resolved)? {
            return Err(Errno::ENOTDIR);
        }
    }
    Ok(resolved)
}

pub fn resolve_path(name: &str) -> SysResult<String> {
    resolve_path_with(name, true)
}

pub fn resolve_path_with(name: &str, follow_final: bool) -> SysResult<String> {
    if name.is_empty() {
        return Err(Errno::ENOENT);
    }
    let (cwd, root) = match crate::task::current_task().and_then(|t| t.process.upgrade()) {
        Some(proc) => {
            let inner = proc.inner_exclusive_access();
            (Some(inner.cwd.clone()), inner.root.clone())
        }
        None => (None, String::new()),
    };
    if name.starts_with('/') {
        return resolve_from_in_root(name, "", &root, follow_final);
    }
    let Some(cwd) = cwd else {
        return resolve_from(name, "", follow_final);
    };
    if !directory_is_live(&cwd) {
        return Err(Errno::ENOENT);
    }
    resolve_from_in_root(name, &cwd.path(), &root, follow_final)
}
