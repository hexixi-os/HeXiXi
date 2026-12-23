use hx_abi::Errno;
use hx_abi::{OpenFlags, SysResult};
use super::{ext4::Ext4Source, open_regular, pipe::PipeRingBuffer, symlink::Symlink};
use crate::config::PAGE_SIZE;
use crate::task::current_credentials;
use crate::mm::{
    copy_live_bytes, frame_alloc_charged, ram_end, zero_live_bytes, FrameTracker, PhysPageNumExt,
};
use crate::sync::{IrqSpinLock, SleepMutex};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use lazy_static::lazy_static;
use hx_vfs_core::{CreateSpec, Dentry, FileSystem, FileType, Inode, MountFlags, OpenFile};

use super::ext4;
use super::mount::{EXT4_MAGIC, MSDOS_MAGIC, TMPFS_MAGIC};

mod native;
pub(super) use native::{MemFsType, OverlayFsType, OverlayInode};
pub(crate) use native::{add_seals, mapping_page, seals, supports_mapped_writes};

pub(super) type OverlayData = Arc<IrqSpinLock<OverlayContents>>;
const MAX_DATA_PAGES: usize = 128 * 1024 * 1024 / PAGE_SIZE;
const MAX_ENTRIES: usize = 16_384;
const MAX_PATH_BYTES: usize = 2 * 1024 * 1024;

const F_SEAL_SEAL: u32 = 0x0001;
const F_SEAL_SHRINK: u32 = 0x0002;
const F_SEAL_GROW: u32 = 0x0004;
const F_SEAL_WRITE: u32 = 0x0008;
const F_SEAL_FUTURE_WRITE: u32 = 0x0010;
const F_SEAL_ALL: u32 = F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;

static OVERLAY_INODES: AtomicUsize = AtomicUsize::new(0);
static SYMLINK_BYTES: AtomicUsize = AtomicUsize::new(0);
static TOTAL_PATH_BYTES: AtomicUsize = AtomicUsize::new(0);
pub(super) const OVERLAY_DEVICE: u64 = 1 << 32;
static NEXT_DEVICE: AtomicU64 = AtomicU64::new(2);
static OVERLAY_PAGES: AtomicUsize = AtomicUsize::new(0);
static NEXT_INODE: AtomicUsize = AtomicUsize::new(2);

