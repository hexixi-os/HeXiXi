//! Concrete VFS filesystem backends wired to `hx-vfs-core` (`FileSystemType`, `FileSystem`,
//! `Dentry`, `Inode`, `OpenFile`, `PageCacheView`) and the extensible [`KernelFs`] dispatch trait.

mod ext4_inode;
mod generic;
mod mem_mount;
mod persistent_vfs;
mod proc_dev;
mod root_overlay;

pub(in crate::fs) use mem_mount::{MemFsType, MemMountFs};
pub(in crate::fs) use persistent_vfs::PersistentFsType;
pub(in crate::fs) use proc_dev::{DevFsType, DevVfs, ProcFsType, ProcVfs};
pub(in crate::fs) use root_overlay::{RootOverlayFs, RootOverlayFsType};

use generic::GenericVfsFs;
use crate::config::PAGE_SIZE;
use crate::fs::directory::DirectoryIdentity;
use crate::fs::executable::Executable;
use crate::fs::file::{File, NamedFifoFile};
use crate::fs::overlay::{
    self, resize as overlay_resize, FifoNode, OverlayData, OverlayEntry, OverlayFile, SpecialFile,
};
use crate::fs::{DirectoryFile, OpenFlags, Pipe};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::Ordering;
use hx_abi::{Errno, StatFs, SysResult};
use hx_vfs_core::{Dentry, FileSystem, FileType, Inode, InodeMeta, OpenFile};


pub(in crate::fs) type MetaUpdater<'a> =
    dyn FnMut(u16, u32, u32) -> SysResult<(Option<u16>, Option<u32>, Option<u32>)> + 'a;

/// Kernel filesystem dispatch trait extending [`hx_vfs_core::FileSystem`].
///
/// Replaces the closed `enum MountBackend`: every built-in filesystem (`RootOverlayFs`,
/// `MemMountFs`, `ProcVfs`, `DevVfs`, `PersistentVfs`) and any future external
/// `hx_vfs_core::FileSystem` (via [`GenericVfsFs`]) plugs into the mount table uniformly.
pub(in crate::fs) trait KernelFs: FileSystem {
    fn dev_id(&self) -> Option<u64> {
        None
    }

    fn root_ino(&self) -> u32 {
        1
    }

    fn is_virtual_namespace(&self) -> bool {
        false
    }

    fn bind_mount_target(&self, _target: &str) {}

    fn disallow_force_umount(&self) -> bool {
        false
    }

    fn space_usage(&self) -> Option<(easy_fs::SpaceUsage, bool)> {
        None
    }

    fn path_is_directory(&self, rel: &str) -> SysResult<bool>;

    fn working_directory(&self, full: &str, rel: &str) -> SysResult<DirectoryIdentity>;

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        permissions: u16,
        status: u32,
    ) -> SysResult<Arc<dyn File + Send + Sync>>;

    fn open_for_stat(&self, full: &str, rel: &str) -> SysResult<Arc<dyn File + Send + Sync>> {
        self.open_file(full, rel, OpenFlags::RDONLY, 0o644, 0)
    }

    fn open_tmpfile(
        &self,
        _permissions: u16,
        _flags: OpenFlags,
        _status: u32,
    ) -> SysResult<Arc<dyn File + Send + Sync>> {
        Err(Errno::EOPNOTSUPP)
    }

    fn open_executable(&self, _full: &str, _rel: &str) -> SysResult<Executable> {
        Err(Errno::EACCES)
    }

    fn find_symlink(&self, _rel: &str) -> SysResult<Option<Arc<dyn File + Send + Sync>>> {
        Ok(None)
    }

    fn symlink(&self, _full: &str, _rel: &str, _target: Vec<u8>) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    fn mkdir(&self, _full: &str, _rel: &str, _permissions: u16) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    fn mknod(&self, _full: &str, _rel: &str, _mode: u16, _rdev: (u32, u32)) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    fn link(&self, _old_full: &str, _old_rel: &str, _new_full: &str, _new_rel: &str) -> SysResult<()> {
        Err(Errno::EPERM)
    }

    fn unlink(&self, _full: &str, _rel: &str, _remove_directory: bool) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    fn rename(
        &self,
        _old_full: &str,
        _old_rel: &str,
        _new_full: &str,
        _new_rel: &str,
        _is_directory: bool,
        _no_replace: bool,
    ) -> SysResult<()> {
        Err(Errno::EROFS)
    }

    fn list_dir(&self, full: &str, rel: &str) -> Vec<(String, u32, u8)>;

    fn path_mode_owner(&self, rel: &str) -> SysResult<(u16, u32, u32)>;

    fn mutate_path_meta(
        &self,
        full: &str,
        rel: &str,
        update: &mut MetaUpdater<'_>,
    ) -> SysResult<()>;

    fn copy_up_for_meta(&self, _full: &str, _rel: &str) -> SysResult<()> {
        Ok(())
    }

    fn virtual_file_bytes(&self, _rel: &str) -> Option<Vec<u8>> {
        None
    }
}

