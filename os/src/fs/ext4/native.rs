use super::super::page_cache::{self, InodePageCache};
use super::super::{open_directory_dentry, open_regular};
use super::{directory_entry, Ext4Fs, Ext4Storage, Inode as DiskInode, EXT4_MAGIC};
use crate::config::PAGE_SIZE;
use crate::mm::PhysPageNumExt;
use crate::sync::IrqSpinLock;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::any::Any;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use hx_abi::{Errno, OpenFlags, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{
    CacheAccess, CreateSpec, Dentry, DirEntry, FileSystem, FileSystemType, FileType, Inode,
    InodeMeta, MetaPatch, MountFlags, OpenFile, PageCacheView,
};

pub(crate) struct Ext4FsType;

impl FileSystemType for Ext4FsType {
    fn name(&self) -> &'static str {
        "ext4"
    }

    fn requires_block_device(&self) -> bool {
        true
    }

    fn mount(
        &self,
        _source: &str,
        device: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        let readonly = flags.contains(MountFlags::RDONLY);
        let dev = device.ok_or(Errno::ENODEV)?;
        Ok(Ext4Fs::mount_device_rw(dev, readonly)? as Arc<dyn FileSystem>)
    }
}

impl FileSystem for Ext4Fs {
    fn fs_id(&self) -> usize {
        self.id
    }

    fn fs_type(&self) -> &'static str {
        "ext4"
    }

    fn magic(&self) -> u64 {
        u64::from(EXT4_MAGIC)
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(self.statfs_snapshot())
    }

    fn sync(&self) -> SysResult<()> {
        self.storage.sync_all_inodes()
    }

    fn is_read_only(&self) -> bool {
        self.readonly
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) struct Ext4Inode {
    storage: Arc<Ext4Storage>,
    ino: u32,
    inode: Arc<IrqSpinLock<DiskInode>>,
    live_size: Arc<AtomicU64>,
    cache: Option<Arc<InodePageCache>>,
    unlinked: AtomicBool,
}

impl Ext4Inode {
    pub(super) fn new(storage: Arc<Ext4Storage>, inode: DiskInode) -> Arc<Self> {
        let ino = inode.ino;
        let live_size = Arc::new(AtomicU64::new(inode.size));
        let disk_inode = Arc::new(IrqSpinLock::new(inode.clone()));
        let cache = storage.build_page_cache(&inode, Arc::clone(&disk_inode), Arc::clone(&live_size));
        Arc::new(Self {
            storage,
            ino,
            inode: disk_inode,
            live_size,
            cache,
            unlinked: AtomicBool::new(false),
        })
    }

    pub(super) fn refresh_disk_inode(&self, disk: DiskInode) {
        let mut guard = self.inode.lock();
        let current_size = self.live_size.load(Ordering::Acquire);
        *guard = disk;
        if current_size > guard.size {
            guard.size = current_size;
        } else {
            self.live_size.store(guard.size, Ordering::Release);
        }
    }

    pub(super) fn set_link_count(&self, count: u16) {
        self.inode.lock().link_count = count;
        if count == 0 {
            self.unlinked.store(true, Ordering::Release);
        }
    }

    pub(super) fn sync_dirty_pages(&self) -> SysResult<()> {
        if self.storage.readonly {
            return Ok(());
        }
        if let Some(cache) = &self.cache {
            #[cfg(target_os = "none")]
            let wait_start = crate::arch::read_ticks();
            let wait_result = cache.flush_all();
            #[cfg(target_os = "none")]
            crate::fs::latency::record(
                crate::fs::latency::WaitKind::Ext4FlushJobWait,
                crate::arch::read_ticks().saturating_sub(wait_start),
            );
            wait_result?;
        }
        // Ensure on-disk inode size reflects cached writes (e.g. extending writes)
        let target_size = self.live_size.load(Ordering::Acquire);
        let disk_size = self.inode.lock().size;
        if target_size != disk_size {
            let updated = self.storage.truncate_inode(self.ino, target_size)?;
            *self.inode.lock() = updated;
        }
        Ok(())
    }