pub(super) fn now_ts() -> (i64, i64) {
    let ns = crate::timer::get_realtime_ns();
    ((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64)
}

pub(super) fn apply_xattr_map(
    map: &mut BTreeMap<String, Vec<u8>>,
    name: &str,
    set_val: Option<(&[u8], usize)>,
    remove: bool,
) -> SysResult<Vec<u8>> {
    if remove {
        return map.remove(name).map(|_| Vec::new()).ok_or(Errno::ENODATA); // ENODATA
    }
    if let Some((val, flags)) = set_val {
        if flags & !3 != 0 {
            return Err(Errno::EINVAL);
        }
        let exists = map.contains_key(name);
        if flags == 1 && exists {
            return Err(Errno::EEXIST); // XATTR_CREATE -> EEXIST
        }
        if flags == 2 && !exists {
            return Err(Errno::ENODATA); // XATTR_REPLACE -> ENODATA
        }
        if map.len() >= 64 && !exists {
            return Err(Errno::ENOSPC);
        }
        map.insert(String::from(name), Vec::from(val));
        return Ok(Vec::new());
    }
    if name.is_empty() {
        let mut list = Vec::new();
        for k in map.keys() {
            list.extend_from_slice(k.as_bytes());
            list.push(0);
        }
        return Ok(list);
    }
    map.get(name).cloned().ok_or(Errno::ENODATA) // ENODATA
}

fn data_page_limit() -> usize {
    let ram_pages = ram_end().saturating_sub(crate::arch::RAM_BASE) / PAGE_SIZE;
    MAX_DATA_PAGES.min(ram_pages / 4)
}

fn next_device() -> u64 {
    NEXT_DEVICE.fetch_add(1, Ordering::Relaxed) << 32
}

fn current_fsuid_fsgid() -> (u32, u32) {
    crate::task::current_task()
        .and_then(|t| t.process.upgrade())
        .map_or((0, 0), |p| {
            let inner = p.inner_exclusive_access();
            (current_credentials().fsuid, current_credentials().fsgid)
        })
}

pub(super) struct OverlayDirectory {
    mode: AtomicU16,
    uid: AtomicU32,
    gid: AtomicU32,
    dev: u64,
    mounted: Arc<AtomicBool>,
    detached: AtomicBool,
    pub(super) path: IrqSpinLock<String>,
    pub(super) ino: u32,
    times: IrqSpinLock<((i64, i64), (i64, i64), (i64, i64))>,
    pub(super) xattrs: IrqSpinLock<BTreeMap<String, Vec<u8>>>,
    _charge: Option<InodeCharge>,
}

impl OverlayDirectory {
    pub(super) fn mode(&self) -> u16 {
        self.mode.load(Ordering::Relaxed)
    }

    pub(super) fn owner(&self) -> (u32, u32) {
        (self.uid.load(Ordering::Relaxed), self.gid.load(Ordering::Relaxed))
    }

    pub(super) fn timestamps(&self) -> ((i64, i64), (i64, i64), (i64, i64)) {
        *self.times.lock()
    }

    pub(super) fn is_live(&self) -> bool {
        !self.detached.load(Ordering::Relaxed) && self.mounted.load(Ordering::Relaxed)
    }
}

pub(super) struct FifoNode {
    pub(super) mode: AtomicU16,
    pub(super) uid: AtomicU32,
    pub(super) gid: AtomicU32,
    pub(super) dev: u64,
    pub(super) ino: u32,
    pub(super) nlink: AtomicU32,
    pub(super) times: IrqSpinLock<((i64, i64), (i64, i64), (i64, i64))>,
    pub(super) xattrs: IrqSpinLock<BTreeMap<String, Vec<u8>>>,
    pub(super) buffer: Arc<IrqSpinLock<PipeRingBuffer>>,
    _charge: InodeCharge,
}

pub(super) struct SpecialNode {
    pub(super) mode: AtomicU16,
    pub(super) uid: AtomicU32,
    pub(super) gid: AtomicU32,
    pub(super) dev: u64,
    pub(super) ino: u32,
    pub(super) rdev: (u32, u32),
    pub(super) nlink: AtomicU32,
    pub(super) times: IrqSpinLock<((i64, i64), (i64, i64), (i64, i64))>,
    pub(super) xattrs: IrqSpinLock<BTreeMap<String, Vec<u8>>>,
    _charge: InodeCharge,
}

#[derive(Clone)]
pub(super) enum OverlayEntry {
    File(OverlayData),
    Directory(Arc<OverlayDirectory>),
    Symlink(Arc<Symlink>),
    Fifo(Arc<FifoNode>),
    Special(Arc<SpecialNode>),
    Whiteout,
}

fn next_inode() -> u32 {
    NEXT_INODE.fetch_add(1, Ordering::Relaxed) as u32
}

struct InodeCharge;

pub(super) struct SymlinkCharge {
    bytes: usize,
    _inode: InodeCharge,
}

impl SymlinkCharge {
    pub(super) fn new(bytes: usize) -> SysResult<Self> {
        let inode = InodeCharge::new()?;
        SYMLINK_BYTES
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes)
                    .filter(|&total| total <= MAX_PATH_BYTES)
            })
            .map_err(|_| Errno::ENOSPC)?;
        Ok(Self {
            bytes,
            _inode: inode,
        })
    }
}

impl Drop for SymlinkCharge {
    fn drop(&mut self) {
        SYMLINK_BYTES.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl InodeCharge {
    fn new() -> SysResult<Self> {
        OVERLAY_INODES
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_ENTRIES).then(|| count + 1)
            })
            .map_err(|_| Errno::ENOSPC)?;
        Ok(Self)
    }
}

