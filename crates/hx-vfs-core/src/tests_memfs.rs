use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use hx_abi::{Errno, OpenFlags, SeekFrom, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_mm_types::PAGE_SIZE;
use hx_sync::{IrqSpinLock, PollEvents, Pollable, RwSpinLock, WaitQueue, WaitToken, WakeCallback};

// hx-sync uses a single-CPU boot stub when linked as a test dependency.
static TEST_MACHINE: std::sync::Mutex<()> = std::sync::Mutex::new(());

use crate::{
    resolve_parent, resolve_path, CacheAccess, CachedPage, CreateSpec, Dentry, DirEntry, FileSystem,
    FileSystemRegistry, FileSystemType, FileType, Inode, InodeMeta, MetaPatch, MountFlags,
    OpenFile, PageCacheStats, PageCacheView, RENAME_NOREPLACE,
};

const MEMFS_MAGIC: u64 = 0x0102_1994;
static NEXT_FS_ID: AtomicUsize = AtomicUsize::new(100);

struct MemPageCache {
    pages: IrqSpinLock<BTreeMap<u64, Arc<CachedPage>>>,
    flushed_pages: AtomicUsize,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

impl MemPageCache {
    fn new() -> Self {
        Self {
            pages: IrqSpinLock::new(BTreeMap::new()),
            flushed_pages: AtomicUsize::new(0),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }
}

impl PageCacheView for MemPageCache {
    fn get_or_load_page(&self, page_idx: u64, _access: CacheAccess) -> SysResult<Option<Arc<CachedPage>>> {
        let mut map = self.pages.lock();
        if let Some(page) = map.get(&page_idx) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(Arc::clone(page)));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let page = Arc::new(CachedPage::new_heap(page_idx));
        map.insert(page_idx, Arc::clone(&page));
        Ok(Some(page))
    }

    fn mark_dirty(&self, page_idx: u64) {
        if let Some(page) = self.pages.lock().get(&page_idx) {
            page.mark_dirty();
        }
    }

    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()> {
        let map = self.pages.lock();
        for (&idx, page) in map.range(start_page..end_page) {
            let _ = idx;
            if page.is_dirty() {
                page.clear_dirty();
                self.flushed_pages.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    fn truncate_from(&self, first_drop_page: u64) {
        self.pages.lock().retain(|&idx, _| idx < first_drop_page);
    }

    fn stats(&self) -> Option<PageCacheStats> {
        let resident = self.pages.lock().len();
        Some(PageCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            resident_pages: resident,
            ..PageCacheStats::default()
        })
    }
}

enum MemContent {
    Dir(BTreeMap<String, Arc<dyn Inode>>),
    File {
        size: usize,
        cache: Arc<MemPageCache>,
    },
    Symlink(String),
}

struct MemInode {
    ino: u64,
    fs_id: usize,
    next_ino: Arc<AtomicU64>,
    read_only: bool,
    meta: IrqSpinLock<InodeMeta>,
    content: RwSpinLock<MemContent>,
}

impl MemInode {
    fn new_dir(ino: u64, fs_id: usize, next_ino: Arc<AtomicU64>, mode: u16, ro: bool) -> Arc<Self> {
        Arc::new(Self {
            ino,
            fs_id,
            next_ino,
            read_only: ro,
            meta: IrqSpinLock::new(InodeMeta::new(ino, fs_id as u64, FileType::Directory, mode)),
            content: RwSpinLock::new(MemContent::Dir(BTreeMap::new())),
        })
    }

    fn new_file(ino: u64, fs_id: usize, next_ino: Arc<AtomicU64>, mode: u16, ro: bool) -> Arc<Self> {
        Arc::new(Self {
            ino,
            fs_id,
            next_ino,
            read_only: ro,
            meta: IrqSpinLock::new(InodeMeta::new(ino, fs_id as u64, FileType::Regular, mode)),
            content: RwSpinLock::new(MemContent::File {
                size: 0,
                cache: Arc::new(MemPageCache::new()),
            }),
        })
    }

    fn new_symlink(
        ino: u64,
        fs_id: usize,
        next_ino: Arc<AtomicU64>,
        target: String,
        ro: bool,
    ) -> Arc<Self> {
        let mut meta = InodeMeta::new(ino, fs_id as u64, FileType::Symlink, 0o777);
        meta.size = target.len() as u64;
        Arc::new(Self {
            ino,
            fs_id,
            next_ino,
            read_only: ro,
            meta: IrqSpinLock::new(meta),
            content: RwSpinLock::new(MemContent::Symlink(target)),
        })
    }

    fn is_dir_empty(&self) -> bool {
        match &*self.content.read() {
            MemContent::Dir(entries) => entries.is_empty(),
            _ => false,
        }
    }
}

impl Inode for MemInode {
    fn ino(&self) -> u64 {
        self.ino
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(*self.meta.lock())
    }

    fn set_metadata(&self, patch: MetaPatch) -> SysResult<()> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let mut m = self.meta.lock();
        if let Some(perm) = patch.mode {
            m.mode = m.kind.mode_bits() | (perm & 0o7777);
        }
        if let Some(uid) = patch.uid {
            m.uid = uid;
        }
        if let Some(gid) = patch.gid {
            m.gid = gid;
        }
        if let Some(a) = patch.atime {
            m.atime = a;
        }
        if let Some(mt) = patch.mtime {
            m.mtime = mt;
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        match &*self.content.read() {
            MemContent::Dir(entries) => entries
                .get(name)
                .map(|node| Arc::clone(node) as Arc<dyn Inode>)
                .ok_or(Errno::ENOENT),
            _ => Err(Errno::ENOTDIR),
        }
    }

    fn create(&self, name: &str, spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let mut content = self.content.write();
        let entries = match &mut *content {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
        let child = match spec.kind {
            FileType::Directory => {
                MemInode::new_dir(ino, self.fs_id, Arc::clone(&self.next_ino), spec.mode, false)
            }
            FileType::Regular => {
                MemInode::new_file(ino, self.fs_id, Arc::clone(&self.next_ino), spec.mode, false)
            }
            _ => return Err(Errno::EOPNOTSUPP),
        };
        {
            let mut meta = child.meta.lock();
            meta.uid = spec.uid;
            meta.gid = spec.gid;
            meta.rdev = spec.rdev;
        }
        entries.insert(String::from(name), Arc::clone(&child) as Arc<dyn Inode>);
        Ok(child)
    }

    fn symlink(&self, name: &str, target: &str) -> SysResult<Arc<dyn Inode>> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let mut content = self.content.write();
        let entries = match &mut *content {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
        let link = MemInode::new_symlink(
            ino,
            self.fs_id,
            Arc::clone(&self.next_ino),
            String::from(target),
            false,
        );
        entries.insert(String::from(name), Arc::clone(&link) as Arc<dyn Inode>);
        Ok(link)
    }

    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> SysResult<()> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let target_mem = target
            .as_any()
            .downcast_ref::<MemInode>()
            .ok_or(Errno::EXDEV)?;
        if target_mem.fs_id != self.fs_id {
            return Err(Errno::EXDEV);
        }
        if target_mem.metadata()?.kind == FileType::Directory {
            return Err(Errno::EPERM);
        }
        let mut content = self.content.write();
        let entries = match &mut *content {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        target_mem.meta.lock().nlink += 1;
        entries.insert(String::from(name), Arc::clone(target));
        Ok(())
    }

    fn unlink(&self, name: &str, is_dir: bool) -> SysResult<()> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let mut content = self.content.write();
        let entries = match &mut *content {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        let target = entries.get(name).ok_or(Errno::ENOENT)?;
        let kind = target.metadata()?.kind;
        match (kind == FileType::Directory, is_dir) {
            (true, false) => return Err(Errno::EISDIR),
            (false, true) => return Err(Errno::ENOTDIR),
            (true, true) => {
                if let Some(mem) = target.as_any().downcast_ref::<MemInode>() {
                    if !mem.is_dir_empty() {
                        return Err(Errno::ENOTEMPTY);
                    }
                }
            }
            (false, false) => {}
        }
        let removed = entries.remove(name).unwrap();
        if let Some(mem) = removed.as_any().downcast_ref::<MemInode>() {
            let mut m = mem.meta.lock();
            m.nlink = m.nlink.saturating_sub(1);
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
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let dst = new_dir
            .as_any()
            .downcast_ref::<MemInode>()
            .ok_or(Errno::EXDEV)?;
        if dst.fs_id != self.fs_id {
            return Err(Errno::EXDEV);
        }
        let same_dir = core::ptr::eq(self, dst);
        if same_dir {
            let mut content = self.content.write();
            let entries = match &mut *content {
                MemContent::Dir(e) => e,
                _ => return Err(Errno::ENOTDIR),
            };
            let src_node = entries.get(old_name).cloned().ok_or(Errno::ENOENT)?;
            let src_is_dir = src_node.metadata()?.kind == FileType::Directory;
            if let Some(existing) = entries.get(new_name) {
                if flags & RENAME_NOREPLACE != 0 {
                    return Err(Errno::EEXIST);
                }
                let dst_is_dir = existing.metadata()?.kind == FileType::Directory;
                if src_is_dir && !dst_is_dir {
                    return Err(Errno::ENOTDIR);
                }
                if !src_is_dir && dst_is_dir {
                    return Err(Errno::EISDIR);
                }
                if dst_is_dir {
                    if let Some(mem) = existing.as_any().downcast_ref::<MemInode>() {
                        if !mem.is_dir_empty() {
                            return Err(Errno::ENOTEMPTY);
                        }
                    }
                }
            }
            entries.remove(old_name);
            entries.insert(String::from(new_name), src_node);
            return Ok(());
        }

        // Pointer-ordered lock acquisition between two distinct directories (Redline 3).
        let self_ptr = self as *const MemInode as usize;
        let dst_ptr = dst as *const MemInode as usize;
        let (mut src_guard, mut dst_guard) = if self_ptr < dst_ptr {
            let a = self.content.write();
            let b = dst.content.write();
            (a, b)
        } else {
            let b = dst.content.write();
            let a = self.content.write();
            (a, b)
        };
        let src_entries = match &mut *src_guard {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        let dst_entries = match &mut *dst_guard {
            MemContent::Dir(e) => e,
            _ => return Err(Errno::ENOTDIR),
        };
        let src_node = src_entries.get(old_name).cloned().ok_or(Errno::ENOENT)?;
        let src_is_dir = src_node.metadata()?.kind == FileType::Directory;
        if let Some(existing) = dst_entries.get(new_name) {
            if flags & RENAME_NOREPLACE != 0 {
                return Err(Errno::EEXIST);
            }
            let dst_is_dir = existing.metadata()?.kind == FileType::Directory;
            if src_is_dir && !dst_is_dir {
                return Err(Errno::ENOTDIR);
            }
            if !src_is_dir && dst_is_dir {
                return Err(Errno::EISDIR);
            }
            if dst_is_dir {
                if let Some(mem) = existing.as_any().downcast_ref::<MemInode>() {
                    if !mem.is_dir_empty() {
                        return Err(Errno::ENOTEMPTY);
                    }
                }
            }
        }
        src_entries.remove(old_name);
        dst_entries.insert(String::from(new_name), src_node);
        Ok(())
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        match &*self.content.read() {
            MemContent::Dir(entries) => Ok(entries
                .iter()
                .skip(offset)
                .filter_map(|(name, node)| {
                    let m = node.metadata().ok()?;
                    Some(DirEntry {
                        name: name.clone(),
                        ino: m.ino,
                        kind: m.kind,
                    })
                })
                .collect()),
            _ => Err(Errno::ENOTDIR),
        }
    }

    fn readlink(&self) -> SysResult<String> {
        match &*self.content.read() {
            MemContent::Symlink(target) => Ok(target.clone()),
            _ => Err(Errno::EINVAL),
        }
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        match &*self.content.read() {
            MemContent::File { cache, .. } => Some(Arc::clone(cache) as Arc<dyn PageCacheView>),
            _ => None,
        }
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        let (size, cache) = match &*self.content.read() {
            MemContent::File { size, cache } => (*size, Arc::clone(cache)),
            MemContent::Dir(_) => return Err(Errno::EISDIR),
            _ => return Err(Errno::EINVAL),
        };
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let to_read = (size - offset).min(buf.len());
        let mut done = 0usize;
        while done < to_read {
            let pos = offset + done;
            let page_idx = (pos / PAGE_SIZE) as u64;
            let page_off = pos % PAGE_SIZE;
            let page = cache.get_or_load_page(page_idx, CacheAccess::read())?.expect("all memory-backed pages are cacheable");
            let n = page.read_bytes(page_off, &mut buf[done..to_read]);
            done += n;
        }
        Ok(done)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let cache = match &*self.content.read() {
            MemContent::File { cache, .. } => Arc::clone(cache),
            MemContent::Dir(_) => return Err(Errno::EISDIR),
            _ => return Err(Errno::EINVAL),
        };
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done;
            let page_idx = (pos / PAGE_SIZE) as u64;
            let page_off = pos % PAGE_SIZE;
            let page = cache.get_or_load_page(page_idx, CacheAccess::Write)?.expect("all memory-backed pages are cacheable");
            let n = page.write_bytes(page_off, &buf[done..]);
            cache.mark_dirty(page_idx);
            done += n;
        }
        let new_end = offset + done;
        if let MemContent::File { size, .. } = &mut *self.content.write() {
            if new_end > *size {
                *size = new_end;
                self.meta.lock().size = new_end as u64;
            }
        }
        Ok(done)
    }

    fn truncate(&self, new_size: usize) -> SysResult<()> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        let mut content = self.content.write();
        match &mut *content {
            MemContent::File { size, cache } => {
                if new_size < *size {
                    let first_drop = ((new_size + PAGE_SIZE - 1) / PAGE_SIZE) as u64;
                    cache.truncate_from(first_drop);
                    let tail = new_size % PAGE_SIZE;
                    if tail != 0 {
                        let page = cache
                            .get_or_load_page((new_size / PAGE_SIZE) as u64, CacheAccess::Write)?.expect("all memory-backed pages are cacheable");
                        page.zero_range(tail, PAGE_SIZE - tail);
                    }
                }
                *size = new_size;
                self.meta.lock().size = new_size as u64;
                Ok(())
            }
            MemContent::Dir(_) => Err(Errno::EISDIR),
            _ => Err(Errno::EINVAL),
        }
    }

    fn sync_data(&self) -> SysResult<()> {
        if let Some(cache) = self.page_cache() {
            cache.flush_range(0, u64::MAX)?;
        }
        Ok(())
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        let (readable, writable) = flags.read_write()?;
        if self.metadata()?.kind == FileType::Directory && writable {
            return Err(Errno::EISDIR);
        }
        if writable && self.read_only {
            return Err(Errno::EROFS);
        }
        if flags.contains(OpenFlags::TRUNC) && writable {
            self.truncate(0)?;
        }
        Ok(Arc::new(MemOpenFile {
            dentry,
            inode: self,
            flags: IrqSpinLock::new(flags),
            offset: IrqSpinLock::new(0),
            readable,
            writable,
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct MemOpenFile {
    dentry: Option<Arc<Dentry>>,
    inode: Arc<MemInode>,
    flags: IrqSpinLock<OpenFlags>,
    offset: IrqSpinLock<usize>,
    readable: bool,
    writable: bool,
}

impl OpenFile for MemOpenFile {
    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(Arc::clone(&self.inode) as Arc<dyn Inode>)
    }

    fn flags(&self) -> OpenFlags {
        *self.flags.lock()
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        *self.flags.lock() = flags;
        Ok(())
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        if !self.readable {
            return Err(Errno::EBADF);
        }
        let mut off = self.offset.lock();
        let n = self.inode.read_at(*off, buf)?;
        *off += n;
        Ok(n)
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        if !self.writable {
            return Err(Errno::EBADF);
        }
        let append = self.flags().contains(OpenFlags::APPEND);
        let mut off = self.offset.lock();
        if append {
            *off = self.inode.metadata()?.size as usize;
        }
        let n = self.inode.write_at(*off, buf)?;
        *off += n;
        Ok(n)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        if !self.readable {
            return Err(Errno::EBADF);
        }
        self.inode.read_at(offset, buf)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        if !self.writable {
            return Err(Errno::EBADF);
        }
        self.inode.write_at(offset, buf)
    }

    fn seek(&self, pos: SeekFrom) -> SysResult<usize> {
        let size = self.inode.metadata()?.size as i64;
        let mut off = self.offset.lock();
        let target = match pos {
            SeekFrom::Start(v) => v as i64,
            SeekFrom::Current(delta) => (*off as i64).checked_add(delta).ok_or(Errno::EOVERFLOW)?,
            SeekFrom::End(delta) => size.checked_add(delta).ok_or(Errno::EOVERFLOW)?,
        };
        if target < 0 {
            return Err(Errno::EINVAL);
        }
        *off = target as usize;
        Ok(*off)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct TestMemFs {
    id: usize,
    read_only: bool,
    root: Arc<Dentry>,
}

impl TestMemFs {
    fn new(read_only: bool) -> Arc<Self> {
        let id = NEXT_FS_ID.fetch_add(1, Ordering::Relaxed);
        let next_ino = Arc::new(AtomicU64::new(2));
        let root_inode = MemInode::new_dir(1, id, next_ino, 0o755, read_only);
        Arc::new_cyclic(|weak: &alloc::sync::Weak<Self>| {
            let fs_weak: alloc::sync::Weak<dyn FileSystem> = weak.clone();
            let root = Dentry::new_root(fs_weak, root_inode);
            Self {
                id,
                read_only,
                root,
            }
        })
    }
}

impl FileSystem for TestMemFs {
    fn fs_id(&self) -> usize {
        self.id
    }

    fn fs_type(&self) -> &'static str {
        "tmpfs"
    }

    fn magic(&self) -> u64 {
        MEMFS_MAGIC
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(StatFs {
            f_type: MEMFS_MAGIC as i64,
            f_bsize: PAGE_SIZE as i64,
            f_blocks: 1024,
            f_bfree: 512,
            f_bavail: 512,
            f_files: 1024,
            f_ffree: 1000,
            f_namelen: 255,
            f_frsize: PAGE_SIZE as i64,
            ..StatFs::default()
        })
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct TestTmpFsType;

impl FileSystemType for TestTmpFsType {
    fn name(&self) -> &'static str {
        "tmpfs"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["ramfs"]
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(TestMemFs::new(flags.contains(MountFlags::RDONLY)))
    }
}

struct MockPollableFd {
    tag: u32,
    ready: AtomicBool,
    wq: WaitQueue,
}

impl Pollable for MockPollableFd {
    fn poll(
        &self,
        events: PollEvents,
        waiter: Option<(&Arc<dyn WakeCallback>, &mut Vec<WaitToken>)>,
    ) -> PollEvents {
        if let Some((cb, tokens)) = waiter {
            tokens.push(self.wq.register_callback(events, Arc::clone(cb)));
        }
        if self.ready.load(Ordering::Acquire) {
            PollEvents::IN & events
        } else {
            PollEvents::empty()
        }
    }

    fn poll_generations(&self) -> (u64, u64) {
        (7, 3)
    }
}

impl OpenFile for MockPollableFd {
    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR | OpenFlags::NONBLOCK
    }

    fn read(&self, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EAGAIN)
    }

    fn write(&self, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EAGAIN)
    }

    fn pollable(&self) -> Option<&dyn Pollable> {
        Some(self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn registry_dynamic_mount_and_nested_mount_traversal() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let reg = FileSystemRegistry::new();
    reg.register(Arc::new(TestTmpFsType)).unwrap();
    assert_eq!(reg.register(Arc::new(TestTmpFsType)), Err(Errno::EEXIST));
    assert!(reg.get("tmpfs").is_some());
    assert!(reg.get("ramfs").is_some());
    assert!(reg.get("unknown").is_none());

    let root_fs = reg.mount("tmpfs", "root", None, MountFlags::empty()).unwrap();
    let root = root_fs.root_dentry();
    let mnt = root.create_child("mnt", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let _hidden = mnt.create_child("under_mount", CreateSpec::new(FileType::Regular, 0o644)).unwrap();

    // Mount a second filesystem at /mnt via alias "ramfs"
    let sub_fs = reg.mount("ramfs", "sub", None, MountFlags::empty()).unwrap();
    mnt.mount(Arc::clone(&sub_fs)).unwrap();

    // Lookup /mnt crosses into sub_fs; file underneath is hidden
    let resolved_mnt = resolve_path(&root, &root, "/mnt", true).unwrap();
    assert_eq!(resolved_mnt.fs().unwrap().fs_id(), sub_fs.fs_id());
    assert_eq!(resolved_mnt.full_path(), "/mnt");
    assert_eq!(resolve_path(&root, &root, "/mnt/under_mount", true).err(), Some(Errno::ENOENT));

    // Create file inside /mnt and verify `..` crosses cleanly back to root
    let sub_dir = resolved_mnt
        .create_child("sub", CreateSpec::new(FileType::Directory, 0o755))
        .unwrap();
    assert_eq!(sub_dir.full_path(), "/mnt/sub");
    let back_to_root = resolve_path(&root, &sub_dir, "../..", true).unwrap();
    assert!(Arc::ptr_eq(&back_to_root, &root));

    // Cannot unlink or rename an active mountpoint
    assert_eq!(root.unlink_child("mnt", true), Err(Errno::EBUSY));
    assert_eq!(root.rename_child("mnt", &root, "mnt2", 0), Err(Errno::EBUSY));

    // Unmount restores visibility of underlying directory
    mnt.unmount().unwrap();
    assert!(resolve_path(&root, &root, "/mnt/under_mount", true).is_ok());
}

#[test]
fn path_resolution_symlinks_and_eloop_detection() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let root_fs = TestMemFs::new(false);
    let root = root_fs.root_dentry();
    let etc = root.create_child("etc", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let cfg = etc.create_child("app.conf", CreateSpec::new(FileType::Regular, 0o644)).unwrap();
    let file = cfg
        .inode()
        .unwrap()
        .open(Some(Arc::clone(&cfg)), OpenFlags::RDWR)
        .unwrap();
    file.write(b"mode=fast").unwrap();

    // Relative and absolute symlinks
    root.symlink_child("conf_rel", "etc/app.conf").unwrap();
    etc.symlink_child("dir_abs", "/etc").unwrap();
    etc.symlink_child("chain", "dir_abs/app.conf").unwrap();

    let d1 = resolve_path(&root, &root, "/conf_rel", true).unwrap();
    assert_eq!(d1.inode().unwrap().ino(), cfg.inode().unwrap().ino());

    // follow_final = false returns symlink itself
    let d_no_follow = resolve_path(&root, &root, "/conf_rel", false).unwrap();
    assert_eq!(d_no_follow.inode().unwrap().metadata().unwrap().kind, FileType::Symlink);
    assert_eq!(d_no_follow.inode().unwrap().readlink().unwrap(), "etc/app.conf");

    // Multi-hop chain resolves to target regular file
    let d_chain = resolve_path(&root, &etc, "chain", true).unwrap();
    let mut buf = [0u8; 16];
    let n = d_chain.inode().unwrap().read_at(0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"mode=fast");

    // Nested expansions take precedence over the borrowed suffix. A missing
    // component is a creation target only when both sources are exhausted.
    root.symlink_child("alias", "etc/dir_abs/").unwrap();
    let leaf = resolve_path(&root, &root, "/alias//chain", false).unwrap();
    assert_eq!(leaf.inode().unwrap().readlink().unwrap(), "dir_abs/app.conf");
    let via_alias = resolve_path(&root, &root, "/alias//chain", true).unwrap();
    assert_eq!(via_alias.inode().unwrap().ino(), cfg.inode().unwrap().ino());
    root.symlink_child("dangling", "alias/new").unwrap();
    for path in ["/alias/new", "/dangling"] {
        match crate::resolve_lookup(&root, &root, path, true).unwrap() {
            crate::PathLookup::Missing { parent, name } => {
                assert_eq!(parent.full_path(), "/etc");
                assert_eq!(name, "new");
            }
            crate::PathLookup::Existing(_) => panic!("unexpected existing target"),
        }
    }
    assert_eq!(crate::resolve_lookup(&root, &root, "/dangling/child", true).err(), Some(Errno::ENOENT));

    // Trailing slash on regular file fails with ENOTDIR
    assert_eq!(resolve_path(&root, &root, "/etc/app.conf/", true).err(), Some(Errno::ENOTDIR));
    assert_eq!(
        resolve_path(&root, &root, "/etc/app.conf/child", true).err(),
        Some(Errno::ENOTDIR)
    );

    // Circular symlink triggers ELOOP
    root.symlink_child("loop_a", "loop_b").unwrap();
    root.symlink_child("loop_b", "loop_a").unwrap();
    assert_eq!(resolve_path(&root, &root, "/loop_a", true).err(), Some(Errno::ELOOP));

    // resolve_parent extracts parent + leaf without following leaf symlink
    let (parent, leaf) = resolve_parent(&root, &root, "/etc/dir_abs/chain").unwrap();
    assert_eq!(parent.full_path(), "/etc");
    assert_eq!(leaf, "chain");
}

#[test]
fn rename_semantics_cross_dir_errors_and_exdev() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let root_fs = TestMemFs::new(false);
    let root = root_fs.root_dentry();
    let a = root.create_child("a", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let b = root.create_child("b", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let f = a.create_child("file.txt", CreateSpec::new(FileType::Regular, 0o644)).unwrap();
    f.inode().unwrap().write_at(0, b"payload").unwrap();

    // Cross-directory rename preserves inode and data
    a.rename_child("file.txt", &b, "moved.txt", 0).unwrap();
    assert_eq!(resolve_path(&root, &root, "/a/file.txt", true).err(), Some(Errno::ENOENT));
    let moved = resolve_path(&root, &root, "/b/moved.txt", true).unwrap();
    let mut buf = [0u8; 16];
    let n = moved.inode().unwrap().read_at(0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"payload");

    // Non-empty directory cannot be overwritten; file cannot overwrite dir; dir cannot move into self
    let sub = b.create_child("sub", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    sub.create_child("keep", CreateSpec::new(FileType::Regular, 0o644)).unwrap();
    assert_eq!(root.rename_child("a", &b, "sub", 0), Err(Errno::ENOTEMPTY));
    assert_eq!(b.rename_child("moved.txt", &b, "sub", 0), Err(Errno::EISDIR));
    assert_eq!(root.rename_child("b", &sub, "cycle", 0), Err(Errno::EINVAL));

    // Cross-mount rename fails with EXDEV
    let mnt = root.create_child("mnt", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let sub_fs = TestMemFs::new(false);
    mnt.mount(sub_fs).unwrap();
    let mnt_eff = resolve_path(&root, &root, "/mnt", true).unwrap();
    assert_eq!(b.rename_child("moved.txt", &mnt_eff, "x", 0), Err(Errno::EXDEV));
}

#[test]
fn renamed_directory_keeps_open_dentry_and_cached_descendants() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let fs = TestMemFs::new(false);
    let root = fs.root_dentry();
    let source = root.create_child("old", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let child = source.create_child("child", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    let destination = root.create_child("dest", CreateSpec::new(FileType::Directory, 0o755)).unwrap();
    assert_eq!(destination.lookup_child("new").err(), Some(Errno::ENOENT));

    root.rename_child("old", &destination, "new", 0).unwrap();

    assert_eq!(root.lookup_child("old").err(), Some(Errno::ENOENT));
    assert!(Arc::ptr_eq(&destination.lookup_child("new").unwrap(), &source));
    assert!(Arc::ptr_eq(&source.lookup_child("..").unwrap(), &destination));
    assert!(Arc::ptr_eq(&source.lookup_child("child").unwrap(), &child));
    assert_eq!(source.full_path(), "/dest/new");
    assert_eq!(child.full_path(), "/dest/new/child");
}

#[test]
fn rename_respects_noreplace_and_preserves_hard_links() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let fs = TestMemFs::new(false);
    let root = fs.root_dentry();
    let spec = CreateSpec { uid: 42, gid: 17, ..CreateSpec::new(FileType::Regular, 0o640) };
    let source = root.create_child("source", spec).unwrap();
    let meta = source.inode().unwrap().metadata().unwrap();
    assert_eq!((meta.uid, meta.gid, meta.mode & 0o777), (42, 17, 0o640));
    let alias = root.link_child("alias", &source).unwrap();
    assert_eq!(
        root.rename_child("source", &root, "alias", RENAME_NOREPLACE),
        Err(Errno::EEXIST)
    );
    root.rename_child("source", &root, "alias", 0).unwrap();
    assert!(Arc::ptr_eq(&root.lookup_child("source").unwrap(), &source));
    assert!(Arc::ptr_eq(&root.lookup_child("alias").unwrap(), &alias));

    let target = root.create_child("target", spec).unwrap();
    root.rename_child("source", &root, "target", 0).unwrap();
    assert!(Arc::ptr_eq(&root.lookup_child("target").unwrap(), &source));
    assert!(!target.is_connected());
    assert!(target.inode().is_some());
}

#[test]
fn page_cache_dirty_flush_truncate_and_open_file_decoupling() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let root_fs = TestMemFs::new(false);
    let root = root_fs.root_dentry();
    let d = root.create_child("data.bin", CreateSpec::new(FileType::Regular, 0o644)).unwrap();
    let inode = d.inode().unwrap();
    let file = inode
        .clone()
        .open(Some(Arc::clone(&d)), OpenFlags::RDWR)
        .unwrap();

    // Write across 2 pages via OpenFile::write + seek + read_at
    let block = alloc::vec![0xABu8; PAGE_SIZE + 128];
    assert_eq!(file.write(&block).unwrap(), PAGE_SIZE + 128);
    assert_eq!(file.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap(), PAGE_SIZE);
    let mut tail = [0u8; 128];
    assert_eq!(file.read(&mut tail).unwrap(), 128);
    assert!(tail.iter().all(|&b| b == 0xAB));

    // Verify PageCacheView dirty tracking, flush_range, and truncate_from
    let cache = inode.page_cache().unwrap();
    let p0 = cache.get_or_load_page(0, CacheAccess::read()).unwrap().unwrap();
    let p1 = cache.get_or_load_page(1, CacheAccess::read()).unwrap().unwrap();
    assert!(p0.is_dirty() && p1.is_dirty());
    cache.flush_range(0, 2).unwrap();
    assert!(!p0.is_dirty() && !p1.is_dirty());
    assert_eq!(cache.stats().unwrap().resident_pages, 2);

    inode.truncate(64).unwrap();
    assert_eq!(cache.stats().unwrap().resident_pages, 1);
    let mut check = [0u8; 128];
    assert_eq!(file.read_at(0, &mut check).unwrap(), 64);

    // OpenFile::as_any() and Pollable decoupling without reverse VFS dependencies
    let mock: Arc<dyn OpenFile> = Arc::new(MockPollableFd {
        tag: 0xCAFE,
        ready: AtomicBool::new(true),
        wq: WaitQueue::new(),
    });
    assert_eq!(mock.as_any().downcast_ref::<MockPollableFd>().unwrap().tag, 0xCAFE);
    let p = mock.pollable().unwrap();
    assert_eq!(p.poll(PollEvents::IN | PollEvents::OUT, None), PollEvents::IN);
    assert_eq!(p.poll_generations(), (7, 3));
}

#[test]
fn hard_link_nlink_and_negative_dcache_refresh() {
    let _machine = TEST_MACHINE.lock().unwrap();
    let root_fs = TestMemFs::new(false);
    let root = root_fs.root_dentry();

    // Populate a negative dcache entry, then create the file and verify positive lookup succeeds
    assert_eq!(root.lookup_child("ghost").err(), Some(Errno::ENOENT));
    let orig = root.create_child("ghost", CreateSpec::new(FileType::Regular, 0o644)).unwrap();
    orig.inode().unwrap().write_at(0, b"shared").unwrap();

    // Hard link shares the same inode and increments nlink
    let alias = root.link_child("alias", &orig).unwrap();
    assert_eq!(alias.inode().unwrap().ino(), orig.inode().unwrap().ino());
    assert_eq!(orig.inode().unwrap().metadata().unwrap().nlink, 2);

    // Unlinking original leaves alias readable with nlink == 1
    root.unlink_child("ghost", false).unwrap();
    assert_eq!(resolve_path(&root, &root, "/ghost", true).err(), Some(Errno::ENOENT));
    let found = resolve_path(&root, &root, "/alias", true).unwrap();
    assert_eq!(found.inode().unwrap().metadata().unwrap().nlink, 1);
    let mut buf = [0u8; 8];
    let n = found.inode().unwrap().read_at(0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"shared");
}