    /// Host-probe hook for the metadata-stable in-place flush path.
    #[allow(dead_code)]
    pub(crate) fn try_inline_flush_for_test(&self, start_page: u64, end_page: u64) -> SysResult<bool> {
        self.cache
            .as_ref()
            .map_or(Ok(false), |cache| cache.try_flush_range_inline(start_page, end_page))
    }

    fn snapshot(&self) -> DiskInode {
        let mut disk = self.inode.lock().clone();
        disk.size = self.live_size.load(Ordering::Acquire);
        disk
    }
}

impl Drop for Ext4Inode {
    fn drop(&mut self) {
        if self.unlinked.load(Ordering::Acquire) {
            if let Some(cache) = &self.cache {
                cache.truncate_from(0);
            }
            let is_dir = self.inode.lock().is_dir();
            self.storage.reclaim_unlinked_inode(self.ino, is_dir);
        } else if !self.storage.readonly {
            let _ = self.sync_dirty_pages();
        }
    }
}

impl Ext4Fs {
    pub(crate) fn open_inode(&self, inode: DiskInode) -> Arc<Ext4Inode> {
        self.storage.intern_inode(inode)
    }
}

pub(crate) fn supports_mapped_writes(inode: &dyn Inode) -> bool {
    inode
        .as_any()
        .downcast_ref::<Ext4Inode>()
        .map_or(false, |node| !node.storage.readonly && node.inode.lock().is_file())
}

impl Ext4Storage {
    fn build_page_cache(
        self: &Arc<Self>,
        inode: &DiskInode,
        disk_inode: Arc<IrqSpinLock<DiskInode>>,
        live_size: Arc<AtomicU64>,
    ) -> Option<Arc<InodePageCache>> {
        if !inode.is_file() {
            return None;
        }
        let read_backing = Arc::clone(self);
        let ino = inode.ino;
        let read_meta = Arc::clone(&disk_inode);
        let mut cache = InodePageCache::new(self.id, ino, move |page_idx, buf| {
            let disk = read_meta.lock().clone();
            read_backing.load_raw_page(&disk, page_idx, buf)
        });
        if !self.readonly {
            let write_backing = Arc::clone(self);
            let write_meta = Arc::clone(&disk_inode);
            let write_live = Arc::clone(&live_size);
            cache = cache.with_flusher(move |page_idx, buf| {
                let start = page_idx * PAGE_SIZE as u64;
                let file_size = write_live.load(Ordering::Acquire);
                let count = file_size.saturating_sub(start).min(PAGE_SIZE as u64) as usize;
                if count > 0 {
                    let updated = write_backing.write_file_range(ino, start, &buf[..count])?;
                    *write_meta.lock() = updated;
                }
                Ok(())
            });
            let batch_backing = Arc::clone(self);
            let batch_meta = Arc::clone(&disk_inode);
            let batch_live = Arc::clone(&live_size);
            cache = cache.with_batch_flusher(move |page_indices, data| {
                let file_size = batch_live.load(Ordering::Acquire);
                let mut writes: Vec<(u64, &[u8])> = Vec::with_capacity(page_indices.len());
                for (slot, &page_idx) in page_indices.iter().enumerate() {
                    let start = page_idx * PAGE_SIZE as u64;
                    let count = file_size.saturating_sub(start).min(PAGE_SIZE as u64) as usize;
                    if count > 0 {
                        let begin = slot * PAGE_SIZE;
                        writes.push((start, &data[begin..begin + count]));
                    }
                }
                if !writes.is_empty() {
                    let updated = batch_backing.write_file_pages_batch_locked(ino, &writes)?;
                    *batch_meta.lock() = updated;
                }
                Ok(())
            });
            let inline_backing = Arc::clone(self);
            let inline_live = Arc::clone(&live_size);
            cache = cache.with_inline_flusher(move |page_indices, data, sectors| {
                let file_size = inline_live.load(Ordering::Acquire);
                let mut writes: Vec<(u64, &[u8])> = Vec::with_capacity(page_indices.len());
                for (slot, &page_idx) in page_indices.iter().enumerate() {
                    let start = page_idx * PAGE_SIZE as u64;
                    let count = file_size.saturating_sub(start).min(PAGE_SIZE as u64) as usize;
                    if count != PAGE_SIZE {
                        return Ok(false);
                    }
                    let begin = slot * PAGE_SIZE;
                    writes.push((start, &data[begin..begin + PAGE_SIZE]));
                }
                inline_backing.write_file_pages_inplace_locked(ino, &writes, sectors)
            });
        }
        if !self.readonly {
            cache = cache.with_txn_offload(super::txn::cache_ops(self));
        }
        let arc = Arc::new(cache);
        arc.bind_self(&arc);
        if !self.readonly {
            page_cache::register_inode_cache(&arc);
        }
        Some(arc)
    }
}

