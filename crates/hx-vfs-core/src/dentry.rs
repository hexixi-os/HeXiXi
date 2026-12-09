use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};
use hx_sync::{IrqSpinLock, RwSpinLock, SleepMutex};

use crate::{CreateSpec, FileSystem, FileType, Inode, NAME_MAX, RENAME_EXCHANGE, RENAME_NOREPLACE};

struct Location {
    name: String,
    parent: Option<Weak<Dentry>>,
    connected: bool,
}

/// Layer 3 of the five-layer VFS: directory entry cache (`dcache`) node
/// (`docs/ARCHITECTURE.md` §3.5).
///
/// Tracks:
/// - Hierarchical parent/child relationships and positive/negative (`None`) inode cache.
/// - Mountpoint attachment (`mounted_fs`) and reverse mount parent (`mount_parent`) so
///   path lookups cross into mounted filesystems and `..` crosses cleanly back out.
pub struct Dentry {
    namespace_write: Arc<SleepMutex<()>>,
    location: RwSpinLock<Location>,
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
            location: RwSpinLock::new(Location {
                name: String::new(),
                parent: None,
                connected: true,
            }),
            fs,
            namespace_write: Arc::new(SleepMutex::new(())),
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
            location: RwSpinLock::new(Location {
                name,
                parent: Some(Arc::downgrade(parent)),
                connected: inode.is_some(),
            }),
            fs: parent.fs.clone(),
            namespace_write: parent.namespace_write.clone(),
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

    pub fn name(&self) -> String {
        self.location.read().name.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.location.read().connected
    }

    fn disconnect(&self) {
        self.location.write().connected = false;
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
        self.location.read().parent.as_ref().and_then(Weak::upgrade)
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
        self.path_to(None).unwrap_or_else(|| String::from("/"))
    }

    /// Returns an absolute path within `root`, or `None` for detached/unlinked entries.
    pub fn path_from(self: &Arc<Self>, root: &Arc<Self>) -> Option<String> {
        self.path_to(Some(root))
    }