impl Drop for InodeCharge {
    fn drop(&mut self) {
        OVERLAY_INODES.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Namespace {
    entries: BTreeMap<String, OverlayEntry>,
    path_bytes: usize,
}

impl Namespace {
    fn check_capacity(&self, count: usize, bytes: usize) -> SysResult<()> {
        let other_bytes = TOTAL_PATH_BYTES
            .load(Ordering::Relaxed)
            .saturating_sub(self.path_bytes);
        if count > MAX_ENTRIES || other_bytes.saturating_add(bytes) > MAX_PATH_BYTES {
            Err(Errno::ENOSPC)
        } else {
            Ok(())
        }
    }

    fn check_insert(&self, path: &str) -> SysResult<()> {
        let extra = usize::from(!self.entries.contains_key(path));
        self.check_capacity(
            self.entries.len() + extra,
            self.path_bytes + extra * path.len(),
        )
    }

    fn remove(&mut self, path: &str) -> Option<OverlayEntry> {
        let entry = self.entries.remove(path)?;
        self.path_bytes -= path.len();
        TOTAL_PATH_BYTES.fetch_sub(path.len(), Ordering::Relaxed);
        Some(entry)
    }

    fn insert(&mut self, path: String, entry: OverlayEntry) -> Option<OverlayEntry> {
        let bytes = path.len();
        let previous = self.entries.insert(path, entry);
        if previous.is_none() {
            self.path_bytes += bytes;
            TOTAL_PATH_BYTES.fetch_add(bytes, Ordering::Relaxed);
        }
        previous
    }

    fn clear(&mut self) -> Vec<OverlayEntry> {
        let bytes = core::mem::replace(&mut self.path_bytes, 0);
        if bytes != 0 {
            TOTAL_PATH_BYTES.fetch_sub(bytes, Ordering::Relaxed);
        }
        core::mem::take(&mut self.entries)
            .into_values()
            .collect()
    }
}

impl Drop for Namespace {
    fn drop(&mut self) {
        let bytes = core::mem::replace(&mut self.path_bytes, 0);
        if bytes != 0 {
            TOTAL_PATH_BYTES.fetch_sub(bytes, Ordering::Relaxed);
        }
    }
}

pub(crate) struct MemFs {
    dev: u64,
    magic: u64,
    fs_id: usize,
    fs_type: &'static str,
    flags: MountFlags,
    mounted: Arc<AtomicBool>,
    root_dentry: Arc<Dentry>,
    entries: SleepMutex<Namespace>,
    lower: Option<native::LowerRoot>,
    transactions: SleepMutex<()>,
}

impl MemFs {
    pub(super) fn overlay_root() -> Arc<Self> {
        Arc::clone(&OVERLAY)
    }

    fn new_root_overlay(dev: u64, flags: MountFlags) -> Arc<Self> {
        let lower = super::EXT4.as_ref().and_then(native::LowerRoot::new);
        Self::new_instance(dev, "ext4", EXT4_MAGIC, flags, lower, None)
    }

    fn new_memory(magic: u64, flags: MountFlags) -> SysResult<Arc<Self>> {
        let name = match magic {
            TMPFS_MAGIC => "tmpfs",
            MSDOS_MAGIC => "vfat",
            _ => "ext4",
        };
        Ok(Self::new_instance(next_device(), name, magic, flags, None, Some(InodeCharge::new()?)))
    }

    fn new_instance(
        dev: u64,
        fs_type: &'static str,
        magic: u64,
        flags: MountFlags,
        lower: Option<native::LowerRoot>,
        charge: Option<InodeCharge>,
    ) -> Arc<Self> {
        let is_root_overlay = charge.is_none();
        let mounted = Arc::new(AtomicBool::new(true));
        let root_mode = if magic == TMPFS_MAGIC { 0o41777 } else { 0o40755 };
        let (mode, uid, gid) = lower.as_ref().map_or_else(|| {
            let (uid, gid) = if is_root_overlay { (0, 0) } else { current_fsuid_fsgid() };
            (root_mode, uid, gid)
        }, |lower| (lower.root.mode, lower.root.uid, lower.root.gid));
        let ts = now_ts();
        let root = Arc::new(OverlayDirectory {
            mode: AtomicU16::new(mode),
            uid: AtomicU32::new(uid),
            gid: AtomicU32::new(gid),
            dev,
            mounted: Arc::clone(&mounted),
            detached: AtomicBool::new(false),
            path: IrqSpinLock::new(String::new()),
            ino: if is_root_overlay { 2 } else { next_inode() },
            times: IrqSpinLock::new((ts, ts, ts)),
            xattrs: IrqSpinLock::new(BTreeMap::new()),
            _charge: charge,
        });
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs_weak: Weak<dyn FileSystem> = weak.clone();
            let root_dentry = Dentry::new_root(fs_weak, OverlayInode::root(weak.clone(), Arc::clone(&root)));
            Self {
            dev,
            magic,
            fs_id: super::page_cache::new_fs_id(),
            fs_type,
            flags,
            mounted,
            root_dentry,
            entries: SleepMutex::new_leveled(Namespace::default(), 1, "Overlay entries"),
            lower,
            transactions: SleepMutex::new_leveled((), 1, "Overlay namespace transaction"),
        }})
    }

    fn unmount(&self) {
        let _guard = self.transactions.lock();
        self.mounted.store(false, Ordering::Relaxed);
        let removed = self.entries.lock().clear();
        for entry in removed {
            detach(Some(entry));
        }
    }

    pub(super) fn get(&self, name: &str) -> Option<OverlayEntry> {
        self.entries.lock().entries.get(name).cloned()
    }

