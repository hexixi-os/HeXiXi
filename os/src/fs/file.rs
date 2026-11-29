use hx_abi::SysResult;
use super::overlay::{self, FifoNode};
use super::{DirectoryFile, Pipe};
use crate::mm::{FrameTracker, UserBuffer};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::Ordering;
use hx_abi::{Errno, OpenFlags, SeekFrom};
use hx_sync::{PollEvents, Pollable};
use hx_vfs_core::{FileType, OpenFile};

/// Kernel file descriptor trait decoupled from `net`, `epoll`, `pipe`, `timerfd`, and `signalfd`.
///
/// Subsystem-specific operations downcast via [`File::as_any`]; event readiness integrates via
/// [`File::pollable`] (`hx_sync::Pollable`).
pub trait File: Send + Sync + Any {
    fn as_any(&self) -> &dyn Any;
    fn readable(&self) -> bool;
    fn writable(&self) -> bool;
    fn read(&self, buf: UserBuffer) -> usize;
    fn write(&self, buf: UserBuffer) -> isize;
    fn read_result(&self, buf: UserBuffer) -> isize {
        self.read(buf) as isize
    }
    fn pollable(&self) -> Option<&dyn Pollable> {
        None
    }
    fn is_rtc(&self) -> bool {
        false
    }
    fn status_flags(&self) -> u32 {
        if let Some(pf) = self.path_flags() {
            return pf;
        }
        match (self.readable(), self.writable()) {
            (true, true) => 2,
            (false, true) => 1,
            _ => 0,
        }
    }
    fn set_status_flags(&self, _flags: u32) {}
    fn timestamps(&self) -> ((i64, i64), (i64, i64), (i64, i64)) {
        ((0, 0), (0, 0), (0, 0))
    }
    fn set_timestamps(&self, _atime: Option<(i64, i64)>, _mtime: Option<(i64, i64)>) -> isize {
        0
    }
    fn seals(&self) -> Option<u32> {
        None
    }
    fn add_seals(&self, _add: u32) -> isize {
        Errno::EINVAL.as_neg_isize()
    }
    fn xattr_op(
        &self,
        _name: &str,
        _set_val: Option<(&[u8], usize)>,
        _remove: bool,
    ) -> SysResult<Vec<u8>> {
        Err(Errno::EOPNOTSUPP)
    }
    fn poll_events(&self) -> u16 {
        if let Some(p) = self.pollable() {
            return p.poll(PollEvents::all(), None).bits() as u16;
        }
        ((self.readable() && self.poll_readable()) as u16)
            | (((self.writable() && self.poll_writable()) as u16) << 2)
    }
    /// Monotonic (inbound, outbound) readiness event counters for EPOLLET.
    fn poll_generations(&self) -> (u64, u64) {
        if let Some(p) = self.pollable() {
            return p.poll_generations();
        }
        (0, 0)
    }
    fn space_usage(&self) -> Option<(easy_fs::SpaceUsage, bool)> {
        None
    }
    fn sync_range(&self, _offset: usize, _length: usize) -> SysResult<()> {
        Ok(())
    }
    fn sync_fs(&self) -> SysResult<()> {
        self.sync_range(0, usize::MAX)
    }
    fn directory(&self) -> Option<&DirectoryFile> {
        None
    }
    fn mode(&self) -> u16 {
        if self.directory().is_some() {
            0o40755
        } else {
            0o100644
        }
    }
    fn owner(&self) -> (u32, u32) {
        (0, 0)
    }
    fn set_mode(&self, _perm: u16) -> isize {
        Errno::EROFS.as_neg_isize()
    }
    fn set_owner(&self, _uid: Option<u32>, _gid: Option<u32>) -> isize {
        Errno::EROFS.as_neg_isize()
    }
    fn punch_hole(&self, _offset: usize, _len: usize) -> isize {
        Errno::EOPNOTSUPP.as_neg_isize()
    }
    fn is_tty(&self) -> bool {
        false
    }
    fn path_flags(&self) -> Option<u32> {
        None
    }
    fn path_only(&self) -> bool {
        self.path_flags().is_some()
    }
    fn is_zero_device(&self) -> bool {
        false
    }
    fn link_target(&self) -> Option<&[u8]> {
        None
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        None
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        None
    }
    fn mapping_size(&self) -> Option<usize> {
        None
    }
    fn link_count(&self) -> u32 {
        1
    }
    fn supports_mapped_writes(&self) -> bool {
        false
    }
    fn mapping_page(&self, _offset: usize, _shared: bool) -> Option<Arc<FrameTracker>> {
        None
    }
    /// 文件大小（fstat/mmap 需要）
    fn size(&self) -> usize {
        0
    }
    fn supports_positioned_io(&self) -> bool {
        false
    }
    fn read_positioned(&self, _offset: usize, _buf: UserBuffer) -> isize {
        Errno::ESPIPE.as_neg_isize()
    }
    fn write_positioned(&self, _offset: usize, _buf: UserBuffer) -> isize {
        Errno::ESPIPE.as_neg_isize()
    }
    /// 调整读写偏移（相对当前），返回新偏移
    fn seek(&self, _offset: isize) -> isize {
        Errno::ESPIPE.as_neg_isize()
    }
    /// 绝对定位（SEEK_SET / SEEK_END），返回新偏移
    fn seek_to(&self, _pos: isize) -> isize {
        Errno::ESPIPE.as_neg_isize()
    }
    /// 修改文件长度（truncate/ftruncate），返回 0 成功
    fn set_len(&self, _len: usize) -> isize {
        Errno::EINVAL.as_neg_isize()
    }
    /// 非阻塞探测：是否有数据可读（select/pselect 用；普通文件恒为 true）
    fn poll_readable(&self) -> bool {
        true
    }
    /// 非阻塞探测：是否可写
    fn poll_writable(&self) -> bool {
        true
    }
}

