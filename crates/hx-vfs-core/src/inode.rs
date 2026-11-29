use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, OpenFlags, SysResult};

use crate::{Dentry, DirEntry, FileType, InodeMeta, MetaPatch, OpenFile, PageCacheView};

/// Layer 4 of the five-layer VFS: index node representing an underlying filesystem object
/// (regular file, directory, symlink, FIFO, device node, or socket inode).
pub trait Inode: Send + Sync + Any {
    /// Filesystem-unique inode number.
    fn ino(&self) -> u64;

    /// Returns full POSIX metadata for this inode.
    fn metadata(&self) -> SysResult<InodeMeta>;

    /// Applies partial metadata updates (`chmod`/`chown`/`utimensat`/`truncate`).
    fn set_metadata(&self, _patch: MetaPatch) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    // --- Directory operations ---

    /// Resolves a single child name inside this directory inode.
    fn lookup(&self, _name: &str) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::ENOTDIR)
    }

    /// Creates a new child entry of type `kind` and permission bits `mode`.
    fn create(&self, _name: &str, _kind: FileType, _mode: u16) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    /// Creates a symbolic link named `name` pointing to `target`.
    fn symlink(&self, _name: &str, _target: &str) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    /// Creates a hard link named `name` referencing `target`.
    fn link(&self, _name: &str, _target: &Arc<dyn Inode>) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    /// Removes a directory entry (`is_dir == true` corresponds to `rmdir`).
    fn unlink(&self, _name: &str, _is_dir: bool) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    /// Atomically renames `old_name` in `self` to `new_name` in `new_dir`.
    fn rename(
        &self,
        _old_name: &str,
        _new_dir: &Arc<dyn Inode>,
        _new_name: &str,
    ) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    /// Lists directory entries starting from logical cursor `offset`.
    fn readdir(&self, _offset: usize) -> SysResult<Vec<DirEntry>> {
        Err(Errno::ENOTDIR)
    }

    /// Returns the target path of a symbolic link inode.
    fn readlink(&self) -> SysResult<String> {
        Err(Errno::EINVAL)
    }

    // --- Data & unified PageCache hooks ---

    /// Optional unified [`PageCacheView`] attached to this inode.
    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        None
    }

    /// Reads file data starting at byte `offset`.
    fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EINVAL)
    }

    /// Writes file data starting at byte `offset`.
    fn write_at(&self, _offset: usize, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EROFS)
    }

    /// Resizes a regular file to `new_size` bytes.
    fn truncate(&self, _new_size: usize) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    /// Flushes dirty data/metadata of this inode to backing storage (`fsync`/`fdatasync`).
    fn sync_data(&self) -> SysResult<()> {
        Ok(())
    }

    /// Creates an [`OpenFile`] description bound to this inode and optional `dentry`.
    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>>;

    /// Downcast handle for filesystem-specific operations without reverse VFS dependencies.
    fn as_any(&self) -> &dyn Any;
}