    fn create_entry(&self, name: &str, spec: CreateSpec) -> SysResult<OverlayEntry> {
        let mut entries = self.entries.lock();
        entries.check_insert(name)?;
        let mode = spec.kind.mode_bits() | (spec.mode & 0o7777);
        let ts = now_ts();
        let entry = match spec.kind {
            FileType::Regular => OverlayEntry::File(new_file_with_dev(
                self.dev, None, true, spec.mode & 0o7777, Some((spec.uid, spec.gid)), None,
            )?),
            FileType::Directory => OverlayEntry::Directory(Arc::new(OverlayDirectory {
                mode: AtomicU16::new(mode),
                uid: AtomicU32::new(spec.uid),
                gid: AtomicU32::new(spec.gid),
                dev: self.dev,
                mounted: Arc::clone(&self.mounted),
                detached: AtomicBool::new(false),
                path: IrqSpinLock::new(String::from(name)),
                ino: next_inode(),
                times: IrqSpinLock::new((ts, ts, ts)),
                xattrs: IrqSpinLock::new(BTreeMap::new()),
                _charge: Some(InodeCharge::new()?),
            })),
            FileType::Fifo => OverlayEntry::Fifo(Arc::new(FifoNode {
                mode: AtomicU16::new(mode),
                uid: AtomicU32::new(spec.uid),
                gid: AtomicU32::new(spec.gid),
                dev: self.dev,
                ino: next_inode(),
                nlink: AtomicU32::new(1),
                times: IrqSpinLock::new((ts, ts, ts)),
                xattrs: IrqSpinLock::new(BTreeMap::new()),
                buffer: Arc::new(IrqSpinLock::new_leveled(PipeRingBuffer::new_fifo(), 5, "FIFO")),
                _charge: InodeCharge::new()?,
            })),
            FileType::Symlink => return Err(Errno::EINVAL),
            _ => OverlayEntry::Special(Arc::new(SpecialNode {
                mode: AtomicU16::new(mode),
                uid: AtomicU32::new(spec.uid),
                gid: AtomicU32::new(spec.gid),
                dev: self.dev,
                ino: next_inode(),
                rdev: spec.rdev,
                nlink: AtomicU32::new(1),
                times: IrqSpinLock::new((ts, ts, ts)),
                xattrs: IrqSpinLock::new(BTreeMap::new()),
                _charge: InodeCharge::new()?,
            })),
        };
        entries.insert(String::from(name), entry.clone());
        Ok(entry)
    }

    pub(super) fn link_entry(&self, new_name: &str, entry: OverlayEntry) -> SysResult<()> {
        let mut entries = self.entries.lock();
        entries.check_insert(new_name)?;
        match &entry {
            OverlayEntry::File(data) => {
                let mut d = data.lock();
                d.nlink = d.nlink.saturating_add(1);
                d.ctime = now_ts();
            }
            OverlayEntry::Fifo(fifo) => {
                fifo.nlink.fetch_add(1, Ordering::Relaxed);
                fifo.times.lock().2 = now_ts();
            }
            OverlayEntry::Special(spec) => {
                spec.nlink.fetch_add(1, Ordering::Relaxed);
                spec.times.lock().2 = now_ts();
            }
            OverlayEntry::Symlink(link) => {
                link.add_link();
            }
            OverlayEntry::Directory(_) => return Err(Errno::EPERM), // EPERM
            OverlayEntry::Whiteout => return Err(Errno::ENOENT),
        }
        entries.insert(String::from(new_name), entry);
        Ok(())
    }

    fn symlink(&self, name: &str, target: Vec<u8>, gid: Option<u32>) -> SysResult<OverlayEntry> {
        let mut entries = self.entries.lock();
        entries.check_insert(name)?;
        let charge = SymlinkCharge::new(target.len())?;
        let link = Arc::new(Symlink::new(
            target,
            (self.dev, u64::from(next_inode())),
            Some(charge),
        ));
        link.set_owner_ids(None, gid);
        let entry = OverlayEntry::Symlink(link);
        entries.insert(String::from(name), entry.clone());
        Ok(entry)
    }

    pub(super) fn unlink(&self, name: &str, hide_lower: bool, directory: bool) -> SysResult<()> {
        let mut entries = self.entries.lock();
        let children = if directory {
            child_paths(&entries.entries, name)
        } else {
            Vec::new()
        };
        if hide_lower && !entries.entries.contains_key(name) {
            let child_bytes = children.iter().map(String::len).sum::<usize>();
            entries.check_capacity(
                entries.entries.len() - children.len() + 1,
                entries.path_bytes - child_bytes + name.len(),
            )?;
        }
        for child in children {
            detach(entries.remove(&child));
        }
        detach(entries.remove(name));
        if hide_lower {
            entries.insert(String::from(name), OverlayEntry::Whiteout);
        }
        Ok(())
    }

