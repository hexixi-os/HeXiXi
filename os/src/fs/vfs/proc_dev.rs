use hx_abi::Errno;
use super::{default_statfs, open_directory, proc_rel_path, KernelFs, MetaUpdater, MountedKernelFs, StaticRootInode};
use crate::fs::devfs::{dev_dir_exists, dev_file_exists, list_dev_dir, open_dev_file, DEV_DEVICE};
use crate::fs::directory::DirectoryIdentity;
use crate::fs::file::File;
use crate::fs::mount::{PROC_MAGIC, TMPFS_MAGIC};
use crate::fs::page_cache;
use crate::fs::path::{require_directory, require_parent_directories};
use crate::fs::procfs;
use crate::fs::symlink::Symlink;
use crate::fs::{exists, path_is_directory, virtual_file, virtual_file_for_proc_path, OpenFlags, PROC_FILES};
use crate::mm::UserBuffer;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_sync::IrqSpinLock;
use hx_vfs_core::{Dentry, FileSystem, FileSystemType, Inode, MountFlags};

// ============================================================================
// 1. ProcVfs & ProcSnapshot (using IrqSpinLock, zero IrqSpinLock)
// ============================================================================

/// Snapshot file for `/proc/*` virtual files; offset guarded by `IrqSpinLock` (Redline 2 safe).
pub(in crate::fs) struct ProcSnapshot {
    bytes: Vec<u8>,
    offset: IrqSpinLock<usize>,
}

impl ProcSnapshot {
    pub(in crate::fs) fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            offset: IrqSpinLock::new(0),
        }
    }
}

impl File for ProcSnapshot {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn readable(&self) -> bool {
        true
    }

    fn writable(&self) -> bool {
        false
    }

    fn read(&self, buffer: UserBuffer) -> usize {
        let start = *self.offset.lock();
        let remaining = self.bytes.get(start..).unwrap_or(&[]);
        let count = remaining.len().min(buffer.len());
        buffer.copy_from(&remaining[..count]);
        *self.offset.lock() = start + count;
        count
    }

    fn write(&self, _buffer: UserBuffer) -> isize {
        Errno::EROFS.as_neg_isize()
    }

    fn size(&self) -> usize {
        self.bytes.len()
    }

    fn seek_to(&self, position: isize) -> isize {
        if position < 0 {
            return Errno::EINVAL.as_neg_isize();
        }
        *self.offset.lock() = position as usize;
        position
    }

    fn seek(&self, delta: isize) -> isize {
        let offset = *self.offset.lock() as isize;
        offset
            .checked_add(delta)
            .map_or(Errno::EOVERFLOW.as_neg_isize(), |position| self.seek_to(position))
    }

    fn set_len(&self, _len: usize) -> isize {
        Errno::EROFS.as_neg_isize()
    }
}

pub(in crate::fs) struct ProcVfs {
    fs_id: usize,
    root: Arc<Dentry>,
}

impl ProcVfs {
    pub(in crate::fs) fn new() -> Arc<Self> {
        let fs_id = page_cache::new_fs_id();
        let root_inode: Arc<dyn Inode> = Arc::new(StaticRootInode {
            ino: 99,
            dev: fs_id as u64,
            mode: 0o555,
        });
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs_weak: Weak<dyn FileSystem> = weak.clone();
            Self {
                fs_id,
                root: Dentry::new_root(fs_weak, root_inode),
            }
        })
    }
}

