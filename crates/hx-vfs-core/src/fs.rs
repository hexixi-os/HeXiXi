use alloc::sync::Arc;
use core::any::Any;
use hx_abi::{StatFs, SysResult};
use hx_driver_core::BlockDevice;

use crate::{Dentry, MountFlags};

/// Layer 1 of the five-layer VFS: mountable filesystem driver registered in [`crate::FileSystemRegistry`].
///
/// Replaces closed `enum MountBackend` with open, pluggable filesystem types (`ext4`, `tmpfs`,
/// `proc`, `devtmpfs`, `easyfs`, `overlay`, etc.).
pub trait FileSystemType: Send + Sync {
    /// Canonical filesystem type name passed to `mount(2)` (e.g. `"ext4"`, `"tmpfs"`, `"proc"`).
    fn name(&self) -> &'static str;

    /// Optional alias names (e.g. `"ramfs"` for `"tmpfs"`, `"devfs"` for `"devtmpfs"`).
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Returns `true` if this filesystem requires a backing block device (`false` for `nodev` fs).
    fn requires_block_device(&self) -> bool {
        false
    }

    /// Mounts a new filesystem instance using `source`, optional block device `dev`, and `flags`.
    fn mount(
        &self,
        source: &str,
        dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>>;
}

/// Layer 2 of the five-layer VFS: a mounted filesystem instance (SuperBlock).
pub trait FileSystem: Send + Sync + Any {
    /// Globally unique filesystem instance identifier (used in `PageCache` keys and device IDs).
    fn fs_id(&self) -> usize;

    /// Canonical filesystem type name (e.g. `"ext4"`, `"tmpfs"`, `"proc"`).
    fn fs_type(&self) -> &'static str;

    /// Linux `statfs.f_type` magic number.
    fn magic(&self) -> u64;

    /// Root directory entry of this mounted filesystem.
    fn root_dentry(&self) -> Arc<Dentry>;

    /// Filesystem capacity and inode statistics (`statfs` / `fstatfs`).
    fn statfs(&self) -> SysResult<StatFs>;

    /// Flushes all dirty metadata and data pages to backing storage.
    fn sync(&self) -> SysResult<()> {
        Ok(())
    }

    /// Performs cleanup when this filesystem instance is unmounted.
    fn unmount(&self) -> SysResult<()> {
        Ok(())
    }

    /// Returns `true` if this mount is read-only.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Downcast handle for kernel-specific bridge hooks without closed enums.
    fn as_any(&self) -> &dyn Any;
}
