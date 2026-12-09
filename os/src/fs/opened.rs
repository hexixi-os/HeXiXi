use super::page_cache::ReadStream;
use crate::config::PAGE_SIZE;
use alloc::sync::Arc;
use core::any::Any;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use hx_abi::{Errno, OpenFlags, SeekFrom, SysResult};
use hx_sync::SleepMutex;
use hx_vfs_core::{Dentry, FileSystem, Inode, OpenFile};

const MUTABLE_FLAGS: OpenFlags = OpenFlags::from_bits_retain(
    OpenFlags::APPEND.bits() | OpenFlags::NONBLOCK.bits() | OpenFlags::ASYNC.bits()
        | OpenFlags::DIRECT.bits() | OpenFlags::NOATIME.bits(),
);

pub(super) fn opened_flags(flags: OpenFlags) -> OpenFlags {
    flags & !(OpenFlags::CLOEXEC | OpenFlags::CREAT | OpenFlags::EXCL | OpenFlags::NOCTTY | OpenFlags::TRUNC)
}

pub(super) fn update_flags(slot: &AtomicU32, flags: OpenFlags) {
    let _ = slot.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
        Some((old & !MUTABLE_FLAGS.bits()) | (flags & MUTABLE_FLAGS).bits())
    });
}

fn seek_position(pos: SeekFrom, offset: usize, size: u64) -> SysResult<usize> {
    let result = match pos {
        SeekFrom::Start(start) => i128::from(start),
        SeekFrom::Current(delta) => offset as i128 + i128::from(delta),
        SeekFrom::End(delta) => i128::from(size) + i128::from(delta),
    };
    if result < 0 {
        return Err(Errno::EINVAL);
    }
    isize::try_from(result).map(|pos| pos as usize).map_err(|_| Errno::EOVERFLOW)
}

pub(super) fn open_regular(
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: OpenFlags,
) -> SysResult<Arc<dyn OpenFile>> {
    open_regular_inner(inode, dentry, flags, None)
}

pub(super) fn open_regular_with_guard(
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: OpenFlags,
    guard: alloc::boxed::Box<dyn Send + Sync>,
) -> SysResult<Arc<dyn OpenFile>> {
    open_regular_inner(inode, dentry, flags, Some(guard))
}

fn open_regular_inner(
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: OpenFlags,
    lease: Option<alloc::boxed::Box<dyn Send + Sync>>,
) -> SysResult<Arc<dyn OpenFile>> {
    if flags.contains(OpenFlags::TRUNC) {
        inode.truncate(0)?;
    }
    let filesystem = dentry.as_ref().and_then(|dentry| dentry.fs());
    Ok(Arc::new(RegularOpenFile {
        inode,
        dentry,
        filesystem,
        state: SleepMutex::new_leveled(Cursor::default(), 1, "Open file cursor"),
        _lease: lease,
        flags: AtomicU32::new(opened_flags(flags).bits()),
    }))
}

#[derive(Default)]
struct Cursor {
    offset: usize,
    stream: ReadStream,
}

struct RegularOpenFile {
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    state: SleepMutex<Cursor>,
    filesystem: Option<Arc<dyn FileSystem>>,
    _lease: Option<alloc::boxed::Box<dyn Send + Sync>>,
    flags: AtomicU32,
}

impl OpenFile for RegularOpenFile {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::from_bits_retain(self.flags.load(Ordering::Relaxed))
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        update_flags(&self.flags, flags);
        Ok(())
    }

    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> {
        self.filesystem.clone()
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        if !self.readable() {
            return Err(Errno::EBADF);
        }
        let mut state = self.state.lock();
        let mut done = 0;
        while done < buf.len() {
            let offset = state.offset;
            let count = (buf.len() - done).min(PAGE_SIZE - offset % PAGE_SIZE);
            let access = state.stream.access(offset as u64, count);
            let read = match self.inode.read_with_hint(offset, &mut buf[done..done + count], access) {
                Ok(read) => read,
                Err(err) if done == 0 => return Err(err),
                Err(_) => break,
            };
            state.offset += read;
            done += read;
            if read < count {
                break;
            }
        }
        Ok(done)
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        if !self.writable() {
            return Err(Errno::EBADF);
        }
        let mut state = self.state.lock();
        let start = self.write_offset(state.offset)?;
        let count = self.inode.write_at(start, buf)?;
        state.offset = start.checked_add(count).ok_or(Errno::EOVERFLOW)?;
        Ok(count)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        if !self.flags().read_write()?.0 {
            return Err(Errno::EBADF);
        }
        self.inode.read_at(offset, buf)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        if !self.flags().read_write()?.1 {
            return Err(Errno::EBADF);
        }
        self.inode.write_at(self.write_offset(offset)?, buf)
    }

    fn seek(&self, pos: SeekFrom) -> SysResult<usize> {
        let mut state = self.state.lock();
        let size = self.inode.metadata()?.size;
        state.offset = seek_position(pos, state.offset, size)?;
        Ok(state.offset)
    }
}

impl RegularOpenFile {
    fn write_offset(&self, offset: usize) -> SysResult<usize> {
        if self.flags().contains(OpenFlags::APPEND) {
            usize::try_from(self.inode.metadata()?.size).map_err(|_| Errno::EFBIG)
        } else {
            Ok(offset)
        }
    }
}

pub(super) fn open_directory_dentry(
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: OpenFlags,
) -> SysResult<Arc<dyn OpenFile>> {
    if flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR | OpenFlags::TRUNC) {
        return Err(Errno::EISDIR);
    }
    let filesystem = dentry.as_ref().and_then(|dentry| dentry.fs());
    Ok(Arc::new(DirectoryOpenFile {
        filesystem,
        inode,
        dentry,
        position: AtomicUsize::new(0),
        flags: AtomicU32::new(opened_flags(flags | OpenFlags::DIRECTORY).bits()),
    }))
}

pub struct DirectoryOpenFile {
    filesystem: Option<Arc<dyn FileSystem>>,
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    position: AtomicUsize,
    flags: AtomicU32,
}

impl DirectoryOpenFile {
    pub fn position(&self) -> usize {
        self.position.load(Ordering::Relaxed)
    }

    pub fn set_position(&self, pos: usize) {
        self.position.store(pos, Ordering::Relaxed);
    }
}

impl OpenFile for DirectoryOpenFile {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }

    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> {
        self.filesystem.clone()
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::from_bits_retain(self.flags.load(Ordering::Relaxed))
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        update_flags(&self.flags, flags);
        Ok(())
    }

    fn read(&self, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn write(&self, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn seek(&self, pos: SeekFrom) -> SysResult<usize> {
        let offset = seek_position(pos, self.position(), self.inode.metadata()?.size)?;
        self.set_position(offset);
        Ok(offset)
    }
}

pub(super) struct PathOpenFile {
    pub dentry: Arc<Dentry>,
    pub flags: OpenFlags,
    pub filesystem: Option<Arc<dyn FileSystem>>,
}

impl OpenFile for PathOpenFile {
    fn dentry(&self) -> Option<Arc<Dentry>> {
        Some(self.dentry.clone())
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        self.dentry.inode()
    }

    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> {
        self.filesystem.clone()
    }

    fn flags(&self) -> OpenFlags {
        opened_flags(self.flags)
    }

    fn read(&self, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn write(&self, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
