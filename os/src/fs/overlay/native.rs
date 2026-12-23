use super::{
    ext4, now_ts, MemFs, OverlayData, OverlayDirectory, OverlayEntry, Symlink, EXT4_MAGIC,
    F_SEAL_ALL, F_SEAL_FUTURE_WRITE, F_SEAL_SEAL, F_SEAL_WRITE, MSDOS_MAGIC, TMPFS_MAGIC,
};
use crate::config::PAGE_SIZE;
use crate::fs::executable::Executable;
use crate::fs::pipe::open_named_fifo;
use crate::fs::{default_statfs, open_directory_dentry, open_regular};
use crate::mm::FrameTracker;
use alloc::{
    collections::BTreeMap,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{any::Any, sync::atomic::{AtomicU32, Ordering}};
use hx_abi::{Errno, OpenFlags, StatFs, SysResult, Timespec};
use hx_driver_core::BlockDevice;
use hx_sync::SleepMutex;
use hx_vfs_core::{
    CacheAccess, CreateSpec, Dentry, DirEntry, FileSystem, FileSystemType, FileType, Inode,
    InodeMeta, MetaPatch, MountFlags, OpenFile, PageCacheView, RENAME_EXCHANGE, RENAME_NOREPLACE,
};

impl FileSystem for MemFs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }

    fn fs_type(&self) -> &'static str {
        self.fs_type
    }

    fn magic(&self) -> u64 {
        self.magic
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        self.root_dentry.clone()
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(self.magic))
    }

    fn unmount(&self) -> SysResult<()> {
        MemFs::unmount(self);
        Ok(())
    }

    fn is_read_only(&self) -> bool {
        self.flags.contains(MountFlags::RDONLY)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(in crate::fs) struct MemFsType {
    name: &'static str,
    aliases: &'static [&'static str],
    magic: u64,
}

impl MemFsType {
    pub(in crate::fs) const fn tmpfs() -> Self {
        Self {
            name: "tmpfs",
            aliases: &["ramfs"],
            magic: TMPFS_MAGIC,
        }
    }

    pub(in crate::fs) const fn vfat() -> Self {
        Self {
            name: "vfat",
            aliases: &["msdos"],
            magic: MSDOS_MAGIC,
        }
    }

    pub(in crate::fs) const fn ext4() -> Self {
        Self {
            name: "ext4",
            aliases: &["ext2"],
            magic: EXT4_MAGIC,
        }
    }
}

impl FileSystemType for MemFsType {
    fn name(&self) -> &'static str {
        self.name
    }

    fn aliases(&self) -> &'static [&'static str] {
        self.aliases
    }

    fn requires_block_device(&self) -> bool {
        self.magic != TMPFS_MAGIC
    }

    fn mount(
        &self,
        _source: &str,
        dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        if self.magic == EXT4_MAGIC {
            if let Some(device) = dev {
                return Ok(ext4::Ext4Fs::mount_device(device)?);
            }
        }
        Ok(MemFs::new_memory(self.magic, flags)?)
    }
}

pub(in crate::fs) struct OverlayFsType;

impl FileSystemType for OverlayFsType {
    fn name(&self) -> &'static str {
        "overlay"
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(MemFs::new_root_overlay(super::next_device(), flags))
    }
}

type DiskInode = ext4::Inode;

/// An ext4 regular inode keeps the same identity across copy-up and through
/// both lower and upper hard links.
struct LowerFile {
    state: SleepMutex<LowerFileState>,
}

struct LowerFileState {
    remaining: u32,
    copy: Option<OverlayData>,
}

enum LowerFileRecord {
    Cached(Weak<LowerFile>),
    Modified(Arc<LowerFile>),
}

impl LowerFileRecord {
    fn get(&self) -> Option<Arc<LowerFile>> {
        match self {
            Self::Cached(weak) => weak.upgrade(),
            Self::Modified(file) => Some(file.clone()),
        }
    }
}

pub(super) struct LowerRoot {
    disk: Arc<ext4::Ext4Fs>,
    pub(super) root: DiskInode,
    files: SleepMutex<BTreeMap<u32, LowerFileRecord>>,
}

impl LowerRoot {
    pub(super) fn new(disk: &Arc<ext4::Ext4Fs>) -> Option<Self> {
        Some(Self {
            root: disk.inode(2).filter(DiskInode::is_dir)?,
            disk: disk.clone(),
            files: SleepMutex::new_leveled(BTreeMap::new(), 1, "Overlay lower file index"),
        })
    }

    fn regular(&self, raw: &DiskInode) -> Arc<LowerFile> {
        let mut files = self.files.lock();
        if let Some(file) = files.get(&raw.ino).and_then(LowerFileRecord::get) {
            return file;
        }
        let file = Arc::new(LowerFile {
            state: SleepMutex::new(LowerFileState {
                remaining: u32::from(raw.link_count),
                copy: None,
            }),
        });
        files.insert(raw.ino, LowerFileRecord::Cached(Arc::downgrade(&file)));
        file
    }

