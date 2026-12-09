use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, OpenFlags, SysResult};

use crate::{
    CacheAccess, CreateSpec, Dentry, DirEntry, FileType, InodeMeta, MetaPatch, OpenFile,
    PageCacheView,
};

/// Layer 4 of the five-layer VFS: index node representing an underlying filesystem object
/// (regular file, directory, symlink, FIFO, device node, or socket inode).
pub trait Inode: Send + Sync + Any {
    /// Filesystem-unique inode number.
    fn ino(&self) -> u64;

    /// Returns full POSIX metadata for this inode.
    fn metadata(&self) -> SysResult<InodeMeta>;

    /// Returns only the inode kind, equivalent to `self.metadata()?.kind`.
    ///
    /// This is the cheap entry point for kind-only hot paths (`lookup_child`,
    /// path resolution, directory checks). Implementations should override it
    /// with an O(1) read of the mode field so that a single kind test does not
    /// pay for constructing a full [`InodeMeta`].
    fn kind(&self) -> SysResult<FileType> {
        Ok(self.metadata()?.kind)
    }

    /// Returns only the file size in bytes, equivalent to `self.metadata()?.size`.
    ///
    /// Implementations should override it with a cheap read of the cached size
    /// (used by `lseek`/`O_APPEND` write paths).
    fn size(&self) -> SysResult<u64> {
        Ok(self.metadata()?.size)
    }

    /// Applies partial metadata updates (`chmod`/`chown`/`utimensat`/`truncate`).
    fn set_metadata(&self, _patch: MetaPatch) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    // --- Directory operations ---

    /// Resolves a single child name inside this directory inode.
    fn lookup(&self, _name: &str) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::ENOTDIR)
    }

    /// Revalidates child lookups against the filesystem on every traversal.
    fn is_volatile(&self) -> bool {
        false
    }

    /// Whether the object represented by a cached inode still exists.
    fn is_live(&self) -> bool {
        true
    }

    /// Creates a new child entry, including a device inode when supported.
    fn create(&self, _name: &str, _spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    /// Creates an unnamed regular inode in this directory.
    fn create_tmpfile(&self, _spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EOPNOTSUPP)
    }

    /// Creates a symbolic link named `name` pointing to `target`.
    fn symlink(&self, _name: &str, _target: &str) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EROFS)
    }

    fn symlink_bytes(&self, name: &str, target: &[u8]) -> SysResult<Arc<dyn Inode>> {
        self.symlink(name, core::str::from_utf8(target).map_err(|_| Errno::EILSEQ)?)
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
        _flags: u32,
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

    /// Reads the raw link target, including bytes that are not UTF-8.
    fn readlink_bytes(&self) -> SysResult<Vec<u8>> {
        self.readlink().map(String::into_bytes)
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

    fn read_with_hint(&self, offset: usize, buf: &mut [u8], _access: CacheAccess) -> SysResult<usize> {
        self.read_at(offset, buf)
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

    /// Flushes dirty file data intersecting a byte range.
    fn sync_range(&self, _offset: usize, _length: usize) -> SysResult<()> {
        self.sync_data()
    }

    /// Reserves or deallocates backing blocks in a byte range.
    fn fallocate(&self, _mode: u32, _offset: usize, _length: usize) -> SysResult<()> {
        Err(Errno::EOPNOTSUPP)
    }

    /// Lists, reads, sets or removes an extended attribute.
    fn xattr_op(
        &self,
        _name: &str,
        _set_val: Option<(&[u8], usize)>,
        _remove: bool,
    ) -> SysResult<Vec<u8>> {
        Err(Errno::EOPNOTSUPP)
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