impl DiskInode {
    pub(crate) fn metadata(&self, dev: u64) -> InodeMeta {
        let kind = FileType::from_mode(self.mode).unwrap_or(FileType::Regular);
        let mut meta = InodeMeta::new(u64::from(self.ino), dev, kind, self.mode);
        meta.uid = self.uid;
        meta.gid = self.gid;
        meta.size = self.size;
        meta.nlink = u32::from(self.link_count);
        meta.blocks = self.size / 512 + u64::from(self.size % 512 != 0);
        meta
    }
}

impl Inode for Ext4Inode {
    fn ino(&self) -> u64 {
        u64::from(self.ino)
    }

    fn is_live(&self) -> bool {
        !self.unlinked.load(Ordering::Acquire)
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(self.snapshot().metadata(self.storage.id as u64))
    }

    fn set_metadata(&self, patch: MetaPatch) -> SysResult<()> {
        if let Some(new_size) = patch.size {
            self.truncate(new_size as usize)?;
        }
        let meta_only = MetaPatch {
            size: None,
            ..patch
        };
        let updated = self.storage.update_inode_meta(self.ino, meta_only)?;
        let mut guard = self.inode.lock();
        guard.mode = updated.mode;
        guard.uid = updated.uid;
        guard.gid = updated.gid;
        Ok(())
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        let dir = self.snapshot();
        if !dir.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let child = self
            .storage
            .lookup_child(&dir, name)
            .ok_or(Errno::ENOENT)?;
        Ok(self.storage.intern_inode(child))
    }

    fn create(&self, name: &str, spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        let child = self.storage.create_child(self.ino, name, spec)?;
        if let Some(refreshed) = self.storage.inode(self.ino) {
            *self.inode.lock() = refreshed;
        }
        Ok(self.storage.intern_inode(child))
    }

    fn symlink(&self, name: &str, target: &str) -> SysResult<Arc<dyn Inode>> {
        self.symlink_bytes(name, target.as_bytes())
    }

    fn symlink_bytes(&self, name: &str, target: &[u8]) -> SysResult<Arc<dyn Inode>> {
        let dir = self.snapshot();
        let child = self
            .storage
            .create_symlink(self.ino, name, target, dir.uid, dir.gid)?;
        if let Some(refreshed) = self.storage.inode(self.ino) {
            *self.inode.lock() = refreshed;
        }
        Ok(self.storage.intern_inode(child))
    }

    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> SysResult<()> {
        let target_ext4 = target
            .as_any()
            .downcast_ref::<Ext4Inode>()
            .ok_or(Errno::EXDEV)?;
        if !Arc::ptr_eq(&self.storage, &target_ext4.storage) {
            return Err(Errno::EXDEV);
        }
        let new_links = self.storage.link_entry(self.ino, name, target_ext4.ino)?;
        target_ext4.set_link_count(new_links);
        if let Some(refreshed) = self.storage.inode(self.ino) {
            *self.inode.lock() = refreshed;
        }
        Ok(())
    }

    fn unlink(&self, name: &str, is_dir: bool) -> SysResult<()> {
        let (target_ino, new_links, target_is_dir) =
            self.storage.unlink_entry(self.ino, name, is_dir)?;
        if let Some(refreshed) = self.storage.inode(self.ino) {
            *self.inode.lock() = refreshed;
        }
        if let Some(active) = self.storage.active_inode_by_ino(target_ino) {
            active.set_link_count(new_links);
        } else if new_links == 0 {
            self.storage.reclaim_unlinked_inode(target_ino, target_is_dir);
        }
        Ok(())
    }