impl FileSystem for ProcVfs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }
    fn fs_type(&self) -> &'static str {
        "proc"
    }
    fn magic(&self) -> u64 {
        PROC_MAGIC
    }
    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }
    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(PROC_MAGIC))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl KernelFs for ProcVfs {
    fn root_ino(&self) -> u32 {
        99
    }
    fn is_virtual_namespace(&self) -> bool {
        true
    }

    fn path_is_directory(&self, rel: &str) -> SysResult<bool> {
        let proc_path = proc_rel_path(rel);
        if procfs::is_directory(&proc_path) {
            return Ok(true);
        }
        if procfs::symlink_target(&proc_path).is_some()
            || procfs::process_file_exists(&proc_path)
            || PROC_FILES.contains(&rel)
        {
            return Ok(false);
        }
        Err(Errno::ENOENT)
    }

    fn working_directory(&self, full: &str, rel: &str) -> SysResult<DirectoryIdentity> {
        require_parent_directories(full)?;
        procfs::directory_identity(&proc_rel_path(rel)).ok_or_else(|| {
            if path_is_directory(full).unwrap_or(false) {
                Errno::ENOENT
            } else if exists(full) {
                Errno::ENOTDIR
            } else {
                Errno::ENOENT
            }
        })
    }

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        _permissions: u16,
        status: u32,
    ) -> SysResult<Arc<dyn File + Send + Sync>> {
        let create = flags.contains(OpenFlags::CREAT);
        let exclusive = flags.contains(OpenFlags::CREAT | OpenFlags::EXCL);
        let directory = flags.contains(OpenFlags::DIRECTORY);
        let proc_path = proc_rel_path(rel);
        if let Some(identity) = procfs::directory_identity(&proc_path) {
            return open_directory(full, flags, identity, status);
        }
        if let Some(v) = virtual_file(&proc_path) {
            if exclusive || directory {
                return Err(if exclusive { Errno::EEXIST } else { Errno::ENOTDIR });
            }
            if flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR | OpenFlags::TRUNC) {
                return Err(Errno::EROFS);
            }
            return Ok(Arc::new(ProcSnapshot::new(v)));
        }
        require_parent_directories(full)?;
        Err(if create { Errno::EROFS } else { Errno::ENOENT })
    }

    fn find_symlink(&self, rel: &str) -> SysResult<Option<Arc<dyn File + Send + Sync>>> {
        if let Some(target) = procfs::symlink_target(&proc_rel_path(rel)) {
            return Ok(Some(Arc::new(Symlink::new(target, None, None))));
        }
        Ok(None)
    }

    fn symlink(&self, _full: &str, rel: &str, _target: Vec<u8>) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn mkdir(&self, _full: &str, rel: &str, _permissions: u16) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn mknod(&self, _full: &str, rel: &str, _mode: u16, _rdev: (u32, u32)) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn unlink(&self, _full: &str, _rel: &str, remove_directory: bool) -> SysResult<()> {
        Err(if remove_directory { Errno::ENOTDIR } else { Errno::EROFS })
    }

    fn list_dir(&self, _full: &str, rel: &str) -> Vec<(String, u32, u8)> {
        procfs::entries(&proc_rel_path(rel)).unwrap_or_default()
    }

    fn path_mode_owner(&self, rel: &str) -> SysResult<(u16, u32, u32)> {
        let proc_path = proc_rel_path(rel);
        if procfs::is_directory(&proc_path) {
            return Ok((0o40555, 0, 0));
        }
        if procfs::symlink_target(&proc_path).is_some() {
            return Ok((0o120777, 0, 0));
        }
        if procfs::process_file_exists(&proc_path) || PROC_FILES.contains(&rel) {
            return Ok((0o100444, 0, 0));
        }
        Err(Errno::ENOENT)
    }

    fn mutate_path_meta(
        &self,
        _full: &str,
        rel: &str,
        _update: &mut MetaUpdater<'_>,
    ) -> SysResult<()> {
        let _ = self.path_mode_owner(rel)?;
        Err(Errno::EROFS)
    }

    fn virtual_file_bytes(&self, rel: &str) -> Option<Vec<u8>> {
        virtual_file_for_proc_path(&proc_rel_path(rel))
    }
}

pub(in crate::fs) struct ProcFsType;

impl FileSystemType for ProcFsType {
    fn name(&self) -> &'static str {
        "proc"
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        _flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(MountedKernelFs::new(ProcVfs::new()))
    }
}