    fn copy_regular(&self, raw: &DiskInode, file: &Arc<LowerFile>) -> SysResult<OverlayData> {
        let mut state = file.state.lock();
        if let Some(data) = &state.copy {
            return Ok(data.clone());
        }
        let disk_file = ext4::Ext4Source::new(&self.disk, raw.clone());
        let data = super::new_file_with_dev(
            self.disk.fs_id() as u64,
            Some(disk_file),
            false,
            raw.mode & 0o7777,
            None,
            None,
        )?;
        {
            let mut contents = data.lock();
            contents.ino = raw.ino;
            contents.nlink = state.remaining;
        }
        state.copy = Some(data.clone());
        if state.remaining != 0 {
            self.files
                .lock()
                .insert(raw.ino, LowerFileRecord::Modified(file.clone()));
        }
        Ok(data)
    }

    fn remove_regular_name(&self, raw: &DiskInode, file: &Arc<LowerFile>, moving: bool) {
        let mut state = file.state.lock();
        state.remaining = state.remaining.saturating_sub(1);
        if !moving {
            if let Some(data) = &state.copy {
                super::detach(Some(OverlayEntry::File(data.clone())));
            }
        }
        let mut files = self.files.lock();
        if state.remaining == 0 {
            files.remove(&raw.ino);
        } else {
            files.insert(raw.ino, LowerFileRecord::Modified(file.clone()));
        }
    }
}

#[derive(Clone)]
enum Backing {
    Root(Arc<OverlayDirectory>),
    Upper(OverlayEntry),
    Lower {
        disk: Arc<ext4::Ext4Fs>,
        raw: DiskInode,
        path: String,
        file: Option<Arc<LowerFile>>,
        link: Option<Arc<Symlink>>,
    },
}

pub(in crate::fs) struct OverlayInode {
    fs: Weak<MemFs>,
    backing: Backing,
    pinned: Option<Arc<ext4::Ext4Inode>>,
    ino: u64,
}

impl OverlayInode {
    pub(super) fn root(fs: Weak<MemFs>, dir: Arc<OverlayDirectory>) -> Arc<Self> {
        Arc::new(Self {
            fs,
            ino: u64::from(dir.ino),
            backing: Backing::Root(dir),
            pinned: None,
        })
    }

    pub(super) fn anonymous(data: OverlayData) -> Arc<Self> {
        let ino = u64::from(data.lock().ino);
        Arc::new(Self {
            fs: Weak::new(),
            backing: Backing::Upper(OverlayEntry::File(data)),
            pinned: None,
            ino,
        })
    }

    fn pin_lower(&self, source: Arc<ext4::Ext4Inode>) -> Arc<Self> {
        Arc::new(Self {
            fs: self.fs.clone(),
            backing: self.backing.clone(),
            pinned: Some(source),
            ino: self.ino,
        })
    }

    fn upper(&self, entry: OverlayEntry) -> Arc<Self> {
        let meta = entry_meta(&entry).expect("whiteouts are not inodes");
        let ino = match self.fs.upgrade() {
            Some(fs) if fs.lower.is_some() && meta.dev == fs.dev => meta.ino | (1u64 << 32),
            _ => meta.ino,
        };
        Arc::new(Self {
            fs: self.fs.clone(),
            ino,
            backing: Backing::Upper(entry),
            pinned: None,
        })
    }

    fn from_lower(&self, lower: &LowerRoot, raw: DiskInode, path: String) -> SysResult<Arc<Self>> {
        let file = raw.is_file().then(|| lower.regular(&raw));
        let link = raw
            .is_symlink()
            .then(|| Symlink::lower(&lower.disk, &raw))
            .transpose()?;
        Ok(Arc::new(Self {
            fs: self.fs.clone(),
            ino: u64::from(raw.ino),
            backing: Backing::Lower {
                disk: lower.disk.clone(),
                raw,
                path,
                file,
                link,
            },
            pinned: None,
        }))
    }

    fn fs(&self) -> SysResult<Arc<MemFs>> {
        self.fs.upgrade().ok_or(Errno::ENOENT)
    }