pub struct PathFile(pub Arc<dyn File + Send + Sync>, pub u32);

impl File for PathFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn readable(&self) -> bool {
        false
    }
    fn writable(&self) -> bool {
        false
    }
    fn read(&self, _: UserBuffer) -> usize {
        0
    }
    fn write(&self, _: UserBuffer) -> isize {
        Errno::EBADF.as_neg_isize()
    }
    fn directory(&self) -> Option<&DirectoryFile> {
        self.0.directory()
    }
    fn mode(&self) -> u16 {
        self.0.mode()
    }
    fn owner(&self) -> (u32, u32) {
        self.0.owner()
    }
    fn path_flags(&self) -> Option<u32> {
        Some(self.1)
    }
    fn link_target(&self) -> Option<&[u8]> {
        self.0.link_target()
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        self.0.stat_identity()
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        self.0.device_numbers()
    }
    fn link_count(&self) -> u32 {
        self.0.link_count()
    }
    fn space_usage(&self) -> Option<(easy_fs::SpaceUsage, bool)> {
        self.0.space_usage()
    }
    fn size(&self) -> usize {
        self.0.size()
    }
    fn timestamps(&self) -> ((i64, i64), (i64, i64), (i64, i64)) {
        self.0.timestamps()
    }
}

/// Bridges any [`hx_vfs_core::OpenFile`] (e.g. future PR-30 writable EXT4 files) into the kernel
/// [`File`] descriptor interface, copying user buffers outside filesystem locks (Redline 2).
#[allow(dead_code)]
pub struct VfsOpenFile(pub Arc<dyn OpenFile>);

#[allow(dead_code)]
impl VfsOpenFile {
    pub fn new(inner: Arc<dyn OpenFile>) -> Self {
        Self(inner)
    }
}

impl File for VfsOpenFile {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn readable(&self) -> bool {
        self.0.flags().read_write().map_or(false, |(r, _)| r)
    }

    fn writable(&self) -> bool {
        self.0.flags().read_write().map_or(false, |(_, w)| w)
    }

    fn read(&self, buf: UserBuffer) -> usize {
        self.read_result(buf).max(0) as usize
    }

