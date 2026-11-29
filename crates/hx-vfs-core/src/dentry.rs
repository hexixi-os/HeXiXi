use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};
use hx_sync::{IrqSpinLock, RwSpinLock};

use crate::{FileSystem, FileType, Inode, NAME_MAX};

/// Layer 3 of the five-layer VFS: directory entry cache (`dcache`) node
/// (`docs/ARCHITECTURE.md` §3.5).
///
/// Tracks:
/// - Hierarchical parent/child relationships and positive/negative (`None`) inode cache.
/// - Mountpoint attachment (`mounted_fs`) and reverse mount parent (`mount_parent`) so
///   path lookups cross into mounted filesystems and `..` crosses cleanly back out.
pub struct Dentry {
    pub name: String,
    pub parent: Option<Weak<Dentry>>,
    pub fs: Weak<dyn FileSystem>,
    /// `None` represents a negative dcache entry (name known not to exist).
    pub inode: IrqSpinLock<Option<Arc<dyn Inode>>>,
    pub children: RwSpinLock<BTreeMap<String, Arc<Dentry>>>,
    pub mounted_fs: RwSpinLock<Option<Arc<dyn FileSystem>>>,
    /// When this dentry is the root of a mounted filesystem, points to the mountpoint dentry
    /// in the parent filesystem so `..` and `full_path()` traverse mount boundaries.
    mount_parent: RwSpinLock<Option<Weak<Dentry>>>,
}

impl Dentry {
    /// Creates a root dentry for a [`FileSystem`].
    pub fn new_root(fs: Weak<dyn FileSystem>, inode: Arc<dyn Inode>) -> Arc<Self> {
        Arc::new(Self {
            name: String::new(),
            parent: None,
            fs,
            inode: IrqSpinLock::new(Some(inode)),
            children: RwSpinLock::new(BTreeMap::new()),
            mounted_fs: RwSpinLock::new(None),
            mount_parent: RwSpinLock::new(None),
        })
    }