    fn rename(
        &self,
        old_name: &str,
        new_dir: &Arc<dyn Inode>,
        new_name: &str,
        flags: u32,
    ) -> SysResult<()> {
        let dst_dir = new_dir
            .as_any()
            .downcast_ref::<Ext4Inode>()
            .ok_or(Errno::EXDEV)?;
        if !Arc::ptr_eq(&self.storage, &dst_dir.storage) {
            return Err(Errno::EXDEV);
        }
        let displaced =
            self.storage
                .rename_entry(self.ino, old_name, dst_dir.ino, new_name, flags)?;
        if let Some(refreshed) = self.storage.inode(self.ino) {
            *self.inode.lock() = refreshed;
        }
        if dst_dir.ino != self.ino {
            if let Some(refreshed) = self.storage.inode(dst_dir.ino) {
                *dst_dir.inode.lock() = refreshed;
            }
        }
        if let Some((ino, links, is_dir)) = displaced {
            if let Some(active) = self.storage.active_inode_by_ino(ino) {
                active.set_link_count(links);
            } else if links == 0 {
                self.storage.reclaim_unlinked_inode(ino, is_dir);
            }
        }
        Ok(())
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        let dir = self.snapshot();
        if !dir.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        Ok(self
            .storage
            .directory_entries(&dir)
            .iter()
            .skip(offset)
            .cloned()
            .map(directory_entry)
            .collect())
    }

    fn readlink(&self) -> SysResult<String> {
        String::from_utf8(self.readlink_bytes()?).map_err(|_| Errno::EILSEQ)
    }

    fn readlink_bytes(&self) -> SysResult<Vec<u8>> {
        let node = self.snapshot();
        if !node.is_symlink() {
            return Err(Errno::EINVAL);
        }
        self.storage.read_symlink(&node)
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        self.cache
            .as_ref()
            .map(|c| Arc::clone(c) as Arc<dyn PageCacheView>)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        self.read_with_hint(offset, buf, CacheAccess::read())
    }