// ============================================================================
// 2. DevVfs
// ============================================================================

pub(in crate::fs) struct DevVfs {
    fs_id: usize,
    root: Arc<Dentry>,
}

impl DevVfs {
    pub(in crate::fs) fn new() -> Arc<Self> {
        let fs_id = page_cache::new_fs_id();
        let root_inode: Arc<dyn Inode> = Arc::new(StaticRootInode {
            ino: 300,
            dev: DEV_DEVICE,
            mode: 0o755,
        });
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs_weak: Weak<dyn FileSystem> = weak.clone();
            Self {
                fs_id,
                root: Dentry::new_root(fs_weak, root_inode),
            }
        })
    }
}

impl FileSystem for DevVfs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }
    fn fs_type(&self) -> &'static str {
        "devtmpfs"
    }
    fn magic(&self) -> u64 {
        TMPFS_MAGIC
    }
    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }
    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(TMPFS_MAGIC))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl KernelFs for DevVfs {
    fn root_ino(&self) -> u32 {
        300
    }
    fn is_virtual_namespace(&self) -> bool {
        true
    }

    fn path_is_directory(&self, rel: &str) -> SysResult<bool> {
        if dev_dir_exists(rel) {
            return Ok(true);
        }
        if dev_file_exists(rel) {
            return Ok(false);
        }
        Err(Errno::ENOENT)
    }

    fn working_directory(&self, full: &str, _rel: &str) -> SysResult<DirectoryIdentity> {
        require_directory(full)?;
        Ok(DirectoryIdentity::Permanent)
    }

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        _permissions: u16,
        status: u32,
    ) -> SysResult<Arc<dyn File + Send + Sync>> {
        let create = flags.contains(OpenFlags::CREAT);
        let exclusive = flags.contains(OpenFlags::CREAT | OpenFlags::EXCL);
        let directory = flags.contains(OpenFlags::DIRECTORY);
        if dev_dir_exists(rel) {
            return open_directory(full, flags, DirectoryIdentity::Permanent, status);
        }
        if let Some(device) = open_dev_file(rel, flags) {
            if exclusive || directory {
                return Err(if exclusive { Errno::EEXIST } else { Errno::ENOTDIR });
            }
            return Ok(device);
        }
        require_parent_directories(full)?;
        Err(if create { Errno::EROFS } else { Errno::ENOENT })
    }

    fn symlink(&self, _full: &str, rel: &str, _target: Vec<u8>) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn mkdir(&self, _full: &str, rel: &str, _permissions: u16) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn mknod(&self, _full: &str, rel: &str, _mode: u16, _rdev: (u32, u32)) -> SysResult<()> {
        Err(if rel.is_empty() { Errno::EEXIST } else { Errno::EROFS })
    }

    fn unlink(&self, _full: &str, _rel: &str, remove_directory: bool) -> SysResult<()> {
        Err(if remove_directory { Errno::ENOTDIR } else { Errno::EROFS })
    }

    fn list_dir(&self, _full: &str, rel: &str) -> Vec<(String, u32, u8)> {
        list_dev_dir(rel)
    }

    fn path_mode_owner(&self, rel: &str) -> SysResult<(u16, u32, u32)> {
        if dev_dir_exists(rel) {
            return Ok((0o40755, 0, 0));
        }
        if dev_file_exists(rel) {
            return Ok((0o20666, 0, 0));
        }
        Err(Errno::ENOENT)
    }

    fn mutate_path_meta(
        &self,
        _full: &str,
        rel: &str,
        _update: &mut MetaUpdater<'_>,
    ) -> SysResult<()> {
        let _ = self.path_mode_owner(rel)?;
        Err(Errno::EROFS)
    }
}

pub(in crate::fs) struct DevFsType;

impl FileSystemType for DevFsType {
    fn name(&self) -> &'static str {
        "devtmpfs"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["devfs"]
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        _flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(MountedKernelFs::new(DevVfs::new()))
    }
}

