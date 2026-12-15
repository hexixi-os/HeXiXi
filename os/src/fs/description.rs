//! One wrapper for each new open. Dup, fork, exec snapshots and in-flight
//! operations pin the same wrapper. The underlying object remains downcastable.
use alloc::sync::Arc;
use core::any::Any;
use hx_abi::{OpenFlags, SeekFrom, SysResult};
use hx_sync::Pollable;
use hx_vfs_core::{Dentry, FileSystem, Inode, InodeMeta, IoBuffering, OpenFile};

struct OpenDescription(Arc<dyn OpenFile>);

pub(crate) fn open_description(file: Arc<dyn OpenFile>) -> Arc<dyn OpenFile> {
    Arc::new(OpenDescription(file))
}

impl Drop for OpenDescription {
    fn drop(&mut self) {
        // The Arc allocation cannot be reused until this callback finishes.
        crate::syscall::lock::release_description(self as *const Self as usize);
    }
}

impl OpenFile for OpenDescription {
    fn dentry(&self) -> Option<Arc<Dentry>> { self.0.dentry() }
    fn inode(&self) -> Option<Arc<dyn Inode>> { self.0.inode() }
    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> { self.0.filesystem() }
    fn metadata(&self) -> SysResult<InodeMeta> { self.0.metadata() }
    fn flags(&self) -> OpenFlags { self.0.flags() }
    fn path_only(&self) -> bool { self.0.path_only() }
    fn readable(&self) -> bool { self.0.readable() }
    fn writable(&self) -> bool { self.0.writable() }
    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> { self.0.set_flags(flags) }
    fn io_buffering(&self) -> IoBuffering { self.0.io_buffering() }
    fn read(&self, buf: &mut [u8]) -> SysResult<usize> { self.0.read(buf) }
    fn write(&self, buf: &[u8]) -> SysResult<usize> { self.0.write(buf) }
    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> { self.0.read_at(offset, buf) }
    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> { self.0.write_at(offset, buf) }
    fn seek(&self, pos: SeekFrom) -> SysResult<usize> { self.0.seek(pos) }
    fn ioctl(&self, cmd: usize, arg: usize) -> SysResult<usize> { self.0.ioctl(cmd, arg) }
    fn pollable(&self) -> Option<&dyn Pollable> { self.0.pollable() }
    fn as_any(&self) -> &dyn Any { self.0.as_any() }
}