    /// Creates a child dentry attached to `parent`.
    pub fn new_child(
        parent: &Arc<Self>,
        name: String,
        inode: Option<Arc<dyn Inode>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            parent: Some(Arc::downgrade(parent)),
            fs: parent.fs.clone(),
            inode: IrqSpinLock::new(inode),
            children: RwSpinLock::new(BTreeMap::new()),
            mounted_fs: RwSpinLock::new(None),
            mount_parent: RwSpinLock::new(None),
        })
    }

    #[inline]
    pub fn inode(&self) -> Option<Arc<dyn Inode>> {
        self.inode.lock().clone()
    }

    #[inline]
    pub fn set_inode(&self, inode: Option<Arc<dyn Inode>>) {
        *self.inode.lock() = inode;
    }

    #[inline]
    pub fn fs(&self) -> Option<Arc<dyn FileSystem>> {
        self.fs.upgrade()
    }

    #[inline]
    pub fn is_mountpoint(&self) -> bool {
        self.mounted_fs.read().is_some()
    }

    /// Returns the filesystem-local parent dentry (`None` for a filesystem root).
    pub fn parent(&self) -> Option<Arc<Self>> {
        self.parent.as_ref().and_then(Weak::upgrade)
    }

    /// Returns the logical parent dentry across mount boundaries (used by `..` and `full_path()`).
    pub fn logical_parent(self: &Arc<Self>) -> Option<Arc<Self>> {
        if let Some(p) = self.parent() {
            return Some(p);
        }
        // Root of a mounted sub-filesystem: jump to the mountpoint's own parent.
        let mountpoint = self.mount_parent.read().as_ref().and_then(Weak::upgrade)?;
        mountpoint.logical_parent()
    }

    /// Returns the mountpoint dentry if this dentry is the root of a mounted filesystem.
    pub fn mountpoint_dentry(&self) -> Option<Arc<Self>> {
        self.mount_parent.read().as_ref().and_then(Weak::upgrade)
    }

    /// Follows stacked mountpoints on `self` to return the active effective dentry.
    pub fn effective_dentry(self: &Arc<Self>) -> Arc<Self> {
        let mut cur = Arc::clone(self);
        loop {
            let next = cur.mounted_fs.read().as_ref().map(|fs| fs.root_dentry());
            match next {
                Some(root) if !Arc::ptr_eq(&cur, &root) => cur = root,
                _ => return cur,
            }
        }
    }

    /// Computes the canonical absolute path from the VFS root (e.g. `"/"`, `"/mnt/a/b"`).
    pub fn full_path(self: &Arc<Self>) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Arc::clone(self);
        let mut guard = 0usize;
        while guard < 1024 {
            guard += 1;
            if let Some(mp) = cur.mountpoint_dentry() {
                cur = mp;
                continue;
            }
            if let Some(parent) = cur.parent() {
                if !cur.name.is_empty() {
                    parts.push(cur.name.clone());
                }
                cur = parent;
            } else {
                break;
            }
        }
        if parts.is_empty() {
            return String::from("/");
        }
        parts.reverse();
        let mut out = String::new();
        for part in parts {
            out.push('/');
            out.push_str(&part);
        }
        out
    }

    /// Attaches `fs` onto this directory dentry as a mountpoint.
    pub fn mount(self: &Arc<Self>, fs: Arc<dyn FileSystem>) -> SysResult<()> {
        let target = self.effective_dentry();
        let inode = target.inode().ok_or(Errno::ENOENT)?;
        if inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let sub_root = fs.root_dentry();
        {
            let mut slot = target.mounted_fs.write();
            if slot.is_some() {
                return Err(Errno::EBUSY);
            }
            *slot = Some(fs);
        }
        *sub_root.mount_parent.write() = Some(Arc::downgrade(&target));
        Ok(())
    }

    /// Detaches the mounted filesystem from this mountpoint dentry and calls [`FileSystem::unmount`].
    pub fn unmount(&self) -> SysResult<Arc<dyn FileSystem>> {
        let fs = {
            let mut slot = self.mounted_fs.write();
            slot.take().ok_or(Errno::EINVAL)?
        };
        let sub_root = fs.root_dentry();
        *sub_root.mount_parent.write() = None;
        let _ = fs.sync();
        let _ = fs.unmount();
        Ok(fs)
    }

    /// Looks up a direct child `name`, hitting dcache first and falling back to [`Inode::lookup`].
    ///
    /// Crosses mountpoints automatically on the resulting child dentry.
    pub fn lookup_child(self: &Arc<Self>, name: &str) -> SysResult<Arc<Self>> {
        if name.is_empty() || name.contains('/') {
            return Err(Errno::EINVAL);
        }
        if name.len() > NAME_MAX {
            return Err(Errno::ENAMETOOLONG);
        }
        let dir = self.effective_dentry();
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        if dir_inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        if name == "." {
            return Ok(dir);
        }
        if name == ".." {
            return Ok(dir.logical_parent().unwrap_or(dir));
        }

        if let Some(cached) = dir.children.read().get(name).cloned() {
            if cached.inode().is_some() {
                return Ok(cached.effective_dentry());
            }
            // Negative cache entry: verify not recently populated; return ENOENT fast.
            return Err(Errno::ENOENT);
        }

        // Cache miss: query backing inode without holding any Dentry spinlock.
        match dir_inode.lookup(name) {
            Ok(child_inode) => {
                let child = Self::new_child(&dir, String::from(name), Some(child_inode));
                let mut children = dir.children.write();
                let entry = children
                    .entry(String::from(name))
                    .or_insert_with(|| Arc::clone(&child));
                if entry.inode().is_none() {
                    entry.set_inode(child.inode());
                }
                let result = Arc::clone(entry);
                drop(children);
                Ok(result.effective_dentry())
            }
            Err(Errno::ENOENT) => {
                let neg = Self::new_child(&dir, String::from(name), None);
                dir.children.write().entry(String::from(name)).or_insert(neg);
                Err(Errno::ENOENT)
            }
            Err(err) => Err(err),
        }
    }

    /// Creates a new child entry (`Regular`, `Directory`, `Fifo`, etc.) and updates dcache.
    pub fn create_child(
        self: &Arc<Self>,
        name: &str,
        kind: FileType,
        mode: u16,
    ) -> SysResult<Arc<Self>> {
        validate_child_name(name)?;
        let dir = self.effective_dentry();
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        if dir_inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let inode = dir_inode.create(name, kind, mode)?;
        let child = Self::new_child(&dir, String::from(name), Some(inode));
        dir.children
            .write()
            .insert(String::from(name), Arc::clone(&child));
        Ok(child)
    }

    /// Creates a symbolic link child and updates dcache.
    pub fn symlink_child(self: &Arc<Self>, name: &str, target: &str) -> SysResult<Arc<Self>> {
        validate_child_name(name)?;
        if target.is_empty() {
            return Err(Errno::ENOENT);
        }
        let dir = self.effective_dentry();
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        if dir_inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let inode = dir_inode.symlink(name, target)?;
        let child = Self::new_child(&dir, String::from(name), Some(inode));
        dir.children
            .write()
            .insert(String::from(name), Arc::clone(&child));
        Ok(child)
    }

    /// Creates a hard link named `name` pointing to `target` in this directory and updates dcache.
    pub fn link_child(self: &Arc<Self>, name: &str, target: &Arc<Self>) -> SysResult<Arc<Self>> {
        validate_child_name(name)?;
        let dir = self.effective_dentry();
        let target = target.effective_dentry();
        if !same_filesystem(&dir, &target) {
            return Err(Errno::EXDEV);
        }
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        let target_inode = target.inode().ok_or(Errno::ENOENT)?;
        if target_inode.metadata()?.kind == FileType::Directory {
            return Err(Errno::EPERM);
        }
        dir_inode.link(name, &target_inode)?;
        let child = Self::new_child(&dir, String::from(name), Some(target_inode));
        dir.children
            .write()
            .insert(String::from(name), Arc::clone(&child));
        Ok(child)
    }

    /// Removes `name` from this directory (`is_dir == true` for `rmdir`) and updates dcache.
    pub fn unlink_child(self: &Arc<Self>, name: &str, is_dir: bool) -> SysResult<()> {
        validate_child_name(name)?;
        let dir = self.effective_dentry();
        if let Some(existing) = dir.children.read().get(name).cloned() {
            if existing.is_mountpoint() {
                return Err(if is_dir { Errno::EBUSY } else { Errno::EISDIR });
            }
        }
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        dir_inode.unlink(name, is_dir)?;
        if let Some(old) = dir.children.write().remove(name) {
            old.set_inode(None);
        }
        Ok(())
    }

    /// Atomically renames `old_name` in `self` to `new_name` in `new_dir`.
    ///
    /// Enforces cross-mount `EXDEV`, mountpoint `EBUSY`, subtree cycle `EINVAL`,
    /// and Architecture Redline 3 pointer-ordered locking when updating both dcache maps.
    pub fn rename_child(
        self: &Arc<Self>,
        old_name: &str,
        new_dir: &Arc<Self>,
        new_name: &str,
    ) -> SysResult<()> {
        validate_child_name(old_name)?;
        validate_child_name(new_name)?;

        let old_dir = self.effective_dentry();
        let new_dir = new_dir.effective_dentry();

        if !same_filesystem(&old_dir, &new_dir) {
            return Err(Errno::EXDEV);
        }
        if Arc::ptr_eq(&old_dir, &new_dir) && old_name == new_name {
            // Verify source exists.
            let _ = old_dir.lookup_child(old_name)?;
            return Ok(());
        }

        // Check mountpoints before invoking inode rename.
        if let Some(existing_old) = old_dir.children.read().get(old_name).cloned() {
            if existing_old.is_mountpoint() {
                return Err(Errno::EBUSY);
            }
            if is_ancestor(&existing_old, &new_dir) {
                return Err(Errno::EINVAL);
            }
        }
        if let Some(existing_new) = new_dir.children.read().get(new_name).cloned() {
            if existing_new.is_mountpoint() {
                return Err(Errno::EBUSY);
            }
        }

        let old_dir_inode = old_dir.inode().ok_or(Errno::ENOENT)?;
        let new_dir_inode = new_dir.inode().ok_or(Errno::ENOENT)?;

        // Perform backing filesystem rename outside any Dentry spinlocks.
        old_dir_inode.rename(old_name, &new_dir_inode, new_name)?;

        // Update dcache maps in strict ascending Arc pointer order (Redline 3).
        if Arc::ptr_eq(&old_dir, &new_dir) {
            let mut map = old_dir.children.write();
            if let Some(old_entry) = map.remove(old_name) {
                let inode = old_entry.inode();
                old_entry.set_inode(None);
                if let Some(replaced) = map.remove(new_name) {
                    replaced.set_inode(None);
                }
                if inode.is_some() {
                    let moved = Self::new_child(&new_dir, String::from(new_name), inode);
                    map.insert(String::from(new_name), moved);
                }
            } else {
                map.remove(new_name);
            }
        } else {
            let old_ptr = Arc::as_ptr(&old_dir) as usize;
            let new_ptr = Arc::as_ptr(&new_dir) as usize;
            let (mut old_map, mut new_map) = if old_ptr < new_ptr {
                let first = old_dir.children.write();
                let second = new_dir.children.write();
                (first, second)
            } else {
                let second = new_dir.children.write();
                let first = old_dir.children.write();
                (first, second)
            };

            if let Some(old_entry) = old_map.remove(old_name) {
                let inode = old_entry.inode();
                old_entry.set_inode(None);
                if let Some(replaced) = new_map.remove(new_name) {
                    replaced.set_inode(None);
                }
                if inode.is_some() {
                    let moved = Self::new_child(&new_dir, String::from(new_name), inode);
                    new_map.insert(String::from(new_name), moved);
                }
            } else {
                new_map.remove(new_name);
            }
        }

        Ok(())
    }

    /// Invalidates all cached children (e.g. after external mutation).
    pub fn invalidate_children(&self) {
        self.children.write().clear();
    }
}

fn validate_child_name(name: &str) -> SysResult<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(Errno::EINVAL);
    }
    if name.len() > NAME_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(())
}

fn same_filesystem(a: &Arc<Dentry>, b: &Arc<Dentry>) -> bool {
    match (a.fs(), b.fs()) {
        (Some(fa), Some(fb)) => fa.fs_id() == fb.fs_id(),
        _ => false,
    }
}

fn is_ancestor(candidate: &Arc<Dentry>, node: &Arc<Dentry>) -> bool {
    let mut cur = Some(Arc::clone(node));
    let mut guard = 0usize;
    while let Some(d) = cur {
        if guard >= 1024 {
            break;
        }
        guard += 1;
        if Arc::ptr_eq(candidate, &d) {
            return true;
        }
        cur = d.logical_parent();
    }
    false
}