    pub(super) fn rename(
        &self,
        old: &str,
        new: &str,
        source: OverlayEntry,
        hide_lower: bool,
    ) -> SysResult<()> {
        let mut entries = self.entries.lock();
        let removes_source = usize::from(entries.entries.contains_key(old));
        let adds_destination = usize::from(!entries.entries.contains_key(new));
        let whiteout = usize::from(hide_lower);
        let final_count = entries.entries.len() - removes_source + adds_destination + whiteout;
        let final_bytes = entries.path_bytes - removes_source * old.len()
            + adds_destination * new.len()
            + whiteout * old.len();
        if let OverlayEntry::Directory(dir) = &source {
            let destination_children = child_paths(&entries.entries, new);
            let paths = child_paths(&entries.entries, old);
            let prefix_extra = self.root_dentry.mountpoint_dentry().map_or(0, |mountpoint| {
                mountpoint.full_path().len()
            });
            if paths
                .iter()
                .any(|path| prefix_extra + new.len() + path.len() - old.len() >= 4096)
            {
                return Err(Errno::ENAMETOOLONG);
            }
            let replaced_bytes = destination_children.iter().map(String::len).sum::<usize>();
            entries.check_capacity(
                final_count - destination_children.len(),
                final_bytes - replaced_bytes - paths.len() * old.len() + paths.len() * new.len(),
            )?;
            for path in destination_children {
                detach(entries.remove(&path));
            }
            *dir.path.lock() = String::from(new);
            for old_path in paths {
                let new_path = alloc::format!("{}{}", new, &old_path[old.len()..]);
                let child = entries.remove(&old_path).unwrap();
                if let OverlayEntry::Directory(dir) = &child {
                    *dir.path.lock() = new_path.clone();
                }
                entries.insert(new_path, child);
            }
        } else {
            entries.check_capacity(final_count, final_bytes)?;
        }
        entries.remove(old);
        if hide_lower {
            entries.insert(String::from(old), OverlayEntry::Whiteout);
        }
        detach(entries.insert(String::from(new), source));
        Ok(())
    }

    pub(super) fn exchange(
        &self,
        old: &str,
        new: &str,
        source: OverlayEntry,
        target: OverlayEntry,
    ) -> SysResult<()> {
        let mut entries = self.entries.lock();
        let old_children = child_paths(&entries.entries, old);
        let new_children = child_paths(&entries.entries, new);
        let prefix_extra = self.root_dentry.mountpoint_dentry().map_or(0, |mountpoint| {
            mountpoint.full_path().len()
        });
        let paths = old_children.iter().map(|path| (path, old, new))
            .chain(new_children.iter().map(|path| (path, new, old)));
        let mut bytes = entries.path_bytes;
        let mut count = entries.entries.len();
        for path in [old, new] {
            if !entries.entries.contains_key(path) {
                bytes += path.len();
                count += 1;
            }
        }
        for (path, from, to) in paths.clone() {
            let moved_len = path.len() - from.len() + to.len();
            if prefix_extra + moved_len >= 4096 {
                return Err(Errno::ENAMETOOLONG);
            }
            bytes = bytes - path.len() + moved_len;
        }
        entries.check_capacity(count, bytes)?;

        let mut moved: Vec<_> = paths.map(|(path, from, to)| {
            let key = alloc::format!("{}{}", to, &path[from.len()..]);
            (key, entries.remove(path).unwrap())
        }).collect();
        moved.push((String::from(new), source));
        moved.push((String::from(old), target));
        for (path, entry) in moved {
            if let OverlayEntry::Directory(dir) = &entry {
                *dir.path.lock() = path.clone();
            }
            entries.insert(path, entry);
        }
        Ok(())
    }

    pub(super) fn children(&self, directory: &str) -> BTreeMap<String, OverlayEntry> {
        let mut prefix = String::from(directory);
        if !prefix.is_empty() {
            prefix.push('/');
        }
        self.entries
            .lock()
            .entries
            .range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .filter_map(|(path, entry)| {
                let child = &path[prefix.len()..];
                (!child.contains('/')).then(|| (String::from(child), entry.clone()))
            })
            .collect()
    }
}