    fn directory<'a>(&'a self, fs: &'a MemFs) -> SysResult<(String, Option<&'a DiskInode>)> {
        if !fs.mounted.load(Ordering::Relaxed) {
            return Err(Errno::ENOENT);
        }
        match &self.backing {
            Backing::Root(dir) if dir.is_live() => {
                Ok((String::new(), fs.lower.as_ref().map(|lower| &lower.root)))
            }
            Backing::Upper(OverlayEntry::Directory(dir)) if dir.is_live() => {
                Ok((dir.path.lock().clone(), None))
            }
            Backing::Root(_) | Backing::Upper(OverlayEntry::Directory(_)) => Err(Errno::ENOENT),
            Backing::Lower { raw, path, .. } if raw.is_dir() => Ok((path.clone(), Some(raw))),
            _ => Err(Errno::ENOTDIR),
        }
    }

    fn get_child(
        &self,
        fs: &MemFs,
        name: &str,
    ) -> SysResult<(String, Option<OverlayEntry>, Option<DiskInode>)> {
        let (base, dir) = self.directory(fs)?;
        let path = child_path(&base, name);
        let upper = fs.get(&path);
        let lower = fs
            .lower
            .as_ref()
            .zip(dir)
            .and_then(|(lower, dir)| lower.disk.lookup_child(dir, name));
        Ok((path, upper, lower))
    }

    fn resolve_child(
        &self,
        fs: &MemFs,
        path: String,
        upper: Option<OverlayEntry>,
        lower: Option<DiskInode>,
    ) -> SysResult<Arc<Self>> {
        match (upper, lower) {
            (Some(OverlayEntry::Whiteout), _) | (None, None) => Err(Errno::ENOENT),
            (Some(entry), _) => Ok(self.upper(entry)),
            (None, Some(raw)) => self.from_lower(fs.lower.as_ref().ok_or(Errno::EIO)?, raw, path),
        }
    }

    fn vacant_child(&self, fs: &MemFs, name: &str) -> SysResult<String> {
        let (path, upper, lower) = self.get_child(fs, name)?;
        match (upper, lower) {
            (Some(OverlayEntry::Whiteout), _) | (None, None) => Ok(path),
            _ => Err(Errno::EEXIST),
        }
    }

    fn copied_file(&self) -> Option<OverlayData> {
        match &self.backing {
            Backing::Upper(OverlayEntry::File(data)) => Some(data.clone()),
            Backing::Lower {
                file: Some(file), ..
            } => file.state.lock().copy.clone(),
            _ => None,
        }
    }

    fn write_file(&self) -> SysResult<OverlayData> {
        if let Ok(fs) = self.fs() {
            fs.check_writable()?;
        }
        if let Some(data) = self.copied_file() {
            return Ok(data);
        }
        if let Backing::Lower {
            raw,
            file: Some(file),
            ..
        } = &self.backing
        {
            let fs = self.fs()?;
            return fs
                .lower
                .as_ref()
                .ok_or(Errno::EROFS)?
                .copy_regular(raw, file);
        }
        if self.metadata()?.kind == FileType::Directory {
            Err(Errno::EISDIR)
        } else {
            Err(Errno::EINVAL)
        }
    }

    fn lower_name_removed(&self, fs: &MemFs, moving: bool) {
        if let Backing::Lower {
            raw, file, link, ..
        } = &self.backing
        {
            if let (Some(lower), Some(file)) = (&fs.lower, file) {
                lower.remove_regular_name(raw, file, moving);
            } else if !moving {
                if let Some(link) = link {
                    link.detach();
                }
            }
        }
    }

    fn entries(&self, fs: &MemFs) -> SysResult<Vec<DirEntry>> {
        let (base, lower_dir) = self.directory(fs)?;
        let mut entries = match fs.lower.as_ref().zip(lower_dir) {
            Some((lower, dir)) => lower.disk.list_dir(dir),
            None => Vec::new(),
        };
        let mut children = fs.children(&base);
        let mut result: Vec<_> = entries
            .drain(..)
            .filter_map(|entry| match children.remove(&entry.0) {
                Some(OverlayEntry::Whiteout) => None,
                Some(upper) => Some(self.dir_entry(entry.0, upper)),
                None => Some(ext4::directory_entry(entry)),
            })
            .collect();
        result.extend(
            children
                .into_iter()
                .filter_map(|(name, entry)| match entry {
                    OverlayEntry::Whiteout => None,
                    entry => Some(self.dir_entry(name, entry)),
                }),
        );
        Ok(result)
    }

    fn dir_entry(&self, name: String, entry: OverlayEntry) -> DirEntry {
        let inode = self.upper(entry);
        let meta = inode
            .metadata()
            .expect("directory entry refers to a live inode");
        DirEntry {
            name,
            ino: meta.ino,
            kind: meta.kind,
        }
    }

    fn link_entry(&self) -> SysResult<(OverlayEntry, Option<super::SymlinkCharge>)> {
        match &self.backing {
            Backing::Upper(entry) => Ok((entry.clone(), None)),
            Backing::Lower { file: Some(_), .. } => {
                Ok((OverlayEntry::File(self.write_file()?), None))
            }
            Backing::Lower {
                link: Some(link), ..
            } => Ok((OverlayEntry::Symlink(link.clone()), link.reserve_copy_up()?)),
            _ => Err(Errno::EPERM),
        }
    }

    pub(in crate::fs) fn open_executable(&self) -> SysResult<Executable> {
        if let Some(pinned) = &self.pinned {
            return Ok(Executable::from_inode(Arc::clone(pinned) as Arc<dyn Inode>, None, None));
        }
        if let Some(data) = self.copied_file() {
            return data.lock().snapshot().map(Executable::Overlay);
        }
        match &self.backing {
            Backing::Lower {
                disk,
                raw,
                file: Some(_),
                ..
            } => Ok(Executable::from_inode(disk.open_inode(raw.clone()), None, None)),
            _ if self.metadata()?.kind == FileType::Symlink => Err(Errno::ELOOP),
            _ => Err(Errno::EACCES),
        }
    }
}

impl MemFs {
    fn check_writable(&self) -> SysResult<()> {
        if self.is_read_only() {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }
}

fn child_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        String::from(name)
    } else {
        alloc::format!("{dir}/{name}")
    }
}