// ============================================================================
// Shared helpers for overlay / directory / FIFO / special file opening
// ============================================================================

pub(in crate::fs) fn open_overlay(
    data: OverlayData,
    flags: OpenFlags,
    status: u32,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    if flags.contains(OpenFlags::TRUNC) {
        {
            let d = data.exclusive_access();
            if let Some(s) = d.seals {
                if s & 0x8 != 0 || (s & 0x2 != 0 && d.len() > 0) {
                    return Err(Errno::EPERM);
                }
            }
        }
        overlay_resize(&data, 0);
    }
    Ok(Arc::new(OverlayFile::new_with_status(data, flags, status)))
}

pub(in crate::fs) fn open_fifo_entry(
    fifo: Arc<FifoNode>,
    flags: OpenFlags,
    status: u32,
    exclusive: bool,
    directory: bool,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    if exclusive || directory {
        return Err(if exclusive { Errno::EEXIST } else { Errno::ENOTDIR });
    }
    let readable = !flags.contains(OpenFlags::WRONLY);
    let writable = flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR);
    let pipe = Pipe::open_fifo(Arc::clone(&fifo.buffer), readable, writable, status)?;
    Ok(Arc::new(NamedFifoFile { pipe, node: fifo }))
}

pub(in crate::fs) fn open_special_entry(
    spec: Arc<overlay::SpecialNode>,
    flags: OpenFlags,
    status: u32,
    exclusive: bool,
    directory: bool,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    if exclusive || directory {
        return Err(if exclusive { Errno::EEXIST } else { Errno::ENOTDIR });
    }
    let ftype = spec.mode.load(Ordering::Relaxed) & 0o170000;
    if ftype == 0o140000 {
        return Err(Errno::ENXIO); // ENXIO on S_IFSOCK
    }
    let readable = !flags.contains(OpenFlags::WRONLY);
    let writable = flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR);
    Ok(Arc::new(SpecialFile::new(spec, readable, writable, status)))
}

pub(in crate::fs) fn open_directory(
    name: &str,
    flags: OpenFlags,
    identity: DirectoryIdentity,
    status: u32,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    if flags.contains(OpenFlags::CREAT | OpenFlags::EXCL) {
        return Err(Errno::EEXIST);
    }
    if flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR | OpenFlags::TRUNC) {
        return Err(Errno::EISDIR); // EISDIR
    }
    let dir = DirectoryFile::new(name, identity);
    if status != 0 {
        dir.set_status_flags(status);
    }
    Ok(Arc::new(dir))
}

fn default_statfs(magic: u64) -> StatFs {
    StatFs {
        f_type: magic as i64,
        f_bsize: PAGE_SIZE as i64,
        f_blocks: 65536,
        f_bfree: 32768,
        f_bavail: 32768,
        f_files: 65536,
        f_ffree: 32768,
        f_namelen: 255,
        f_frsize: PAGE_SIZE as i64,
        ..StatFs::default()
    }
}

fn proc_rel_path(rel: &str) -> String {
    if rel.is_empty() {
        String::from("proc")
    } else {
        alloc::format!("proc/{}", rel)
    }
}