lazy_static! {
    static ref OVERLAY: Arc<MemFs> = MemFs::new_root_overlay(OVERLAY_DEVICE, MountFlags::empty());
}

pub(crate) fn new_memfd_file(allow_sealing: bool) -> SysResult<Arc<dyn OpenFile>> {
    let initial_seals = Some(if allow_sealing { 0 } else { F_SEAL_SEAL });
    let data = new_file_with_dev(OVERLAY_DEVICE, None, false, 0o777, None, initial_seals)?;
    open_regular(OverlayInode::anonymous(data), None, OpenFlags::RDWR)
}

pub(crate) fn new_shm_backing(size: usize) -> SysResult<Arc<dyn OpenFile>> {
    let data = new_file_with_dev(OVERLAY_DEVICE, None, false, 0o666, None, None)?;
    let inode = OverlayInode::anonymous(data);
    inode.truncate(size)?;
    open_regular(inode, None, OpenFlags::RDWR)
}

fn new_file_with_dev(
    dev: u64,
    lower: Option<Ext4Source>,
    linked: bool,
    permissions: u16,
    owner: Option<(u32, u32)>,
    seals: Option<u32>,
) -> SysResult<OverlayData> {
    let charge = InodeCharge::new()?;
    let len = lower.as_ref().map_or(0, Ext4Source::len);
    let (uid, gid) = match lower.as_ref() {
        Some(f) => f.owner(),
        None => owner.unwrap_or_else(current_fsuid_fsgid),
    };
    let ts = now_ts();
    Ok(Arc::new(IrqSpinLock::new(OverlayContents {
            mode: 0o100000 | permissions,
            uid,
            gid,
            dev,
            ino: next_inode(),
            nlink: u32::from(linked),
            atime: ts,
            mtime: ts,
            ctime: ts,
            xattrs: BTreeMap::new(),
            seals,
            _charge: charge,
            contents: FileData {
                len,
                lower: lower.map(Arc::new),
                lower_len: len,
                pages: BTreeMap::new(),
            },
        })))
}

fn detach(entry: Option<OverlayEntry>) {
    match entry {
        Some(OverlayEntry::File(data)) => {
            let mut d = data.lock();
            d.nlink = d.nlink.saturating_sub(1);
            d.ctime = now_ts();
        }
        Some(OverlayEntry::Directory(dir)) => {
            dir.detached.store(true, Ordering::Relaxed);
            *dir.path.lock() = String::new();
        }
        Some(OverlayEntry::Symlink(link)) => link.detach(),
        Some(OverlayEntry::Fifo(fifo)) => {
            let _ = fifo
                .nlink
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| c.checked_sub(1));
        }
        Some(OverlayEntry::Special(spec)) => {
            let _ = spec
                .nlink
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| c.checked_sub(1));
        }
        _ => (),
    }
}

fn child_paths(entries: &BTreeMap<String, OverlayEntry>, name: &str) -> Vec<String> {
    let prefix = alloc::format!("{}/", name);
    entries
        .range(prefix.clone()..)
        .take_while(|(path, _)| path.starts_with(&prefix))
        .map(|(path, _)| path.clone())
        .collect()
}

/// The in-memory file owns its pages. MAP_SHARED takes another reference to the same frames.
pub(super) struct OverlayContents {
    pub(super) mode: u16,
    pub(super) uid: u32,
    pub(super) gid: u32,
    dev: u64,
    pub(super) ino: u32,
    pub(super) nlink: u32,
    pub(super) atime: (i64, i64),
    pub(super) mtime: (i64, i64),
    pub(super) ctime: (i64, i64),
    pub(super) xattrs: BTreeMap<String, Vec<u8>>,
    pub(super) seals: Option<u32>,
    _charge: InodeCharge,
    contents: FileData,
}

pub struct FileData {
    pub(super) len: usize,
    lower: Option<Arc<Ext4Source>>,
    lower_len: usize,
    pages: BTreeMap<usize, Arc<FrameTracker>>,
}

fn resize(data: &OverlayData, len: usize, identity: (u64, u64)) {
    let retired = {
        let mut data = data.lock();
        let ts = now_ts();
        data.mtime = ts;
        data.ctime = ts;
        let contents = &mut data.contents;
        if contents.len == len {
            return;
        }
        contents.zero_tail(len.min(contents.len), PAGE_SIZE);
        let retired = if len < contents.len {
            contents.lower_len = contents.lower_len.min(len);
            Some(
                contents
                    .pages
                    .split_off(&((len + PAGE_SIZE - 1) / PAGE_SIZE)),
            )
        } else {
            None
        };
        contents.len = len;
        retired
    };
    if let Some(retired) = retired {
        let first_invalid = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        crate::task::invalidate_file_pages(identity, first_invalid);
        drop(retired);
    }
}

