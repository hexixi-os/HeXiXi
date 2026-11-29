use alloc::sync::Arc;
use core::any::Any;
use hx_abi::{Errno, OpenFlags, SeekFrom, SysResult};
use hx_sync::Pollable;

use crate::{Dentry, FileSystem, FileType, Inode, InodeMeta};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoBuffering {
    /// Regular buffered byte streams may be transferred page by page.
    Streaming,
    /// Pass a contiguous read or write request to the descriptor.
    Buffered,
    /// Pass a whole outgoing packet or report that it exceeds the transfer limit.
    Packet,
}

/// Layer 5 of the five-layer VFS: open file description stored in a process's `FdTable`
/// (`docs/ARCHITECTURE.md` §3.5).
///
/// Strictly decoupled from `net`, `epoll`, `pipe`, `timerfd`, and `signalfd`:
/// - Event readiness is exposed solely via [`OpenFile::pollable`].
/// - Subsystem-specific capabilities are retrieved on demand via [`OpenFile::as_any`].
pub trait OpenFile: Send + Sync + Any {
    /// Associated directory entry, if opened from the VFS namespace.
    fn dentry(&self) -> Option<Arc<Dentry>> {
        None
    }

    /// Associated inode, if backed by a VFS inode.
    fn inode(&self) -> Option<Arc<dyn Inode>> {
        None
    }

    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> {
        self.dentry().and_then(|dentry| dentry.fs())
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        self.inode().map_or_else(
            || Ok(InodeMeta::new(0, 0, FileType::Regular, 0o644)),
            |inode| inode.metadata(),
        )
    }

    /// Current file status flags (`O_RDONLY`/`O_WRONLY`/`O_RDWR`/`O_NONBLOCK`/`O_APPEND`...).
    fn flags(&self) -> OpenFlags;

    fn path_only(&self) -> bool {
        self.flags().contains(OpenFlags::PATH)
    }

    fn readable(&self) -> bool {
        !self.path_only() && self.flags().read_write().map_or(false, |(read, _)| read)
    }

    fn writable(&self) -> bool {
        !self.path_only() && self.flags().read_write().map_or(false, |(_, write)| write)
    }

    /// Updates mutable file status flags (`fcntl(F_SETFL)`).
    fn set_flags(&self, _flags: OpenFlags) -> SysResult<()> {
        Ok(())
    }

    fn io_buffering(&self) -> IoBuffering {
        IoBuffering::Streaming
    }

    /// Sequential read into a kernel buffer.
    fn read(&self, buf: &mut [u8]) -> SysResult<usize>;

    /// Sequential write from a kernel buffer.
    fn write(&self, buf: &[u8]) -> SysResult<usize>;

    /// Positioned read (`pread64`) without modifying the file cursor.
    fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::ESPIPE)
    }

    /// Positioned write (`pwrite64`) without modifying the file cursor.
    fn write_at(&self, _offset: usize, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::ESPIPE)
    }

    /// Repositions the open file cursor (`lseek`).
    fn seek(&self, _pos: SeekFrom) -> SysResult<usize> {
        Err(Errno::ESPIPE)
    }

    /// Device- or object-specific `ioctl` dispatch.
    fn ioctl(&self, _cmd: usize, _arg: usize) -> SysResult<usize> {
        Err(Errno::ENOTTY)
    }

    /// Returns a [`Pollable`] view for event-driven `poll`/`ppoll`/`epoll` objects.
    fn pollable(&self) -> Option<&dyn Pollable> {
        None
    }

    /// Downcast handle for type-specific syscalls (`socket`, `epoll`, `pipe`, `timerfd`, `signalfd`).
    fn as_any(&self) -> &dyn Any;
}