    fn read_result(&self, buf: UserBuffer) -> isize {
        let len = buf.len();
        if len == 0 {
            return 0;
        }
        let mut kbuf = vec![0u8; len];
        match self.0.read(&mut kbuf) {
            Ok(n) => {
                buf.copy_from(&kbuf[..n]);
                n as isize
            }
            Err(err) => err.as_neg_isize(),
        }
    }

    fn write(&self, buf: UserBuffer) -> isize {
        let len = buf.len();
        if len == 0 {
            return 0;
        }
        let mut kbuf = Vec::with_capacity(len);
        let mut scratch = Vec::new();
        for slice in buf.buffers {
            slice.read_with(&mut scratch, |bytes| kbuf.extend_from_slice(bytes));
        }
        match self.0.write(&kbuf) {
            Ok(n) => n as isize,
            Err(err) => err.as_neg_isize(),
        }
    }

    fn pollable(&self) -> Option<&dyn Pollable> {
        self.0.pollable()
    }

    fn status_flags(&self) -> u32 {
        self.0.flags().bits()
    }

    fn set_status_flags(&self, flags: u32) {
        let _ = self.0.set_flags(OpenFlags::from_bits_retain(flags));
    }

    fn mode(&self) -> u16 {
        self.0
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map_or(0o100644, |m| m.mode)
    }

    fn owner(&self) -> (u32, u32) {
        self.0
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map_or((0, 0), |m| (m.uid, m.gid))
    }

    fn stat_identity(&self) -> Option<(u64, u64)> {
        let meta = self.0.inode()?.metadata().ok()?;
        Some((meta.dev, meta.ino))
    }

    fn link_count(&self) -> u32 {
        self.0
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map_or(1, |m| m.nlink)
    }

    fn size(&self) -> usize {
        self.0
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map_or(0, |m| m.size as usize)
    }

    fn supports_positioned_io(&self) -> bool {
        self.0
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map_or(false, |m| m.kind == FileType::Regular)
    }

    fn read_positioned(&self, offset: usize, buf: UserBuffer) -> isize {
        let len = buf.len();
        if len == 0 {
            return 0;
        }
        let mut kbuf = vec![0u8; len];
        match self.0.read_at(offset, &mut kbuf) {
            Ok(n) => {
                buf.copy_from(&kbuf[..n]);
                n as isize
            }
            Err(err) => err.as_neg_isize(),
        }
    }

    fn write_positioned(&self, offset: usize, buf: UserBuffer) -> isize {
        let len = buf.len();
        if len == 0 {
            return 0;
        }
        let mut kbuf = Vec::with_capacity(len);
        let mut scratch = Vec::new();
        for slice in buf.buffers {
            slice.read_with(&mut scratch, |bytes| kbuf.extend_from_slice(bytes));
        }
        match self.0.write_at(offset, &kbuf) {
            Ok(n) => n as isize,
            Err(err) => err.as_neg_isize(),
        }
    }

    fn seek(&self, offset: isize) -> isize {
        self.0
            .seek(SeekFrom::Current(offset as i64))
            .map_or_else(Errno::as_neg_isize, |pos| pos as isize)
    }

    fn seek_to(&self, pos: isize) -> isize {
        if pos < 0 {
            return Errno::EINVAL.as_neg_isize();
        }
        self.0
            .seek(SeekFrom::Start(pos as u64))
            .map_or_else(Errno::as_neg_isize, |p| p as isize)
    }

    fn set_len(&self, len: usize) -> isize {
        match self.0.inode() {
            Some(inode) => inode
                .truncate(len)
                .map_or_else(Errno::as_neg_isize, |()| 0),
            None => Errno::EINVAL.as_neg_isize(),
        }
    }

    fn sync_range(&self, _offset: usize, _length: usize) -> SysResult<()> {
        if let Some(inode) = self.0.inode() {
            inode.sync_data()?;
        }
        Ok(())
    }
}