fn abi_time((sec, nsec): (i64, i64)) -> Timespec {
    Timespec::new(sec, nsec)
}

fn time_tuple(time: Timespec) -> (i64, i64) {
    (time.tv_sec, time.tv_nsec)
}

fn directory_meta(dir: &OverlayDirectory) -> InodeMeta {
    let mut meta = InodeMeta::new(dir.ino.into(), dir.dev, FileType::Directory, dir.mode());
    (meta.uid, meta.gid) = dir.owner();
    let (atime, mtime, ctime) = dir.timestamps();
    (meta.atime, meta.mtime, meta.ctime) = (abi_time(atime), abi_time(mtime), abi_time(ctime));
    meta
}

fn file_meta(data: &OverlayData) -> InodeMeta {
    let data = data.lock();
    let mut meta = InodeMeta::new(data.ino.into(), data.dev, FileType::Regular, data.mode);
    meta.uid = data.uid;
    meta.gid = data.gid;
    meta.nlink = data.nlink;
    meta.size = data.len() as u64;
    meta.blocks = meta.size / 512 + u64::from(meta.size % 512 != 0);
    (meta.atime, meta.mtime, meta.ctime) = (
        abi_time(data.atime),
        abi_time(data.mtime),
        abi_time(data.ctime),
    );
    meta
}

fn fifo_meta(node: &super::FifoNode) -> InodeMeta {
    let mode = node.mode.load(Ordering::Relaxed);
    let mut meta = InodeMeta::new(node.ino.into(), node.dev, FileType::Fifo, mode);
    meta.uid = node.uid.load(Ordering::Relaxed);
    meta.gid = node.gid.load(Ordering::Relaxed);
    meta.nlink = node.nlink.load(Ordering::Relaxed);
    let (atime, mtime, ctime) = *node.times.lock();
    (meta.atime, meta.mtime, meta.ctime) = (abi_time(atime), abi_time(mtime), abi_time(ctime));
    meta
}

fn special_meta(node: &super::SpecialNode) -> InodeMeta {
    let mode = node.mode.load(Ordering::Relaxed);
    let kind = FileType::from_mode(mode).unwrap_or(FileType::Regular);
    let mut meta = InodeMeta::new(node.ino.into(), node.dev, kind, mode);
    meta.uid = node.uid.load(Ordering::Relaxed);
    meta.gid = node.gid.load(Ordering::Relaxed);
    meta.nlink = node.nlink.load(Ordering::Relaxed);
    meta.rdev = node.rdev;
    let (atime, mtime, ctime) = *node.times.lock();
    (meta.atime, meta.mtime, meta.ctime) = (abi_time(atime), abi_time(mtime), abi_time(ctime));
    meta
}

fn entry_meta(entry: &OverlayEntry) -> SysResult<InodeMeta> {
    match entry {
        OverlayEntry::File(data) => Ok(file_meta(data)),
        OverlayEntry::Directory(dir) => Ok(directory_meta(dir)),
        OverlayEntry::Symlink(link) => Ok(link.metadata()),
        OverlayEntry::Fifo(fifo) => Ok(fifo_meta(fifo)),
        OverlayEntry::Special(node) => Ok(special_meta(node)),
        OverlayEntry::Whiteout => Err(Errno::ENOENT),
    }
}

fn update_times(
    times: &super::IrqSpinLock<((i64, i64), (i64, i64), (i64, i64))>,
    patch: &MetaPatch,
) {
    let mut times = times.lock();
    if let Some(atime) = patch.atime {
        times.0 = time_tuple(atime);
    }
    if let Some(mtime) = patch.mtime {
        times.1 = time_tuple(mtime);
    }
    times.2 = now_ts();
}

fn update_node_meta(
    mode: &super::AtomicU16,
    uid: &super::AtomicU32,
    gid: &super::AtomicU32,
    times: &super::IrqSpinLock<((i64, i64), (i64, i64), (i64, i64))>,
    patch: &MetaPatch,
) {
    if let Some(perm) = patch.mode {
        let old = mode.load(Ordering::Relaxed);
        mode.store((old & !0o7777) | (perm & 0o7777), Ordering::Relaxed);
    }
    if let Some(owner) = patch.uid {
        uid.store(owner, Ordering::Relaxed);
    }
    if let Some(group) = patch.gid {
        gid.store(group, Ordering::Relaxed);
    }
    update_times(times, patch);
}

impl Inode for OverlayInode {
    fn ino(&self) -> u64 {
        self.ino
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        let mut meta = match &self.backing {
            Backing::Root(dir) => directory_meta(dir),
            Backing::Upper(entry) => entry_meta(entry)?,
            Backing::Lower {
                link: Some(link), ..
            } => link.metadata(),
            Backing::Lower {
                disk, raw, file, ..
            } => {
                let mut meta = raw.metadata(disk.fs_id() as u64);
                if let Some(file) = file {
                    let state = file.state.lock();
                    if let Some(copy) = &state.copy {
                        meta = file_meta(copy);
                    } else {
                        meta.nlink = state.remaining;
                    }
                }
                meta
            }
        };
        meta.ino = self.ino;
        Ok(meta)
    }

