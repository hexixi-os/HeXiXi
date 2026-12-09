mod file;

use super::opened::open_regular_with_guard;
use super::{open_directory_dentry, open_regular, page_cache, OpenFlags};
use crate::config::PAGE_SIZE;
use crate::drivers::block::EasyFsBlockAdapter;
use crate::sync::{IrqSpinLock, SleepMutex};
use alloc::{
    boxed::Box,
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::any::Any;
use easy_fs::{block_cache_sync_device, EasyFileSystem, FsError, Inode as DiskInode};
use hx_abi::{Errno, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{
    CacheAccess, CreateSpec, Dentry, DirEntry, FileSystem, FileSystemType, FileType, Inode,
    InodeMeta, MetaPatch, MountFlags, OpenFile, PageCacheView, RENAME_NOREPLACE,
};
use page_cache::InodePageCache;

pub(super) const MAGIC: u64 = 0x3b80_0001;
const DEVICE_BASE: u64 = 1 << 25;
lazy_static::lazy_static! {
    static ref ACTIVE: SleepMutex<Option<Weak<EasyFsStorage>>> = SleepMutex::new(None);
}

fn errno(error: FsError) -> Errno {
    match error {
        FsError::Invalid => Errno::EINVAL,
        FsError::NoSpace => Errno::ENOSPC,
        FsError::Exists => Errno::EEXIST,
        FsError::NotFound => Errno::ENOENT,
        FsError::NotDirectory => Errno::ENOTDIR,
        FsError::IsDirectory => Errno::EISDIR,
        FsError::NotEmpty => Errno::ENOTEMPTY,
        FsError::NameTooLong => Errno::ENAMETOOLONG,
        FsError::FileTooLarge => Errno::EFBIG,
        FsError::CrossDevice => Errno::EXDEV,
    }
}

pub(super) struct PersistentFsType;

impl FileSystemType for PersistentFsType {
    fn name(&self) -> &'static str {
        "easyfs"
    }

    fn requires_block_device(&self) -> bool {
        true
    }

    fn mount(
        &self,
        source: &str,
        device: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        if source != "/dev/vdb" {
            return Err(Errno::ENODEV);
        }
        if !(flags - (MountFlags::RDONLY | MountFlags::SILENT)).is_empty() {
            return Err(Errno::EINVAL);
        }
        let mut active = ACTIVE.lock();
        if active.as_ref().and_then(Weak::upgrade).is_some() {
            return Err(Errno::EBUSY);
        }
        let disk = device.ok_or(Errno::ENODEV)?;
        let readonly = flags.contains(MountFlags::RDONLY);
        if !readonly && disk.is_read_only() {
            return Err(Errno::EROFS);
        }
        let mut header = [0; easy_fs::BLOCK_SZ];
        disk.read_blocks(0, &mut header)?;
        if header[..4] != (MAGIC as u32).to_le_bytes() {
            return Err(Errno::EINVAL);
        }
        let storage = EasyFsStorage::new(disk, readonly, false)?;
        *active = Some(Arc::downgrade(&storage));
        Ok(Arc::new_cyclic(|weak: &Weak<PersistentFs>| PersistentFs {
            root: storage.root_dentry(weak.clone()),
            storage,
        }))
    }
}

pub(super) struct PersistentFs {
    storage: Arc<EasyFsStorage>,
    root: Arc<Dentry>,
}

impl PersistentFs {
    pub(super) fn sync_active() -> SysResult<()> {
        let active = ACTIVE.lock().as_ref().and_then(Weak::upgrade);
        active.map_or(Ok(()), |storage| storage.sync())
    }
}

impl FileSystem for PersistentFs {
    fn fs_id(&self) -> usize {
        self.storage.fs_id()
    }

    fn fs_type(&self) -> &'static str {
        "easyfs"
    }

    fn magic(&self) -> u64 {
        MAGIC
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        self.root.clone()
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(self.storage.statfs())
    }

    fn sync(&self) -> SysResult<()> {
        self.storage.sync()
    }

    fn is_read_only(&self) -> bool {
        self.storage.readonly()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Backing-device state and inode identities shared by the boot and secondary EasyFS volumes.
pub(super) struct EasyFsStorage {
    id: usize,
    disk: Arc<dyn BlockDevice>,
    device: Arc<dyn easy_fs::BlockDevice>,
    boot: bool,
    readonly: bool,
    root: Arc<DiskInode>,
    // Serialize namespace I/O with inode interning and deferred removal.
    nodes: SleepMutex<BTreeMap<u32, Arc<PersistentNode>>>,
}

impl EasyFsStorage {
    pub(super) fn new(
        disk: Arc<dyn BlockDevice>,
        readonly: bool,
        boot: bool,
    ) -> SysResult<Arc<Self>> {
        let device: Arc<dyn easy_fs::BlockDevice> = EasyFsBlockAdapter::new(disk.clone());
        let filesystem = if boot {
            EasyFileSystem::open(device.clone())
        } else {
            EasyFileSystem::try_open(device.clone(), disk.num_blocks()).map_err(errno)?
        };
        Ok(Arc::new(Self {
            id: page_cache::new_fs_id(),
            disk,
            device,
            boot,
            readonly,
            root: Arc::new(EasyFileSystem::root_inode(&filesystem)),
            nodes: SleepMutex::new(BTreeMap::new()),
        }))
    }

    pub(super) fn fs_id(&self) -> usize {
        self.id
    }

    pub(super) fn readonly(&self) -> bool {
        self.readonly
    }

    pub(super) fn statfs(&self) -> StatFs {
        let usage = self.space_usage();
        StatFs {
            f_type: MAGIC as i64,
            f_bsize: easy_fs::BLOCK_SZ as i64,
            f_blocks: usage.blocks,
            f_bfree: usage.free_blocks,
            f_bavail: usage.free_blocks,
            f_files: usage.inodes,
            f_ffree: usage.free_inodes,
            f_namelen: easy_fs::NAME_LENGTH_LIMIT as i64,
            f_frsize: easy_fs::BLOCK_SZ as i64,
            ..StatFs::default()
        }
    }

    pub(super) fn root_dentry(self: &Arc<Self>, fs: Weak<dyn FileSystem>) -> Arc<Dentry> {
        let inode = self.intern(&mut self.nodes.lock(), self.root.clone());
        Dentry::new_root(fs, inode)
    }

    fn space_usage(&self) -> easy_fs::SpaceUsage {
        self.root.space_usage()
    }

    fn dev(&self) -> u64 {
        DEVICE_BASE + self.id as u64
    }

    fn check_writable(&self) -> SysResult<()> {
        if self.readonly {
            return Err(Errno::EROFS);
        }
        Ok(())
    }

    fn intern(
        self: &Arc<Self>,
        nodes: &mut BTreeMap<u32, Arc<PersistentNode>>,
        inode: Arc<DiskInode>,
    ) -> Arc<PersistentNode> {
        nodes
            .entry(inode.id())
            .or_insert_with(|| {
                let kind = inode_kind(&inode);
                let cache = (!self.boot && kind == FileType::Regular).then(|| {
                    let read_inode = Arc::clone(&inode);
                    let write_inode = Arc::clone(&inode);
                    Arc::new(
                        InodePageCache::new(self.id, inode.id(), move |page_idx, buf| {
                            read_inode.read_at(page_idx as usize * PAGE_SIZE, buf);
                            Ok(())
                        })
                        .with_flusher(move |page_idx, buf| {
                            let start = page_idx as usize * PAGE_SIZE;
                            let count = write_inode.size().saturating_sub(start).min(PAGE_SIZE);
                            if count != 0 {
                                write_inode
                                    .try_write_at(start, &buf[..count])
                                    .map_err(errno)?;
                            }
                            Ok(())
                        }),
                    )
                });
                Arc::new_cyclic(|node| PersistentNode {
                    kind,
                    inode,
                    fs: Arc::downgrade(self),
                    fs_id: self.id,
                    boot: self.boot,
                    self_weak: node.clone(),
                    life: IrqSpinLock::new(Life {
                        linked: true,
                        writers: 0,
                        executables: 0,
                    }),
                    cache,
                })
            })
            .clone()
    }

    fn detach(nodes: &mut BTreeMap<u32, Arc<PersistentNode>>, inode: Arc<DiskInode>) {
        if let Some(node) = nodes.remove(&inode.id()) {
            node.life.lock().linked = false;
        } else {
            inode.reap();
        }
    }

    fn barrier(&self) -> SysResult<()> {
        if self.readonly {
            return Ok(());
        }
        block_cache_sync_device(&self.device);
        self.disk.flush()
    }

    pub(super) fn sync(&self) -> SysResult<()> {
        if self.readonly {
            return Ok(());
        }
        let nodes: Vec<_> = self.nodes.lock().values().cloned().collect();
        for node in &nodes {
            node.writeback(0, usize::MAX)?;
        }
        self.barrier()?;
        for node in &nodes {
            node.finish_writeback(0, usize::MAX);
        }
        Ok(())
    }

    fn sync_node(&self, node: &PersistentNode, offset: usize, length: usize) -> SysResult<()> {
        if self.readonly {
            return Ok(());
        }
        if length != 0 {
            node.writeback(offset, length)?;
        }
        self.barrier()?;
        if length != 0 {
            node.finish_writeback(offset, length);
        }
        Ok(())
    }

    fn sync_boot_metadata(&self) {
        if self.boot {
            block_cache_sync_device(&self.device);
        }
    }
}

impl Drop for EasyFsStorage {
    fn drop(&mut self) {
        page_cache::discard_fs(self.id);
    }
}

pub(super) struct PersistentNode {
    inode: Arc<DiskInode>,
    kind: FileType,
    fs: Weak<EasyFsStorage>,
    fs_id: usize,
    boot: bool,
    self_weak: Weak<Self>,
    life: IrqSpinLock<Life>,
    cache: Option<Arc<InodePageCache>>,
}

struct Life {
    linked: bool,
    writers: usize,
    executables: usize,
}

struct OpenGuard {
    _writer: Option<WriteAccess>,
    _storage: Arc<EasyFsStorage>,
}

struct WriteAccess(Arc<PersistentNode>);

impl Drop for WriteAccess {
    fn drop(&mut self) {
        self.0.life.lock().writers -= 1;
    }
}

struct ExecGuard {
    node: Arc<PersistentNode>,
    _storage: Arc<EasyFsStorage>,
}

impl Drop for ExecGuard {
    fn drop(&mut self) {
        self.node.life.lock().executables -= 1;
    }
}

fn inode_kind(inode: &DiskInode) -> FileType {
    if inode.is_dir() {
        FileType::Directory
    } else {
        FileType::Regular
    }
}

pub(super) fn open_executable(
    inode: &Arc<dyn Inode>,
) -> Option<SysResult<(u64, Box<dyn Send + Sync>)>> {
    let node = inode.as_any().downcast_ref::<PersistentNode>()?;
    (!node.boot).then(|| node.exec_lease())
}

fn mapping_inode(inode: &dyn Inode) -> Option<&PersistentNode> {
    let node = inode.as_any().downcast_ref::<PersistentNode>()?;
    (!node.boot && node.kind == FileType::Regular).then_some(node)
}

pub(super) fn supports_mapped_writes(inode: &dyn Inode) -> bool {
    mapping_inode(inode)
        .and_then(|node| node.fs.upgrade())
        .map_or(false, |storage| !storage.readonly())
}

impl PersistentNode {
    fn storage(&self) -> SysResult<Arc<EasyFsStorage>> {
        self.fs.upgrade().ok_or(Errno::ENODEV)
    }

    fn exec_lease(&self) -> SysResult<(u64, Box<dyn Send + Sync>)> {
        self.require_regular().map_err(|_| Errno::EACCES)?;
        let storage = self.storage()?;
        let node = self.self_weak.upgrade().ok_or(Errno::ENOENT)?;
        let mut life = node.life.lock();
        if life.writers != 0 {
            return Err(Errno::ETXTBSY);
        }
        life.executables += 1;
        drop(life);
        let dev = storage.dev();
        Ok((dev, Box::new(ExecGuard { node, _storage: storage })))
    }

    fn linked(&self) -> bool {
        self.life.lock().linked
    }

    fn identity(&self) -> (u64, u64) {
        (DEVICE_BASE + self.fs_id as u64, self.ino())
    }

    fn require_directory(&self) -> SysResult<()> {
        if self.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        if !self.linked() {
            return Err(Errno::ENOENT);
        }
        Ok(())
    }

    fn require_regular(&self) -> SysResult<()> {
        if self.kind != FileType::Regular {
            return Err(Errno::EISDIR);
        }
        Ok(())
    }

    fn write_access(&self) -> SysResult<WriteAccess> {
        let node = self.self_weak.upgrade().ok_or(Errno::ENOENT)?;
        let mut life = self.life.lock();
        if life.executables != 0 {
            return Err(Errno::ETXTBSY);
        }
        life.writers += 1;
        Ok(WriteAccess(node))
    }
}

impl Inode for PersistentNode {
    fn ino(&self) -> u64 {
        u64::from(self.inode.id()) + 1
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        let (dev, ino) = self.identity();
        let dir = self.kind == FileType::Directory;
        let perm = if dir || self.boot { 0o755 } else { 0o644 };
        let mut meta = InodeMeta::new(ino, dev, self.kind, perm);
        meta.size = if dir { 4096 } else { self.inode.size() as u64 };
        meta.nlink = u32::from(self.linked());
        meta.blocks = (meta.size + 511) / 512;
        Ok(meta)
    }

    fn set_metadata(&self, patch: MetaPatch) -> SysResult<()> {
        self.storage()?.check_writable()?;
        if let Some(size) = patch.size {
            self.truncate(usize::try_from(size).map_err(|_| Errno::EFBIG)?)?;
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        let storage = self.storage()?;
        let mut nodes = storage.nodes.lock();
        self.require_directory()?;
        let child = self.inode.find(name).ok_or(Errno::ENOENT)?;
        Ok(storage.intern(&mut nodes, child))
    }

    fn is_live(&self) -> bool {
        self.linked()
    }

    fn create(&self, name: &str, spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        let directory = match spec.kind {
            FileType::Directory => true,
            FileType::Regular => false,
            _ => return Err(Errno::EOPNOTSUPP),
        };
        let storage = self.storage()?;
        storage.check_writable()?;
        let mut nodes = storage.nodes.lock();
        let inode = self.inode.try_create(name, directory).map_err(errno)?;
        storage.sync_boot_metadata();
        Ok(storage.intern(&mut nodes, inode))
    }

    fn symlink(&self, _name: &str, _target: &str) -> SysResult<Arc<dyn Inode>> {
        Err(Errno::EOPNOTSUPP)
    }

    fn link(&self, _name: &str, _target: &Arc<dyn Inode>) -> SysResult<()> {
        Err(Errno::EOPNOTSUPP)
    }

    fn unlink(&self, name: &str, is_dir: bool) -> SysResult<()> {
        let storage = self.storage()?;
        storage.check_writable()?;
        let mut nodes = storage.nodes.lock();
        let inode = self.inode.unlink(name, is_dir).map_err(errno)?;
        EasyFsStorage::detach(&mut nodes, inode);
        storage.sync_boot_metadata();
        Ok(())
    }

    fn rename(
        &self,
        old_name: &str,
        new_dir: &Arc<dyn Inode>,
        new_name: &str,
        flags: u32,
    ) -> SysResult<()> {
        if flags == hx_vfs_core::RENAME_EXCHANGE {
            return Err(Errno::EOPNOTSUPP);
        }
        if flags & !RENAME_NOREPLACE != 0 {
            return Err(Errno::EINVAL);
        }
        let storage = self.storage()?;
        storage.check_writable()?;
        let new_dir = new_dir
            .as_any()
            .downcast_ref::<Self>()
            .ok_or(Errno::EXDEV)?;
        let mut nodes = storage.nodes.lock();
        if let Some(replaced) = self
            .inode
            .rename(
                old_name,
                &new_dir.inode,
                new_name,
                flags & RENAME_NOREPLACE != 0,
            )
            .map_err(errno)?
        {
            EasyFsStorage::detach(&mut nodes, replaced);
        }
        storage.sync_boot_metadata();
        Ok(())
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        let storage = self.storage()?;
        let _nodes = storage.nodes.lock();
        self.require_directory()?;
        Ok(self
            .inode
            .ls()
            .into_iter()
            .filter_map(|name| {
                let inode = self.inode.find(&name)?;
                Some(DirEntry {
                    name,
                    ino: u64::from(inode.id()) + 1,
                    kind: inode_kind(&inode),
                })
            })
            .skip(offset)
            .collect())
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        self.cache
            .as_ref()
            .map(|cache| Arc::clone(cache) as Arc<dyn PageCacheView>)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        self.read_with_hint(offset, buf, CacheAccess::read())
    }

    fn read_with_hint(
        &self,
        offset: usize,
        buf: &mut [u8],
        access: CacheAccess,
    ) -> SysResult<usize> {
        self.require_regular()?;
        if self.boot {
            return Ok(self.inode.read_at(offset, buf));
        }
        Ok(self.read_cached_at(offset, buf, access))
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        self.require_regular()?;
        let storage = self.storage()?;
        storage.check_writable()?;
        let _write = self.write_access()?;
        if self.boot {
            return self.inode.try_write_at_sync(offset, buf).map_err(errno);
        }
        self.write_cached_at(offset, buf)
    }

    fn truncate(&self, size: usize) -> SysResult<()> {
        self.require_regular()?;
        let storage = self.storage()?;
        storage.check_writable()?;
        let _write = self.write_access()?;
        self.resize(size)?;
        storage.sync_boot_metadata();
        Ok(())
    }

    fn sync_data(&self) -> SysResult<()> {
        self.sync_range(0, usize::MAX)
    }

    fn sync_range(&self, offset: usize, length: usize) -> SysResult<()> {
        let storage = self.storage()?;
        if self.kind == FileType::Directory {
            return storage.sync();
        }
        storage.sync_node(self, offset, length)
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        if self.kind == FileType::Directory {
            return open_directory_dentry(self, dentry, flags);
        }
        let writable = flags.read_write()?.1;
        let storage = self.storage()?;
        if writable {
            storage.check_writable()?;
        }
        if self.boot {
            return open_regular(self, dentry, flags);
        }
        let guard = OpenGuard {
            _writer: if writable {
                Some(self.write_access()?)
            } else {
                None
            },
            _storage: storage,
        };
        open_regular_with_guard(self, dentry, flags, Box::new(guard))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for PersistentNode {
    fn drop(&mut self) {
        if !self.linked() {
            page_cache::discard_inode_pages(self.fs_id, self.inode.id(), 0);
            self.inode.reap();
        }
    }
}