/// Named FIFO file descriptor backed by an anonymous [`Pipe`] ring buffer plus overlay inode metadata.
pub(super) struct NamedFifoFile {
    pub(super) pipe: Arc<Pipe>,
    pub(super) node: Arc<FifoNode>,
}

impl File for NamedFifoFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pollable(&self) -> Option<&dyn Pollable> {
        Some(self.pipe.as_ref())
    }
    fn readable(&self) -> bool {
        self.pipe.readable()
    }
    fn writable(&self) -> bool {
        self.pipe.writable()
    }
    fn read(&self, buf: UserBuffer) -> usize {
        if self.pipe.status_flags() & 0o1000000 == 0 {
            self.node.times.exclusive_access().0 = overlay::now_ts();
        }
        self.pipe.read(buf)
    }
    fn read_result(&self, buf: UserBuffer) -> isize {
        if self.pipe.status_flags() & 0o1000000 == 0 {
            self.node.times.exclusive_access().0 = overlay::now_ts();
        }
        self.pipe.read_result(buf)
    }
    fn write(&self, buf: UserBuffer) -> isize {
        let n = self.pipe.write(buf);
        if n > 0 {
            let ts = overlay::now_ts();
            let mut t = self.node.times.exclusive_access();
            t.1 = ts;
            t.2 = ts;
        }
        n
    }
    fn status_flags(&self) -> u32 {
        self.pipe.status_flags()
    }
    fn set_status_flags(&self, flags: u32) {
        self.pipe.set_status_flags(flags);
    }
    fn poll_readable(&self) -> bool {
        self.pipe.poll_readable()
    }
    fn poll_writable(&self) -> bool {
        self.pipe.poll_writable()
    }
    fn mode(&self) -> u16 {
        self.node.mode.load(Ordering::Relaxed)
    }
    fn owner(&self) -> (u32, u32) {
        (
            self.node.uid.load(Ordering::Relaxed),
            self.node.gid.load(Ordering::Relaxed),
        )
    }
    fn set_mode(&self, perm: u16) -> isize {
        let cur = self.node.mode.load(Ordering::Relaxed);
        self.node
            .mode
            .store((cur & !0o7777) | (perm & 0o7777), Ordering::Relaxed);
        self.node.times.exclusive_access().2 = overlay::now_ts();
        0
    }
    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> isize {
        if let Some(u) = uid {
            self.node.uid.store(u, Ordering::Relaxed);
        }
        if let Some(g) = gid {
            self.node.gid.store(g, Ordering::Relaxed);
        }
        self.node.times.exclusive_access().2 = overlay::now_ts();
        0
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((self.node.dev, u64::from(self.node.ino)))
    }
    fn link_count(&self) -> u32 {
        self.node.nlink.load(Ordering::Relaxed)
    }
    fn timestamps(&self) -> ((i64, i64), (i64, i64), (i64, i64)) {
        *self.node.times.exclusive_access()
    }
    fn set_timestamps(&self, atime: Option<(i64, i64)>, mtime: Option<(i64, i64)>) -> isize {
        let mut t = self.node.times.exclusive_access();
        if let Some(a) = atime {
            t.0 = a;
        }
        if let Some(m) = mtime {
            t.1 = m;
        }
        t.2 = overlay::now_ts();
        0
    }
    fn xattr_op(
        &self,
        name: &str,
        set_val: Option<(&[u8], usize)>,
        remove: bool,
    ) -> SysResult<Vec<u8>> {
        overlay::apply_xattr_map(&mut self.node.xattrs.exclusive_access(), name, set_val, remove)
    }
}

/// Downcasts an open file descriptor to its underlying [`Pipe`] (supporting both anonymous pipes
/// and named FIFOs) without polluting the [`File`] trait with subsystem-specific methods.
pub fn as_pipe(file: &(dyn File + Send + Sync)) -> Option<&Pipe> {
    if let Some(p) = file.as_any().downcast_ref::<Pipe>() {
        Some(p)
    } else if let Some(fifo) = file.as_any().downcast_ref::<NamedFifoFile>() {
        Some(fifo.pipe.as_ref())
    } else {
        None
    }
}