    /// Cheap kind test: avoids building a full `InodeMeta` (and the per-entry
    /// time/uid/gid reads in `entry_meta`) for a kind-only caller.
    fn kind(&self) -> SysResult<FileType> {
        let kind = match &self.backing {
            Backing::Root(dir) => {
                if dir.is_live() {
                    FileType::Directory
                } else {
                    return Err(Errno::ENOENT);
                }
            }
            Backing::Upper(entry) => match entry {
                OverlayEntry::File(_) => FileType::Regular,
                OverlayEntry::Directory(dir) => {
                    if dir.is_live() {
                        FileType::Directory
                    } else {
                        return Err(Errno::ENOENT);
                    }
                }
                OverlayEntry::Symlink(_) => FileType::Symlink,
                OverlayEntry::Fifo(_) => FileType::Fifo,
                OverlayEntry::Special(node) => {
                    FileType::from_mode(node.mode.load(Ordering::Relaxed))
                        .unwrap_or(FileType::Regular)
                }
                OverlayEntry::Whiteout => return Err(Errno::ENOENT),
            },
            Backing::Lower {
                link: Some(_), ..
            } => FileType::Symlink,
            Backing::Lower { raw, .. } => {
                FileType::from_mode(raw.mode).unwrap_or(FileType::Regular)
            }
        };
        Ok(kind)
    }