    fn path_to(self: &Arc<Self>, root: Option<&Arc<Self>>) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Arc::clone(self);
        let mut guard = 0usize;
        while guard < 1024 {
            guard += 1;
            if root.map_or(false, |base| Arc::ptr_eq(base, &cur)) {
                break;
            }
            if let Some(mp) = cur.mountpoint_dentry() {
                cur = mp;
                continue;
            }
            let (name, parent) = {
                let location = cur.location.read();
                if root.is_some() && !location.connected {
                    return None;
                }
                (location.name.clone(), location.parent.as_ref().and_then(Weak::upgrade))
            };
            if let Some(parent) = parent {
                parts.push(name);
                cur = parent;
            } else {
                if root.is_some() {
                    return None;
                }
                break;
            }
        }
        if parts.is_empty() {
            return Some(String::from("/"));
        }
        parts.reverse();
        let mut out = String::new();
        for part in parts {
            out.push('/');
            out.push_str(&part);
        }
        Some(out)
    }

    /// Attaches `fs` onto this directory dentry as a mountpoint.
    pub fn mount(self: &Arc<Self>, fs: Arc<dyn FileSystem>) -> SysResult<()> {
        let target = self.effective_dentry();
        let inode = target.inode().ok_or(Errno::ENOENT)?;
        if inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        target.attach_mount(fs)
    }

    /// Attaches a filesystem over an existing file for caller-defined mount policies.
    pub fn mount_over_file(self: &Arc<Self>, fs: Arc<dyn FileSystem>) -> SysResult<()> {
        let target = self.effective_dentry();
        target.inode().ok_or(Errno::ENOENT)?;
        target.attach_mount(fs)
    }

    fn attach_mount(self: &Arc<Self>, fs: Arc<dyn FileSystem>) -> SysResult<()> {
        let sub_root = fs.root_dentry();
        let mut slot = self.mounted_fs.write();
        let mut cover = sub_root.mount_parent.write();
        if slot.is_some() || cover.is_some() || Arc::ptr_eq(self, &sub_root) {
            return Err(Errno::EBUSY);
        }
        *cover = Some(Arc::downgrade(self));
        *slot = Some(fs);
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

        let cached = dir.children.read().get(name).cloned();
        let volatile = dir_inode.is_volatile();
        if let Some(entry) = &cached {
            if entry.is_mountpoint() {
                return Ok(entry.effective_dentry());
            }
            if !volatile {
                match entry.inode() {
                    Some(inode) if inode.is_live() => return Ok(entry.clone()),
                    None => return Err(Errno::ENOENT),
                    _ => {}
                }
            }
        }

        // Cache miss: query backing inode without holding any Dentry spinlock.
        match dir_inode.lookup(name) {
            Ok(child_inode) => {
                if let Some(entry) = &cached {
                    if entry.inode().map_or(false, |inode| {
                        inode.ino() == child_inode.ino() && inode.is_live()
                    }) {
                        return Ok(entry.clone());
                    }
                }
                let child = Self::new_child(&dir, String::from(name), Some(child_inode));
                let mut children = dir.children.write();
                let current = children.get(name);
                let unchanged = match (current, &cached) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                if !unchanged {
                    if let Some(entry) = current.filter(|entry| entry.inode().is_some()).cloned() {
                        drop(children);
                        return Ok(entry.effective_dentry());
                    }
                }
                let replaced = children.insert(String::from(name), child.clone());
                drop(children);
                if let Some(entry) = replaced {
                    entry.disconnect();
                }
                Ok(child)
            }
            Err(Errno::ENOENT) => {
                if let Some(stale) = cached {
                    let mut children = dir.children.write();
                    if children.get(name).map_or(false, |entry| Arc::ptr_eq(entry, &stale)) {
                        children.remove(name);
                        stale.disconnect();
                    }
                } else if !volatile {
                    let neg = Self::new_child(&dir, String::from(name), None);
                    dir.children.write().entry(String::from(name)).or_insert(neg);
                }
                Err(Errno::ENOENT)
            }
            Err(err) => Err(err),
        }
    }

    /// Creates a new child entry (`Regular`, `Directory`, `Fifo`, etc.) and updates dcache.
    pub fn create_child(
        self: &Arc<Self>,
        name: &str,
        spec: CreateSpec,
    ) -> SysResult<Arc<Self>> {
        validate_child_name(name)?;
        let dir = self.effective_dentry();
        let _namespace = dir.namespace_write.lock();
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        if dir_inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let inode = dir_inode.create(name, spec)?;
        let child = Self::new_child(&dir, String::from(name), Some(inode));
        dir.children
            .write()
            .insert(String::from(name), Arc::clone(&child));
        Ok(child)
    }

    /// Creates a symbolic link child and updates dcache.
    pub fn symlink_child(self: &Arc<Self>, name: &str, target: &str) -> SysResult<Arc<Self>> {
        self.symlink_child_bytes(name, target.as_bytes())
    }

    pub fn symlink_child_bytes(self: &Arc<Self>, name: &str, target: &[u8]) -> SysResult<Arc<Self>> {
        validate_child_name(name)?;
        if target.is_empty() {
            return Err(Errno::ENOENT);
        }
        let dir = self.effective_dentry();
        let _namespace = dir.namespace_write.lock();
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        if dir_inode.metadata()?.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let inode = dir_inode.symlink_bytes(name, target)?;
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
        let _namespace = dir.namespace_write.lock();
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
        let _namespace = dir.namespace_write.lock();
        if let Some(existing) = dir.children.read().get(name).cloned() {
            if existing.is_mountpoint() {
                return Err(if is_dir { Errno::EBUSY } else { Errno::EISDIR });
            }
        }
        let dir_inode = dir.inode().ok_or(Errno::ENOENT)?;
        dir_inode.unlink(name, is_dir)?;
        let removed = dir.children.write().remove(name);
        if let Some(old) = removed {
            old.disconnect();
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
        flags: u32,
    ) -> SysResult<()> {
        validate_child_name(old_name)?;
        validate_child_name(new_name)?;
        if !matches!(flags, 0 | RENAME_NOREPLACE | RENAME_EXCHANGE) {
            return Err(Errno::EINVAL);
        }
        let exchange = flags == RENAME_EXCHANGE;
        let old_dir = self.effective_dentry();
        let new_dir = new_dir.effective_dentry();

        if !same_filesystem(&old_dir, &new_dir) {
            return Err(Errno::EXDEV);
        }
        let _namespace = old_dir.namespace_write.lock();
        let source = old_dir.lookup_child(old_name)?;
        if source.mountpoint_dentry().is_some() {
            return Err(Errno::EBUSY);
        }
        if is_ancestor(&source, &new_dir) {
            return Err(Errno::EINVAL);
        }
        let target = match new_dir.lookup_child(new_name) {
            Ok(target) if target.mountpoint_dentry().is_some() => return Err(Errno::EBUSY),
            Ok(_) if flags == RENAME_NOREPLACE => return Err(Errno::EEXIST),
            Ok(target) => {
                let source_ino = source.inode().ok_or(Errno::ENOENT)?.ino();
                if target.inode().ok_or(Errno::ENOENT)?.ino() == source_ino {
                    return Ok(());
                }
                if exchange && is_ancestor(&target, &old_dir) {
                    return Err(Errno::EINVAL);
                }
                Some(target)
            }
            Err(Errno::ENOENT) if !exchange => None,
            Err(err) => return Err(err),
        };

        let old_dir_inode = old_dir.inode().ok_or(Errno::ENOENT)?;
        let new_dir_inode = new_dir.inode().ok_or(Errno::ENOENT)?;
        old_dir_inode.rename(old_name, &new_dir_inode, new_name, flags)?;

        let install = |map: &mut BTreeMap<String, Arc<Dentry>>, dir: &Arc<Self>,
                       name: &str, entry: &Arc<Self>| {
            let mut location = entry.location.write();
            location.name = String::from(name);
            location.parent = Some(Arc::downgrade(dir));
            drop(location);
            map.insert(String::from(name), entry.clone())
        };
        let swapped = target.as_ref().filter(|_| exchange);
        let (replaced_old, replaced_new) = if Arc::ptr_eq(&old_dir, &new_dir) {
            let mut map = old_dir.children.write();
            let old = if let Some(target) = swapped {
                install(&mut map, &old_dir, old_name, target)
            } else {
                map.remove(old_name)
            };
            (old, install(&mut map, &new_dir, new_name, &source))
        } else {
            let (mut old_map, mut new_map) = if Arc::as_ptr(&old_dir) < Arc::as_ptr(&new_dir) {
                let first = old_dir.children.write();
                let second = new_dir.children.write();
                (first, second)
            } else {
                let second = new_dir.children.write();
                let first = old_dir.children.write();
                (first, second)
            };
            let old = if let Some(target) = swapped {
                install(&mut old_map, &old_dir, old_name, target)
            } else {
                old_map.remove(old_name)
            };
            (old, install(&mut new_map, &new_dir, new_name, &source))
        };
        for entry in [replaced_old, replaced_new].into_iter().flatten() {
            if !Arc::ptr_eq(&entry, &source) && !swapped.map_or(false, |node| Arc::ptr_eq(&entry, node)) {
                entry.disconnect();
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