impl OverlayContents {
    pub(super) fn len(&self) -> usize {
        self.contents.len
    }

    pub(super) fn snapshot(&self) -> SysResult<FileData> {
        self.contents.snapshot()
    }
}

fn alloc_overlay_page() -> Option<Arc<FrameTracker>> {
    frame_alloc_charged(&OVERLAY_PAGES, data_page_limit()).map(Arc::new)
}

impl FileData {
    fn lower_span(&self, offset: usize) -> Option<(Arc<Ext4Source>, usize)> {
        let count = self.lower_len.saturating_sub(offset);
        if count == 0 {
            return None;
        }
        self.lower.as_ref().map(|file| (Arc::clone(file), count))
    }

    fn zero_tail(&self, offset: usize, end_in_page: usize) {
        let tail = offset % PAGE_SIZE;
        if tail != 0 {
            if let Some(page) = self.pages.get(&(offset / PAGE_SIZE)) {
                unsafe { zero_live_bytes(page.ppn.bytes_ptr().add(tail), end_in_page - tail) };
            }
        }
    }

    fn snapshot(&self) -> SysResult<Self> {
        let mut pages = BTreeMap::new();
        for (&index, source) in &self.pages {
            let page = alloc_overlay_page().ok_or(Errno::ENOMEM)?;
            unsafe { copy_live_bytes(source.ppn.bytes_ptr(), page.ppn.bytes_ptr(), PAGE_SIZE) };
            pages.insert(index, page);
        }
        Ok(Self {
            pages,
            len: self.len,
            lower: self.lower.clone(),
            lower_len: self.lower_len,
        })
    }

    pub(super) fn read_at(&self, offset: usize, buffer: &mut [u8]) -> usize {
        let len = self.len.saturating_sub(offset).min(buffer.len());
        let mut copied = 0;
        while copied < len {
            let pos = offset + copied;
            let start = pos % PAGE_SIZE;
            let count = (len - copied).min(PAGE_SIZE - start);
            read_chunk(
                pos,
                &mut buffer[copied..copied + count],
                self.pages.get(&(pos / PAGE_SIZE)),
                self.lower_span(pos),
            );
            copied += count;
        }
        len
    }
}

fn read_chunk(
    offset: usize,
    bytes: &mut [u8],
    page: Option<&Arc<FrameTracker>>,
    lower: Option<(Arc<Ext4Source>, usize)>,
) {
    if let Some(page) = page {
        unsafe {
            copy_live_bytes(
                page.ppn.bytes_ptr().add(offset % PAGE_SIZE),
                bytes.as_mut_ptr(),
                bytes.len(),
            );
        }
    } else {
        let loaded = lower.map_or(0, |(file, available)| {
            let count = bytes.len().min(available);
            file.read_at(offset, &mut bytes[..count]);
            count
        });
        bytes[loaded..].fill(0);
    }
}

fn read_data(data: &OverlayData, offset: usize, buf: &mut [u8]) -> usize {
    let mut copied = 0;
    while copied < buf.len() {
        let pos = offset + copied;
        let (count, page, lower) = {
            let inode = data.lock();
            let contents = &inode.contents;
            let count = (buf.len() - copied)
                .min(contents.len.saturating_sub(pos))
                .min(PAGE_SIZE - pos % PAGE_SIZE);
            if count == 0 {
                break;
            }
            let page = contents.pages.get(&(pos / PAGE_SIZE)).cloned();
            let lower = if page.is_none() { contents.lower_span(pos) } else { None };
            (count, page, lower)
        };
        read_chunk(pos, &mut buf[copied..copied + count], page.as_ref(), lower);
        copied += count;
    }
    copied
}

fn load_page(data: &OverlayData, offset: usize, shared: bool) -> Option<Arc<FrameTracker>> {
    let index = offset / PAGE_SIZE;
    let lower = {
        let inode = data.lock();
        let contents = &inode.contents;
        if let Some(page) = contents.pages.get(&index) {
            return Some(page.clone());
        }
        contents.lower_span(offset)
    };
    let page = if shared {
        alloc_overlay_page()?
    } else {
        Arc::new(crate::mm::frame_alloc()?)
    };
    if lower.is_some() {
        read_chunk(offset, page.ppn.get_bytes_array(), None, lower);
    }
    if shared {
        let mut inode = data.lock();
        Some(inode.contents.pages.entry(index).or_insert(page).clone())
    } else {
        Some(page)
    }
}