    fn set_metadata(&self, patch: MetaPatch) -> SysResult<()> {
        if let Ok(fs) = self.fs() {
            fs.check_writable()?;
        }
        if let Some(len) = patch.size {
            self.truncate(usize::try_from(len).map_err(|_| Errno::EFBIG)?)?;
        }
        if self.metadata()?.kind == FileType::Regular {
            let data = self.write_file()?;
            let mut data = data.lock();
            data.mode = patch.updated_mode(data.mode, FileType::Regular);
            if let Some(uid) = patch.uid {
                data.uid = uid;
            }
            if let Some(gid) = patch.gid {
                data.gid = gid;
            }
            if let Some(atime) = patch.atime {
                data.atime = time_tuple(atime);
            }
            if let Some(mtime) = patch.mtime {
                data.mtime = time_tuple(mtime);
            }
            data.ctime = now_ts();
            return Ok(());
        }
        match &self.backing {
            Backing::Root(dir) | Backing::Upper(OverlayEntry::Directory(dir)) => {
                update_node_meta(&dir.mode, &dir.uid, &dir.gid, &dir.times, &patch);
            }
            Backing::Upper(OverlayEntry::Fifo(fifo)) => {
                update_node_meta(&fifo.mode, &fifo.uid, &fifo.gid, &fifo.times, &patch);
            }
            Backing::Upper(OverlayEntry::Special(node)) => {
                update_node_meta(&node.mode, &node.uid, &node.gid, &node.times, &patch);
            }
            Backing::Upper(OverlayEntry::Symlink(link))
            | Backing::Lower {
                link: Some(link), ..
            } => {
                if patch.mode.is_some() {
                    return Err(Errno::EOPNOTSUPP);
                }
                link.set_owner_ids(patch.uid, patch.gid);
            }
            Backing::Lower { .. } => {}
            Backing::Upper(_) => return Err(Errno::ENOENT),
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        let fs = self.fs()?;
        let _guard = fs.transactions.lock();
        let (path, upper, lower) = self.get_child(&fs, name)?;
        Ok(self.resolve_child(&fs, path, upper, lower)?)
    }

    fn is_live(&self) -> bool {
        match &self.backing {
            Backing::Root(dir) | Backing::Upper(OverlayEntry::Directory(dir)) => dir.is_live(),
            _ => true,
        }
    }

    fn create(&self, name: &str, spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        let fs = self.fs()?;
        fs.check_writable()?;
        let _guard = fs.transactions.lock();
        let path = self.vacant_child(&fs, name)?;
        Ok(self.upper(fs.create_entry(&path, spec)?))
    }

    fn create_tmpfile(&self, spec: CreateSpec) -> SysResult<Arc<dyn Inode>> {
        let fs = self.fs()?;
        fs.check_writable()?;
        self.directory(&fs)?;
        if spec.kind != FileType::Regular {
            return Err(Errno::EINVAL);
        }
        let data = super::new_file_with_dev(
            fs.dev,
            None,
            false,
            spec.mode & 0o7777,
            Some((spec.uid, spec.gid)),
            None,
        )?;
        Ok(self.upper(OverlayEntry::File(data)))
    }

    fn symlink(&self, name: &str, target: &str) -> SysResult<Arc<dyn Inode>> {
        self.symlink_bytes(name, target.as_bytes())
    }

    fn symlink_bytes(&self, name: &str, target: &[u8]) -> SysResult<Arc<dyn Inode>> {
        if target.is_empty() {
            return Err(Errno::ENOENT);
        }
        let fs = self.fs()?;
        fs.check_writable()?;
        let _guard = fs.transactions.lock();
        let path = self.vacant_child(&fs, name)?;
        let parent = self.metadata()?;
        let gid = (parent.mode & 0o2000 != 0).then_some(parent.gid);
        Ok(self.upper(fs.symlink(&path, target.to_vec(), gid)?))
    }

    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> SysResult<()> {
        let fs = self.fs()?;
        fs.check_writable()?;
        let target = target.as_any().downcast_ref::<Self>().ok_or(Errno::EXDEV)?;
        if !Weak::ptr_eq(&self.fs, &target.fs) {
            return Err(Errno::EXDEV);
        }
        if target.metadata()?.kind == FileType::Directory {
            return Err(Errno::EPERM);
        }
        let _guard = fs.transactions.lock();
        let path = self.vacant_child(&fs, name)?;
        let (entry, charge) = target.link_entry()?;
        fs.link_entry(&path, entry.clone())?;
        if let (OverlayEntry::Symlink(link), Some(charge)) = (entry, charge) {
            link.commit_copy_up(charge);
        }
        Ok(())
    }

    fn unlink(&self, name: &str, is_dir: bool) -> SysResult<()> {
        let fs = self.fs()?;
        fs.check_writable()?;
        let _guard = fs.transactions.lock();
        let (path, upper, lower) = self.get_child(&fs, name)?;
        let hide_lower = lower.is_some();
        let child = self.resolve_child(&fs, path.clone(), upper, lower)?;
        let directory = child.metadata()?.kind == FileType::Directory;
        match (directory, is_dir) {
            (true, false) => return Err(Errno::EISDIR),
            (false, true) => return Err(Errno::ENOTDIR),
            (true, true)
                if child
                    .entries(&fs)?
                    .iter()
                    .any(|entry| entry.name != "." && entry.name != "..") =>
            {
                return Err(Errno::ENOTEMPTY);
            }
            _ => {}
        }
        fs.unlink(&path, hide_lower, is_dir)?;
        child.lower_name_removed(&fs, false);
        Ok(())
    }

    fn rename(
        &self,
        old_name: &str,
        new_dir: &Arc<dyn Inode>,
        new_name: &str,
        flags: u32,
    ) -> SysResult<()> {
        let fs = self.fs()?;
        fs.check_writable()?;
        if !matches!(flags, 0 | RENAME_NOREPLACE | RENAME_EXCHANGE) {
            return Err(Errno::EINVAL);
        }
        let new_dir = new_dir
            .as_any()
            .downcast_ref::<Self>()
            .ok_or(Errno::EXDEV)?;
        if !Weak::ptr_eq(&self.fs, &new_dir.fs) {
            return Err(Errno::EXDEV);
        }
        let _guard = fs.transactions.lock();
        let (old_path, old_upper, old_lower) = self.get_child(&fs, old_name)?;
        let hide_lower = old_lower.is_some();
        let source = self.resolve_child(&fs, old_path.clone(), old_upper, old_lower)?;
        let source_dir = source.metadata()?.kind == FileType::Directory;
        let (new_path, new_upper, new_lower) = new_dir.get_child(&fs, new_name)?;
        if source_dir
            && new_path
                .strip_prefix(&old_path)
                .map_or(false, |suffix| suffix.starts_with('/'))
        {
            return Err(Errno::EINVAL);
        }
        let target = match new_dir.resolve_child(&fs, new_path.clone(), new_upper, new_lower) {
            Ok(target) => Some(target),
            Err(Errno::ENOENT) => None,
            Err(error) => return Err(error),
        };
        if flags == RENAME_EXCHANGE {
            let target = target.ok_or(Errno::ENOENT)?;
            if source.ino() == target.ino() {
                return Ok(());
            }
            let target_dir = target.metadata()?.kind == FileType::Directory;
            if target_dir && old_path.strip_prefix(&new_path).map_or(false, |rest| rest.starts_with('/')) {
                return Err(Errno::EINVAL);
            }
            if source_dir && matches!(source.backing, Backing::Lower { .. })
                || target_dir && matches!(target.backing, Backing::Lower { .. })
            {
                return Err(Errno::EXDEV);
            }
            let (source_entry, source_charge) = source.link_entry()?;
            let (target_entry, target_charge) = target.link_entry()?;
            fs.exchange(&old_path, &new_path, source_entry.clone(), target_entry.clone())?;
            for (entry, charge) in [(source_entry, source_charge), (target_entry, target_charge)] {
                if let (OverlayEntry::Symlink(link), Some(charge)) = (entry, charge) {
                    link.commit_copy_up(charge);
                }
            }
            source.lower_name_removed(&fs, true);
            target.lower_name_removed(&fs, true);
            return Ok(());
        }
        if let Some(target) = &target {
            if flags & RENAME_NOREPLACE != 0 {
                return Err(Errno::EEXIST);
            }
            if source.ino() == target.ino() {
                return Ok(());
            }
            match (source_dir, target.metadata()?.kind == FileType::Directory) {
                (false, true) => return Err(Errno::EISDIR),
                (true, false) => return Err(Errno::ENOTDIR),
                (true, true)
                    if target
                        .entries(&fs)?
                        .iter()
                        .any(|entry| entry.name != "." && entry.name != "..") =>
                {
                    return Err(Errno::ENOTEMPTY);
                }
                _ => {}
            }
        }
        if source_dir && matches!(source.backing, Backing::Lower { .. }) {
            return Err(Errno::EXDEV);
        }
        let (entry, charge) = source.link_entry().map_err(|err| {
            if err == Errno::EPERM {
                Errno::EROFS
            } else {
                err
            }
        })?;
        fs.rename(&old_path, &new_path, entry.clone(), hide_lower)?;
        if let (OverlayEntry::Symlink(link), Some(charge)) = (entry, charge) {
            link.commit_copy_up(charge);
        }
        source.lower_name_removed(&fs, true);
        if let Some(target) = target {
            target.lower_name_removed(&fs, false);
        }
        Ok(())
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        let fs = self.fs()?;
        let _guard = fs.transactions.lock();
        Ok(self.entries(&fs)?.into_iter().skip(offset).collect())
    }

    fn readlink(&self) -> SysResult<String> {
        String::from_utf8(self.readlink_bytes()?).map_err(|_| Errno::EILSEQ)
    }

    fn readlink_bytes(&self) -> SysResult<Vec<u8>> {
        match &self.backing {
            Backing::Upper(OverlayEntry::Symlink(link))
            | Backing::Lower {
                link: Some(link), ..
            } => Ok(link.target().to_vec()),
            _ => Err(Errno::EINVAL),
        }
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        if let Some(pinned) = &self.pinned {
            return pinned.page_cache();
        }
        // Once copied up, mappings must use the upper's writable pages.
        if self.copied_file().is_some() {
            return None;
        }
        let Backing::Lower { disk, raw, file: Some(_), .. } = &self.backing else {
            return None;
        };
        disk.open_inode(raw.clone()).page_cache()
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        if let Some(pinned) = &self.pinned {
            return pinned.read_at(offset, buf);
        }
        if let Some(data) = self.copied_file() {
            return Ok(super::read_data(&data, offset, buf));
        }
        match &self.backing {
            Backing::Lower { disk, raw, file: Some(_), .. } => {
                Ok(disk.read_cached_at(raw, offset as u64, buf, CacheAccess::read()))
            }
            _ if self.metadata()?.kind == FileType::Directory => Err(Errno::EISDIR),
            _ => Err(Errno::EINVAL),
        }
    }

    fn read_with_hint(&self, offset: usize, buf: &mut [u8], hint: CacheAccess) -> SysResult<usize> {
        if let Some(pinned) = &self.pinned {
            return pinned.read_with_hint(offset, buf, hint);
        }
        self.read_at(offset, buf)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        let data = self.write_file()?;
        super::write_data(&data, offset, buf)
    }

    fn truncate(&self, new_size: usize) -> SysResult<()> {
        let data = self.write_file()?;
        let dev = data.lock().dev;
        super::truncate_data(&data, new_size, (dev, self.ino))
    }

    fn fallocate(&self, mode: u32, offset: usize, length: usize) -> SysResult<()> {
        const KEEP_SIZE: u32 = 1;
        const PUNCH_HOLE: u32 = 2;
        if mode & !(KEEP_SIZE | PUNCH_HOLE) != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        if length == 0 || (mode & PUNCH_HOLE != 0 && mode & KEEP_SIZE == 0) {
            return Err(Errno::EINVAL);
        }
        let end = offset
            .checked_add(length)
            .filter(|&end| end <= isize::MAX as usize)
            .ok_or(Errno::EFBIG)?;
        let data = self.write_file()?;
        if mode & PUNCH_HOLE != 0 {
            super::punch_hole(&data, offset, length)?;
        } else if mode & KEEP_SIZE == 0 && end > self.metadata()?.size as usize {
            self.truncate(end)?;
        }
        Ok(())
    }

    fn xattr_op(
        &self,
        name: &str,
        set_val: Option<(&[u8], usize)>,
        remove: bool,
    ) -> SysResult<Vec<u8>> {
        let mutate = set_val.is_some() || remove;
        if mutate {
            if let Ok(fs) = self.fs() {
                fs.check_writable()?;
            }
        }
        if mutate && self.metadata()?.kind == FileType::Regular {
            let data = self.write_file()?;
            return super::data_xattr(&data, name, set_val, remove);
        }
        if let Some(data) = self.copied_file() {
            return super::data_xattr(&data, name, set_val, remove);
        }
        let attrs = match &self.backing {
            Backing::Root(dir) | Backing::Upper(OverlayEntry::Directory(dir)) => &dir.xattrs,
            Backing::Upper(OverlayEntry::Fifo(fifo)) => &fifo.xattrs,
            Backing::Upper(OverlayEntry::Special(node)) => &node.xattrs,
            Backing::Upper(OverlayEntry::Symlink(link))
            | Backing::Lower {
                link: Some(link), ..
            } => {
                return link.xattr_op(name, set_val, remove);
            }
            _ => return ext4::read_only_xattr(name, set_val, remove),
        };
        super::apply_xattr_map(&mut attrs.lock(), name, set_val, remove)
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        let kind = self.metadata()?.kind;
        if kind == FileType::Directory {
            return open_directory_dentry(self, dentry, flags);
        }
        if flags.contains(OpenFlags::DIRECTORY)
            && !(dentry.is_none() && flags.contains(OpenFlags::TMPFILE))
        {
            return Err(Errno::ENOTDIR);
        }
        let (_, writable) = flags.read_write()?;
        let truncate = flags.contains(OpenFlags::TRUNC);
        if writable || truncate {
            if let Ok(fs) = self.fs() {
                fs.check_writable()?;
            }
        }
        match (kind, &self.backing) {
            (FileType::Regular, _) => {
                if writable {
                    self.write_file()?;
                } else if !truncate && self.copied_file().is_none() {
                    if let Backing::Lower { disk, raw, .. } = &self.backing {
                        let pinned = self.pin_lower(disk.open_inode(raw.clone()));
                        return open_regular(pinned, dentry, flags);
                    }
                }
                open_regular(self, dentry, flags)
            }
            (FileType::Symlink, _) => Err(Errno::ELOOP),
            (FileType::Socket, _) => Err(Errno::ENXIO),
            (_, Backing::Upper(OverlayEntry::Fifo(fifo))) => {
                open_named_fifo(fifo.clone(), self, dentry, flags)
            }
            (_, Backing::Upper(OverlayEntry::Special(_))) => {
                Ok(Arc::new(SpecialOpenFile::new(self, dentry, flags)))
            }
            (_, Backing::Lower { disk, raw, .. }) if !writable && !truncate => {
                disk.open_inode(raw.clone()).open(dentry, flags)
            }
            _ => Err(Errno::EROFS),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) fn mapping_page(
    inode: &dyn Inode,
    offset: usize,
    shared: bool,
) -> Option<SysResult<Arc<FrameTracker>>> {
    let inode = inode.as_any().downcast_ref::<OverlayInode>()?;
    if inode.pinned.is_some() {
        return None;
    }
    let data = inode.copied_file()?;
    if offset % PAGE_SIZE != 0 || offset >= data.lock().len() {
        return None;
    }
    Some(super::load_page(&data, offset, shared).ok_or(Errno::ENOMEM))
}

pub(crate) fn supports_mapped_writes(inode: &dyn Inode) -> bool {
    let Some(inode) = inode.as_any().downcast_ref::<OverlayInode>() else {
        return false;
    };
    if inode.pinned.is_some() {
        return false;
    }
    if let Ok(fs) = inode.fs() {
        if fs.is_read_only() {
            return false;
        }
    }
    inode.copied_file().map_or(false, |data| {
        data.lock().seals.map_or(true, |seals| seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) == 0)
    })
}

pub(crate) fn seals(inode: &dyn Inode) -> Option<u32> {
    let inode = inode.as_any().downcast_ref::<OverlayInode>()?;
    let data = inode.copied_file()?;
    let seals = data.lock().seals;
    seals
}

pub(crate) fn add_seals(inode: &dyn Inode, add: u32) -> SysResult<()> {
    if add & !F_SEAL_ALL != 0 {
        return Err(Errno::EINVAL);
    }
    let inode = inode.as_any().downcast_ref::<OverlayInode>().ok_or(Errno::EINVAL)?;
    let data = inode.copied_file().ok_or(Errno::EINVAL)?;
    let (current, identity) = {
        let contents = data.lock();
        let current = contents.seals.ok_or(Errno::EINVAL)?;
        if current & F_SEAL_SEAL != 0 {
            return Err(Errno::EPERM);
        }
        (current, (contents.dev, inode.ino))
    };
    // The VMA query calls inode metadata, so release the data lock before scanning.
    if add & F_SEAL_WRITE != 0 && current & F_SEAL_WRITE == 0
        && crate::task::has_shared_writable_mapping(identity)
    {
        return Err(Errno::EBUSY);
    }
    let mut contents = data.lock();
    let current = contents.seals.ok_or(Errno::EINVAL)?;
    if current & F_SEAL_SEAL != 0 {
        return Err(Errno::EPERM);
    }
    contents.seals = Some(current | add);
    Ok(())
}

struct SpecialOpenFile {
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: AtomicU32,
}

impl SpecialOpenFile {
    const MUTABLE: u32 = OpenFlags::APPEND.bits() | OpenFlags::NONBLOCK.bits() | OpenFlags::ASYNC.bits()
        | OpenFlags::DIRECT.bits() | OpenFlags::NOATIME.bits();

    fn new(inode: Arc<dyn Inode>, dentry: Option<Arc<Dentry>>, flags: OpenFlags) -> Self {
        Self {
            inode,
            dentry,
            flags: AtomicU32::new(flags.bits() & (OpenFlags::ACCMODE.bits() | Self::MUTABLE)),
        }
    }
}

impl OpenFile for SpecialOpenFile {
    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }

    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::from_bits_retain(self.flags.load(Ordering::Relaxed))
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        let _ = self.flags.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            Some((current & !Self::MUTABLE) | (flags.bits() & Self::MUTABLE))
        });
        Ok(())
    }

    fn read(&self, _: &mut [u8]) -> SysResult<usize> {
        if !self.flags().read_write()?.0 {
            return Err(Errno::EBADF);
        }
        Ok(0)
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        if !self.flags().read_write()?.1 {
            return Err(Errno::EBADF);
        }
        Ok(buf.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
