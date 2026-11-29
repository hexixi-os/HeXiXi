use alloc::sync::Arc;
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};
use hx_driver_core::BlockDevice;
use hx_sync::RwSpinLock;

use crate::{FileSystem, FileSystemType, MountFlags};

/// Dynamic registry of [`FileSystemType`] drivers (`docs/ARCHITECTURE.md` §3.5).
///
/// Protected by a Level 0/1 [`RwSpinLock`] so lookups during `mount(2)` and `/proc/filesystems`
/// snapshots allow concurrent readers and `FileSystemRegistry::new()` is `const` for static init.
pub struct FileSystemRegistry {
    types: RwSpinLock<Vec<(&'static str, Arc<dyn FileSystemType>)>>,
}

impl FileSystemRegistry {
    pub const fn new() -> Self {
        Self {
            types: RwSpinLock::new(Vec::new()),
        }
    }

    /// Registers a filesystem type under its primary [`FileSystemType::name`] and all [`FileSystemType::aliases`].
    ///
    /// Returns `Err(Errno::EEXIST)` if the primary name or any alias is already registered.
    pub fn register(&self, fs_type: Arc<dyn FileSystemType>) -> SysResult<()> {
        let mut entries = self.types.write();
        let primary = fs_type.name();
        if entries.iter().any(|(name, _)| *name == primary) {
            return Err(Errno::EEXIST);
        }
        for &alias in fs_type.aliases() {
            if entries.iter().any(|(name, _)| *name == alias) {
                return Err(Errno::EEXIST);
            }
        }
        entries.push((primary, Arc::clone(&fs_type)));
        for &alias in fs_type.aliases() {
            entries.push((alias, Arc::clone(&fs_type)));
        }
        Ok(())
    }

    /// Registers or replaces a filesystem type entry (useful for dynamic overrides in boot/tests).
    pub fn register_or_replace(&self, fs_type: Arc<dyn FileSystemType>) {
        let mut entries = self.types.write();
        let primary = fs_type.name();
        entries.retain(|(name, _)| *name != primary && !fs_type.aliases().contains(name));
        entries.push((primary, Arc::clone(&fs_type)));
        for &alias in fs_type.aliases() {
            entries.push((alias, Arc::clone(&fs_type)));
        }
    }

    /// Unregisters a filesystem type by name.
    pub fn unregister(&self, name: &str) -> Option<Arc<dyn FileSystemType>> {
        let mut entries = self.types.write();
        let pos = entries.iter().position(|(k, _)| *k == name)?;
        Some(entries.remove(pos).1)
    }

    /// Looks up a registered filesystem type by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn FileSystemType>> {
        self.types
            .read()
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, driver)| Arc::clone(driver))
    }

    /// Returns all registered canonical filesystem type names (deduplicated) with `requires_block_device`.
    pub fn registered_filesystems(&self) -> Vec<(&'static str, bool)> {
        let entries = self.types.read();
        let mut out = Vec::new();
        for (key, fs_type) in entries.iter() {
            if *key == fs_type.name() {
                out.push((*key, fs_type.requires_block_device()));
            }
        }
        out
    }

    /// Mounts a filesystem of type `fs_type_name` using the registered driver.
    pub fn mount(
        &self,
        fs_type_name: &str,
        source: &str,
        dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        let driver = self.get(fs_type_name).ok_or(Errno::ENODEV)?;
        driver.mount(source, dev, flags)
    }
}

impl Default for FileSystemRegistry {
    fn default() -> Self {
        Self::new()
    }
}