    fn read_with_hint(&self, offset: usize, buf: &mut [u8], access: CacheAccess) -> SysResult<usize> {
        let node = self.snapshot();
        if node.is_dir() {
            return Err(Errno::EISDIR);
        }
        if let Some(cache) = &self.cache {
            let file_size = self.live_size.load(Ordering::Acquire);
            let len = file_size.saturating_sub(offset as u64).min(buf.len() as u64) as usize;
            let mut remaining = &mut buf[..len];
            let mut pos = offset as u64;
            while !remaining.is_empty() {
                let page_idx = pos / PAGE_SIZE as u64;
                let in_page = (pos % PAGE_SIZE as u64) as usize;
                let count = remaining.len().min(PAGE_SIZE - in_page);
                let (chunk, rest) = remaining.split_at_mut(count);
                if let Some(frame) = cache.get_or_load_frame(page_idx, access)? {
                    // `chunk` may alias the same page-cache frame when reading into a MAP_SHARED buffer.
                    unsafe {
                        core::ptr::copy(
                            frame.ppn.bytes_ptr().add(in_page),
                            chunk.as_mut_ptr(),
                            count,
                        );
                    }
                } else {
                    self.storage.read_file_at(&node, pos, chunk);
                }
                pos += count as u64;
                remaining = rest;
            }
            return Ok(len);
        }
        Ok(self.storage.read_cached_at(&node, offset as u64, buf, access))
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        self.storage.check_writable()?;
        if self.inode.lock().is_dir() {
            return Err(Errno::EISDIR);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let end = (offset as u64)
            .checked_add(buf.len() as u64)
            .ok_or(Errno::EFBIG)?;
        if let Some(cache) = &self.cache {
            // Publish the new size before marking any cached page dirty. The
            // background writeback worker may run immediately after pin_dirty
            // (on another CPU); if it reads the old live_size it writes only the
            // old prefix of the page and then clears the dirty bit, losing the
            // tail bytes (e.g. the last record of a full page) on the next
            // fsync. Keeping the size update ordered before pin_dirty closes
            // that window.
            let old_live_size = self.live_size.load(Ordering::Acquire);
            let old_inode_size = self.inode.lock().size;
            let prev = self.live_size.fetch_max(end, Ordering::AcqRel);
            if end > prev {
                self.inode.lock().size = end;
            }
            let mut pos = offset as u64;
            let mut src = buf;
            let mut used_cache = true;
            while !src.is_empty() {
                let page_idx = pos / PAGE_SIZE as u64;
                let in_page = (pos % PAGE_SIZE as u64) as usize;
                let count = src.len().min(PAGE_SIZE - in_page);
                let full_overwrite = in_page == 0 && count == PAGE_SIZE;
                match cache.write_cached_page(page_idx, in_page, &src[..count], full_overwrite) {
                    Ok(true) => {}
                    Ok(false) => {
                        used_cache = false;
                        break;
                    }
                    Err(err) => {
                        self.live_size.store(old_live_size, Ordering::Release);
                        self.inode.lock().size = old_inode_size;
                        return Err(err);
                    }
                }
                pos += count as u64;
                src = &src[count..];
            }
            if used_cache {
                return Ok(buf.len());
            }
            // Fallback below bypasses the cache; restore the pre-publication
            // state if it fails so a failed write never reports a larger file.
            match self.storage.write_file_range(self.ino, offset as u64, buf) {
                Ok(updated) => {
                    self.live_size.store(updated.size, Ordering::Release);
                    *self.inode.lock() = updated;
                    return Ok(buf.len());
                }
                Err(err) => {
                    self.live_size.store(old_live_size, Ordering::Release);
                    self.inode.lock().size = old_inode_size;
                    return Err(err);
                }
            }
        }
        let updated = self.storage.write_file_range(self.ino, offset as u64, buf)?;
        self.live_size.store(updated.size, Ordering::Release);
        *self.inode.lock() = updated;
        Ok(buf.len())
    }

    fn truncate(&self, new_size: usize) -> SysResult<()> {
        self.storage.check_writable()?;
        let new_size_u64 = new_size as u64;
        let old_live_size = self.live_size.load(Ordering::Acquire);
        let old_inode = self.inode.lock().clone();
        // Publish the new in-memory size before releasing/re-dirtying the tail
        // cache page. The background eviction worker may run a FlushRange/
        // EvictPages job concurrently with our truncate_inode job (all serialized
        // on the Ext4 worker but in a different queue slot); if it reads the old
        // live_size it writes an inode with the old size after our truncate job
        // and rolls the truncate back on the next fsync.
        self.live_size.store(new_size_u64, Ordering::Release);
        self.inode.lock().size = new_size_u64;
        if let Some(cache) = &self.cache {
            // Flush any dirty pages before the new EOF first
            let keep_pages = (new_size_u64 + PAGE_SIZE as u64 - 1) / PAGE_SIZE as u64;
            if keep_pages > 0 {
                let _ = cache.flush_range(0, keep_pages);
            }
            cache.truncate_from(keep_pages);
            // If shrinking into the middle of a cached page, zero its tail in RAM too
            let rem = new_size % PAGE_SIZE;
            if rem != 0 {
                let tail_page = new_size_u64 / PAGE_SIZE as u64;
                if let Some(frame) = cache.resident_frame(tail_page) {
                    let bytes = frame.ppn.get_bytes_array();
                    bytes[rem..].fill(0);
                    cache.pin_dirty(tail_page, frame, crate::fs::qos::current_io_class());
                }
            }
        }
        let updated = match self.storage.truncate_inode(self.ino, new_size_u64) {
            Ok(updated) => updated,
            Err(err) => {
                self.live_size.store(old_live_size, Ordering::Release);
                *self.inode.lock() = old_inode;
                return Err(err);
            }
        };
        self.live_size.store(updated.size, Ordering::Release);
        *self.inode.lock() = updated;
        #[cfg(target_os = "none")]
        crate::task::invalidate_file_pages(
            (self.storage.id as u64, u64::from(self.ino)),
            (new_size + PAGE_SIZE - 1) / PAGE_SIZE,
        );
        Ok(())
    }

    fn sync_data(&self) -> SysResult<()> {
        #[cfg(target_os = "none")]
        let start = crate::arch::read_ticks();
        let result: SysResult<()> = (|| {
            self.sync_dirty_pages()?;
            if !self.storage.readonly {
                #[cfg(target_os = "none")]
                let flush_start = crate::arch::read_ticks();
                self.storage.sync_device_barrier(self.ino)?;
                #[cfg(target_os = "none")]
                crate::fs::latency::record(
                    crate::fs::latency::WaitKind::FsyncDeviceFlush,
                    crate::arch::read_ticks().saturating_sub(flush_start),
                );
            }
            Ok(())
        })();
        #[cfg(target_os = "none")]
        crate::fs::latency::record(
            crate::fs::latency::WaitKind::Fsync,
            crate::arch::read_ticks().saturating_sub(start),
        );
        result
    }

    fn sync_range(&self, offset: usize, length: usize) -> SysResult<()> {
        if self.storage.readonly {
            return Ok(());
        }
        #[cfg(target_os = "none")]
        let start = crate::arch::read_ticks();
        let result: SysResult<()> = (|| {
            if let Some(cache) = &self.cache {
                let start_page = (offset / PAGE_SIZE) as u64;
                // 全区间同步（fsync/fdatasync 传 (0, usize::MAX)）或 range 末尾
                // 超出地址空间时，直接刷全部页；避免 `usize::MAX + PAGE_SIZE - 1` 回绕成 4094。
                let end_page = if length == 0 || length == usize::MAX {
                    u64::MAX
                } else {
                    match offset.checked_add(length) {
                        Some(end) => ((end.saturating_add(PAGE_SIZE - 1)) / PAGE_SIZE) as u64,
                        None => u64::MAX,
                    }
                };
                #[cfg(target_os = "none")]
                let wait_start = crate::arch::read_ticks();
                let wait_result = cache.flush_range(start_page, end_page);
                #[cfg(target_os = "none")]
                crate::fs::latency::record(
                    crate::fs::latency::WaitKind::Ext4FlushJobWait,
                    crate::arch::read_ticks().saturating_sub(wait_start),
                );
                wait_result?;
            }
            #[cfg(target_os = "none")]
            let flush_start = crate::arch::read_ticks();
            let result = self.storage.sync_device_barrier(self.ino);
            #[cfg(target_os = "none")]
            crate::fs::latency::record(
                crate::fs::latency::WaitKind::FsyncDeviceFlush,
                crate::arch::read_ticks().saturating_sub(flush_start),
            );
            result
        })();
        #[cfg(target_os = "none")]
        crate::fs::latency::record(
            crate::fs::latency::WaitKind::Fsync,
            crate::arch::read_ticks().saturating_sub(start),
        );
        result
    }

    fn fallocate(&self, mode: u32, offset: usize, length: usize) -> SysResult<()> {
        const FALLOC_FL_KEEP_SIZE: u32 = 0x01;
        if mode & !FALLOC_FL_KEEP_SIZE != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let keep_size = mode & FALLOC_FL_KEEP_SIZE != 0;
        let updated = self
            .storage
            .fallocate_inode(self.ino, offset as u64, length as u64, keep_size)?;
        self.live_size.store(updated.size, Ordering::Release);
        *self.inode.lock() = updated;
        Ok(())
    }

    fn xattr_op(
        &self,
        name: &str,
        set_val: Option<(&[u8], usize)>,
        remove: bool,
    ) -> SysResult<Vec<u8>> {
        super::read_only_xattr(name, set_val, remove)
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        let node = self.snapshot();
        if node.is_dir() {
            return open_directory_dentry(self, dentry, flags);
        }
        let (_, writable) = flags.read_write()?;
        if self.storage.readonly && (writable || flags.contains(OpenFlags::TRUNC)) {
            return Err(Errno::EROFS);
        }
        if flags.contains(OpenFlags::DIRECTORY) {
            return Err(Errno::ENOTDIR);
        }
        if node.is_symlink() {
            return Err(Errno::ELOOP);
        }
        open_regular(self, dentry, flags)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