fn copy_in(data: &OverlayData, offset: usize, buf: &[u8]) -> usize {
    let mut written = 0;
    while written < buf.len() {
        let pos = offset + written;
        let start = pos % PAGE_SIZE;
        let count = (buf.len() - written).min(PAGE_SIZE - start);
        let Some(page) = load_page(data, pos - start, true) else {
            break;
        };
        unsafe {
            copy_live_bytes(buf.as_ptr().add(written), page.ppn.bytes_ptr().add(start), count);
        }
        let mut inode = data.lock();
        let contents = &mut inode.contents;
        if contents.len < pos {
            contents.zero_tail(contents.len, (contents.len % PAGE_SIZE + pos - contents.len).min(PAGE_SIZE));
        }
        contents.len = contents.len.max(pos + count);
        written += count;
    }
    written
}

fn write_data(data: &OverlayData, offset: usize, buf: &[u8]) -> SysResult<usize> {
    {
        let inode = data.lock();
        if let Some(seals) = inode.seals {
            if seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
                || (seals & F_SEAL_GROW != 0 && offset.saturating_add(buf.len()) > inode.len())
            {
                return Err(Errno::EPERM);
            }
        }
    }
    if buf.is_empty() {
        return Ok(0);
    }
    let count = buf.len().min((isize::MAX as usize).saturating_sub(offset));
    if count == 0 {
        return Err(Errno::EFBIG);
    }
    let written = copy_in(data, offset, &buf[..count]);
    if written == 0 {
        return Err(Errno::ENOSPC);
    }
    let ts = now_ts();
    let (fsuid, _) = current_fsuid_fsgid();
    let mut inode = data.lock();
    inode.mtime = ts;
    inode.ctime = ts;
    if fsuid != 0 {
        inode.mode &= !0o6000;
    }
    Ok(written)
}

fn punch_hole(data: &OverlayData, offset: usize, len: usize) -> SysResult<()> {
    let file_len = {
        let inode = data.lock();
        if inode.seals.map_or(false, |s| s & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0) {
            return Err(Errno::EPERM);
        }
        inode.len()
    };
    if offset >= file_len || len == 0 {
        return Ok(());
    }
    let end = offset.saturating_add(len).min(file_len);
    let mut pos = offset;
    while pos < end {
        let mut inode = data.lock();
        let contents = &mut inode.contents;
        let live_end = end.min(contents.len);
        if pos >= live_end {
            break;
        }
        let index = pos / PAGE_SIZE;
        let start = pos % PAGE_SIZE;
        let count = (live_end - pos).min(PAGE_SIZE - start);
        let needs_lower = index * PAGE_SIZE < contents.lower_len;
        let retired = match contents.pages.get(&index) {
            Some(page) if count == PAGE_SIZE && !needs_lower && Arc::strong_count(page) == 1 => {
                contents.pages.remove(&index)
            }
            Some(page) => {
                // Resident aliases must continue to see changes through the same frame.
                unsafe { zero_live_bytes(page.ppn.bytes_ptr().add(start), count) };
                None
            }
            None if needs_lower => {
                drop(inode);
                load_page(data, index * PAGE_SIZE, true).ok_or(Errno::ENOSPC)?;
                continue;
            }
            None => None,
        };
        drop(inode);
        drop(retired);
        pos += count;
    }
    let ts = now_ts();
    let mut inode = data.lock();
    inode.mtime = ts;
    inode.ctime = ts;
    Ok(())
}

fn truncate_data(data: &OverlayData, len: usize, identity: (u64, u64)) -> SysResult<()> {
    if len > isize::MAX as usize {
        return Err(Errno::EFBIG);
    }
    {
        let inode = data.lock();
        if let Some(seals) = inode.seals {
            if seals & F_SEAL_WRITE != 0
                || (seals & F_SEAL_SHRINK != 0 && len < inode.len())
                || (seals & F_SEAL_GROW != 0 && len > inode.len())
            {
                return Err(Errno::EPERM);
            }
        }
    }
    resize(data, len, identity);
    Ok(())
}

fn data_xattr(
    data: &OverlayData,
    name: &str,
    set_val: Option<(&[u8], usize)>,
    remove: bool,
) -> SysResult<Vec<u8>> {
    let mut inode = data.lock();
    let result = apply_xattr_map(&mut inode.xattrs, name, set_val, remove);
    if (set_val.is_some() || remove) && result.is_ok() {
        inode.ctime = now_ts();
    }
    result
}