fn apply_overlay_entry_meta(
    entry: &OverlayEntry,
    update: &mut MetaUpdater<'_>,
) -> SysResult<()> {
    match entry {
        OverlayEntry::File(data) => {
            let mut d = data.exclusive_access();
            let (m, nu, ng) = update(d.mode, d.uid, d.gid)?;
            if let Some(perm) = m {
                d.mode = (d.mode & !0o7777) | (perm & 0o7777);
            }
            if let Some(u) = nu {
                d.uid = u;
            }
            if let Some(g) = ng {
                d.gid = g;
            }
            if nu.is_some() || ng.is_some() {
                d.mode &= !0o6000;
            }
            Ok(())
        }
        OverlayEntry::Directory(dir) => {
            let (u, g) = dir.owner();
            let (m, nu, ng) = update(dir.mode(), u, g)?;
            if let Some(perm) = m {
                dir.set_mode(perm);
            }
            dir.set_owner(nu, ng);
            Ok(())
        }
        OverlayEntry::Fifo(f) => {
            let fm = f.mode.load(Ordering::Relaxed);
            let fu = f.uid.load(Ordering::Relaxed);
            let fg = f.gid.load(Ordering::Relaxed);
            let (m, nu, ng) = update(fm, fu, fg)?;
            if let Some(perm) = m {
                f.mode
                    .store((fm & !0o7777) | (perm & 0o7777), Ordering::Relaxed);
            }
            if let Some(u) = nu {
                f.uid.store(u, Ordering::Relaxed);
            }
            if let Some(g) = ng {
                f.gid.store(g, Ordering::Relaxed);
            }
            f.times.exclusive_access().2 = overlay::now_ts();
            Ok(())
        }
        OverlayEntry::Special(s) => {
            let sm = s.mode.load(Ordering::Relaxed);
            let su = s.uid.load(Ordering::Relaxed);
            let sg = s.gid.load(Ordering::Relaxed);
            let (m, nu, ng) = update(sm, su, sg)?;
            if let Some(perm) = m {
                s.mode
                    .store((sm & !0o7777) | (perm & 0o7777), Ordering::Relaxed);
            }
            if let Some(u) = nu {
                s.uid.store(u, Ordering::Relaxed);
            }
            if let Some(g) = ng {
                s.gid.store(g, Ordering::Relaxed);
            }
            s.times.exclusive_access().2 = overlay::now_ts();
            Ok(())
        }
        OverlayEntry::Symlink(link) => {
            let (lu, lg) = link.owner();
            let (m, nu, ng) = update(0o120777, lu, lg)?;
            if m.is_some() {
                Err(Errno::EOPNOTSUPP)
            } else {
                link.set_owner_ids(nu, ng);
                Ok(())
            }
        }
        OverlayEntry::Whiteout => Err(Errno::ENOENT),
    }
}

fn overlay_entry_mode_owner(entry: &OverlayEntry) -> SysResult<(u16, u32, u32)> {
    match entry {
        OverlayEntry::File(data) => {
            let d = data.exclusive_access();
            Ok((d.mode, d.uid, d.gid))
        }
        OverlayEntry::Directory(dir) => {
            let (u, g) = dir.owner();
            Ok((dir.mode(), u, g))
        }
        OverlayEntry::Fifo(f) => Ok((
            f.mode.load(Ordering::Relaxed),
            f.uid.load(Ordering::Relaxed),
            f.gid.load(Ordering::Relaxed),
        )),
        OverlayEntry::Special(s) => Ok((
            s.mode.load(Ordering::Relaxed),
            s.uid.load(Ordering::Relaxed),
            s.gid.load(Ordering::Relaxed),
        )),
        OverlayEntry::Symlink(link) => {
            let (u, g) = link.owner();
            Ok((0o120777, u, g))
        }
        OverlayEntry::Whiteout => Err(Errno::ENOENT),
    }
}

// ============================================================================
// Layer 4 VFS Inode anchors (including unified PageCacheView on EXT4)
// ============================================================================

struct StaticRootInode {
    ino: u64,
    dev: u64,
    mode: u16,
}

impl Inode for StaticRootInode {
    fn ino(&self) -> u64 {
        self.ino
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(InodeMeta::new(self.ino, self.dev, FileType::Directory, self.mode))
    }

    fn open(
        self: Arc<Self>,
        _dentry: Option<Arc<Dentry>>,
        _flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        Err(Errno::EISDIR)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Safe wrapper returned by built-in [`FileSystemType`] drivers so [`into_kernel_fs`]
/// can extract `Arc<dyn KernelFs>` via `Any::downcast_ref` with zero `unsafe` and zero enums.
pub(super) struct MountedKernelFs(Arc<dyn KernelFs>);

impl MountedKernelFs {
    pub(super) fn new(fs: Arc<dyn KernelFs>) -> Arc<dyn FileSystem> {
        Arc::new(Self(fs))
    }
}

impl FileSystem for MountedKernelFs {
    fn fs_id(&self) -> usize {
        self.0.fs_id()
    }
    fn fs_type(&self) -> &'static str {
        self.0.fs_type()
    }
    fn magic(&self) -> u64 {
        self.0.magic()
    }
    fn root_dentry(&self) -> Arc<Dentry> {
        self.0.root_dentry()
    }
    fn statfs(&self) -> SysResult<StatFs> {
        self.0.statfs()
    }
    fn sync(&self) -> SysResult<()> {
        self.0.sync()
    }
    fn unmount(&self) -> SysResult<()> {
        self.0.unmount()
    }
    fn is_read_only(&self) -> bool {
        self.0.is_read_only()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Converts a mounted [`hx_vfs_core::FileSystem`] returned by [`hx_vfs_core::FileSystemRegistry`]
/// into a [`KernelFs`] handle without any closed filesystem enum.
pub(in crate::fs) fn into_kernel_fs(fs: Arc<dyn FileSystem>) -> Arc<dyn KernelFs> {
    if let Some(wrapped) = fs.as_any().downcast_ref::<MountedKernelFs>() {
        Arc::clone(&wrapped.0)
    } else {
        Arc::new(GenericVfsFs(fs))
    }
}
