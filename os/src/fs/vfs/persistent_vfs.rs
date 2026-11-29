use super::{KernelFs, MetaUpdater, MountedKernelFs, StaticRootInode};
use crate::fs::directory::DirectoryIdentity;
use crate::fs::executable::Executable;
use crate::fs::file::File;
use crate::fs::mount::has_descendant_mount;
use crate::fs::page_cache;
use crate::fs::persistent::{self, PersistentFs};
use crate::fs::OpenFlags;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{Dentry, FileSystem, FileSystemType, Inode, MountFlags};

// ============================================================================
// 4. PersistentVfs (EasyFS on secondary VirtIO disk)
// ============================================================================

pub(in crate::fs) struct PersistentVfs {
    fs_id: usize,
    inner: Arc<PersistentFs>,
    root: Arc<Dentry>,
}

impl PersistentVfs {
    fn mount_inner(source: &str, flags: MountFlags) -> SysResult<Arc<Self>> {
        let inner = PersistentFs::mount(source, flags.bits() as usize)
            .map_err(|e| Errno::from_ret(e).err().unwrap_or(Errno::EIO))?;
        let fs_id = page_cache::new_fs_id();
        let root_inode: Arc<dyn Inode> = Arc::new(StaticRootInode {
            ino: u64::from(inner.root_ino()),
            dev: inner.dev(),
            mode: 0o755,
        });
        Ok(Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs_weak: Weak<dyn FileSystem> = weak.clone();
            Self {
                fs_id,
                inner,
                root: Dentry::new_root(fs_weak, root_inode),
            }
        }))
    }
}

impl FileSystem for PersistentVfs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }
    fn fs_type(&self) -> &'static str {
        "easyfs"
    }
    fn magic(&self) -> u64 {
        persistent::MAGIC
    }
    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }
    fn statfs(&self) -> SysResult<StatFs> {
        let usage = self.inner.space_usage();
        Ok(StatFs {
            f_type: persistent::MAGIC as i64,
            f_bsize: easy_fs::BLOCK_SZ as i64,
            f_blocks: u64::from(usage.blocks),
            f_bfree: u64::from(usage.free_blocks),
            f_bavail: u64::from(usage.free_blocks),
            f_files: u64::from(usage.inodes),
            f_ffree: u64::from(usage.free_inodes),
            f_namelen: 27,
            f_frsize: easy_fs::BLOCK_SZ as i64,
            ..StatFs::default()
        })
    }
    fn sync(&self) -> SysResult<()> {
        self.inner
            .sync()
            .map_err(|e| Errno::from_ret(e).err().unwrap_or(Errno::EIO))
    }
    fn is_read_only(&self) -> bool {
        self.inner.readonly()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl KernelFs for PersistentVfs {
    fn dev_id(&self) -> Option<u64> {
        Some(self.inner.dev())
    }
    fn root_ino(&self) -> u32 {
        self.inner.root_ino()
    }
    fn disallow_force_umount(&self) -> bool {
        true
    }
    fn space_usage(&self) -> Option<(easy_fs::SpaceUsage, bool)> {
        Some((self.inner.space_usage(), self.inner.readonly()))
    }

    fn path_is_directory(&self, rel: &str) -> Result<bool, isize> {
        self.inner.is_directory(rel)
    }

    fn working_directory(&self, full: &str, rel: &str) -> Result<DirectoryIdentity, isize> {
        self.inner.directory(rel, full)
    }

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        _permissions: u16,
        _status: u32,
    ) -> Result<Arc<dyn File + Send + Sync>, isize> {
        self.inner.open(rel, full, flags)
    }

    fn open_executable(&self, full: &str, rel: &str) -> Result<Executable, isize> {
        self.inner.executable(rel, full).map(Executable::Persistent)
    }

    fn symlink(&self, _full: &str, _rel: &str, _target: Vec<u8>) -> Result<(), isize> {
        Err(-95)
    }

    fn mkdir(&self, _full: &str, rel: &str, _permissions: u16) -> Result<(), isize> {
        self.inner.mkdir(rel)
    }

    fn mknod(&self, _full: &str, _rel: &str, _mode: u16, _rdev: (u32, u32)) -> Result<(), isize> {
        Err(-95)
    }

    fn link(&self, _old_full: &str, _old_rel: &str, _new_full: &str, _new_rel: &str) -> Result<(), isize> {
        Err(-95)
    }

    fn unlink(&self, _full: &str, rel: &str, remove_directory: bool) -> Result<(), isize> {
        self.inner.unlink(rel, remove_directory)
    }

    fn rename(
        &self,
        old_full: &str,
        old_rel: &str,
        new_full: &str,
        new_rel: &str,
        _is_directory: bool,
        no_replace: bool,
    ) -> Result<(), isize> {
        if has_descendant_mount(old_full) || has_descendant_mount(new_full) {
            return Err(-16);
        }
        self.inner
            .rename(old_rel, new_rel, old_full, new_full, no_replace)
    }

    fn list_dir(&self, _full: &str, rel: &str) -> Vec<(String, u32, u8)> {
        self.inner.entries(rel)
    }

    fn path_mode_owner(&self, rel: &str) -> Result<(u16, u32, u32), isize> {
        self.inner
            .is_directory(rel)
            .map(|d| (if d { 0o40755 } else { 0o100644 }, 0, 0))
    }

    fn mutate_path_meta(
        &self,
        _full: &str,
        rel: &str,
        update: &mut MetaUpdater<'_>,
    ) -> Result<(), isize> {
        let is_dir = self.inner.is_directory(rel)?;
        if self.inner.readonly() {
            return Err(-30);
        }
        let _ = update(if is_dir { 0o40755 } else { 0o100644 }, 0, 0)?;
        Ok(())
    }
}

pub(in crate::fs) struct PersistentFsType;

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
        _dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(MountedKernelFs::new(PersistentVfs::mount_inner(
            source, flags,
        )?))
    }
}

