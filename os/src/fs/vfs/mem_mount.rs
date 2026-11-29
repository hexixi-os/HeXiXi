use super::{
    apply_overlay_entry_meta, default_statfs, open_directory, open_fifo_entry, open_overlay,
    open_special_entry, overlay_entry_mode_owner, KernelFs, MetaUpdater, MountedKernelFs,
    StaticRootInode,
};
use crate::fs::directory::DirectoryIdentity;
use crate::fs::executable::Executable;
use crate::fs::file::File;
use crate::fs::mount::{EXT4_MAGIC, MSDOS_MAGIC, TMPFS_MAGIC};
use crate::fs::overlay::{FifoStatFile, MemFs, OverlayEntry, SpecialFile};
use crate::fs::page_cache;
use crate::fs::path::{parent_inherited_gid_and_mode, require_directory, require_parent_directories};
use crate::fs::{exists, list_dir_path, path_is_directory, OpenFlags};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{Dentry, FileSystem, FileSystemType, Inode, MountFlags};

// ============================================================================
// 3. MemMountFs (tmpfs / ramfs / vfat / msdos / mountable ext4 fallback)
// ============================================================================

pub(in crate::fs) struct MemMountFs {
    fs_id: usize,
    fstype: &'static str,
    inner: Arc<MemFs>,
    root: Arc<Dentry>,
}

impl MemMountFs {
    pub(in crate::fs) fn new(fstype: &'static str, target: &str, magic: u64) -> SysResult<Arc<Self>> {
        let inner = MemFs::new_mountable(target, magic)
            .map_err(|e| Errno::from_ret(e).err().unwrap_or(Errno::ENOMEM))?;
        let fs_id = page_cache::new_fs_id();
        let root_inode: Arc<dyn Inode> = Arc::new(StaticRootInode {
            ino: u64::from(inner.root_ino()),
            dev: inner.dev(),
            mode: inner.root_dir().mode() & 0o7777,
        });
        Ok(Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs_weak: Weak<dyn FileSystem> = weak.clone();
            Self {
                fs_id,
                fstype,
                inner,
                root: Dentry::new_root(fs_weak, root_inode),
            }
        }))
    }
}

impl FileSystem for MemMountFs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }
    fn fs_type(&self) -> &'static str {
        self.fstype
    }
    fn magic(&self) -> u64 {
        self.inner.magic()
    }
    fn root_dentry(&self) -> Arc<Dentry> {
        Arc::clone(&self.root)
    }
    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(self.inner.magic()))
    }
    fn unmount(&self) -> SysResult<()> {
        self.inner.unmount();
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl KernelFs for MemMountFs {
    fn dev_id(&self) -> Option<u64> {
        Some(self.inner.dev())
    }

    fn root_ino(&self) -> u32 {
        self.inner.root_ino()
    }

    fn bind_mount_target(&self, target: &str) {
        self.inner.set_mount_prefix(target);
    }

    fn path_is_directory(&self, rel: &str) -> Result<bool, isize> {
        if rel.is_empty() {
            return Ok(true);
        }
        match self.inner.get(rel) {
            Some(
                OverlayEntry::File(_)
                | OverlayEntry::Symlink(_)
                | OverlayEntry::Fifo(_)
                | OverlayEntry::Special(_),
            ) => Ok(false),
            Some(OverlayEntry::Directory(_)) => Ok(true),
            Some(OverlayEntry::Whiteout) | None => Err(-2),
        }
    }

    fn working_directory(&self, full: &str, rel: &str) -> Result<DirectoryIdentity, isize> {
        require_directory(full)?;
        if rel.is_empty() {
            Ok(DirectoryIdentity::Upper(self.inner.root_dir()))
        } else {
            match self.inner.get(rel) {
                Some(OverlayEntry::Directory(dir)) => Ok(DirectoryIdentity::Upper(dir)),
                _ => Err(-20),
            }
        }
    }

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        permissions: u16,
        status: u32,
    ) -> Result<Arc<dyn File + Send + Sync>, isize> {
        let create = flags.contains(OpenFlags::CREATE);
        let exclusive = flags.contains(OpenFlags::CREATE | OpenFlags::EXCL);
        let directory = flags.contains(OpenFlags::DIRECTORY);
        if rel.is_empty() {
            return open_directory(
                full,
                flags,
                DirectoryIdentity::Upper(self.inner.root_dir()),
                status,
            );
        }
        match self.inner.get(rel) {
            Some(OverlayEntry::Directory(identity)) => {
                open_directory(full, flags, DirectoryIdentity::Upper(identity), status)
            }
            Some(OverlayEntry::File(data)) => {
                if exclusive || directory {
                    return Err(if exclusive { -17 } else { -20 });
                }
                open_overlay(data, flags, status)
            }
            Some(OverlayEntry::Fifo(fifo)) => {
                open_fifo_entry(fifo, flags, status, exclusive, directory)
            }
            Some(OverlayEntry::Special(spec)) => {
                open_special_entry(spec, flags, status, exclusive, directory)
            }
            Some(OverlayEntry::Symlink(_)) => Err(if exclusive { -17 } else { -40 }),
            Some(OverlayEntry::Whiteout) | None => {
                require_parent_directories(full)?;
                if !create || directory {
                    return Err(-2);
                }
                let (perms, gid_ovr) = parent_inherited_gid_and_mode(full, permissions, false);
                open_overlay(self.inner.create_with_gid(rel, None, perms, gid_ovr)?, flags, status)
            }
        }
    }

    fn open_for_stat(&self, full: &str, rel: &str) -> Result<Arc<dyn File + Send + Sync>, isize> {
        if !rel.is_empty() {
            match self.inner.get(rel) {
                Some(OverlayEntry::Fifo(fifo)) => return Ok(Arc::new(FifoStatFile(fifo))),
                Some(OverlayEntry::Special(spec)) => {
                    return Ok(Arc::new(SpecialFile::new(spec, false, false, 0)));
                }
                _ => {}
            }
        }
        self.open_file(full, rel, OpenFlags::RDONLY, 0o644, 0)
    }

    fn open_tmpfile(
        &self,
        permissions: u16,
        flags: OpenFlags,
        status: u32,
    ) -> Result<Arc<dyn File + Send + Sync>, isize> {
        open_overlay(self.inner.new_file(None, false, permissions)?, flags, status)
    }

    fn open_executable(&self, _full: &str, rel: &str) -> Result<Executable, isize> {
        if rel.is_empty() {
            return Err(-13);
        }
        match self.inner.get(rel) {
            Some(OverlayEntry::File(data)) => {
                data.exclusive_access().snapshot().map(Executable::Overlay)
            }
            Some(OverlayEntry::Directory(_) | OverlayEntry::Fifo(_) | OverlayEntry::Special(_)) => {
                Err(-13)
            }
            Some(OverlayEntry::Symlink(_)) => Err(-40),
            Some(OverlayEntry::Whiteout) | None => Err(-2),
        }
    }

    fn find_symlink(&self, rel: &str) -> Result<Option<Arc<dyn File + Send + Sync>>, isize> {
        if rel.is_empty() {
            return Ok(None);
        }
        Ok(match self.inner.get(rel) {
            Some(OverlayEntry::Symlink(link)) => Some(link),
            _ => None,
        })
    }

    fn symlink(&self, full: &str, rel: &str, target: Vec<u8>) -> Result<(), isize> {
        if rel.is_empty() {
            return Err(-17);
        }
        require_parent_directories(full)?;
        if exists(full) {
            return Err(-17);
        }
        self.inner.symlink(rel, target)
    }

    fn mkdir(&self, full: &str, rel: &str, permissions: u16) -> Result<(), isize> {
        if rel.is_empty() {
            return Err(-17);
        }
        require_parent_directories(full)?;
        if exists(full) {
            return Err(-17);
        }
        let (perms, gid_ovr) = parent_inherited_gid_and_mode(full, permissions, true);
        self.inner.mkdir_with_gid(rel, perms, gid_ovr)
    }

    fn mknod(&self, full: &str, rel: &str, mode: u16, rdev: (u32, u32)) -> Result<(), isize> {
        if rel.is_empty() {
            return Err(-17);
        }
        require_parent_directories(full)?;
        if exists(full) {
            return Err(-17);
        }
        let ftype = mode & 0o170000;
        let (perms, gid_ovr) = parent_inherited_gid_and_mode(full, mode & 0o7777, false);
        self.inner.mknod(rel, ftype | perms, rdev, gid_ovr)
    }

    fn link(&self, _old_full: &str, old_rel: &str, _new_full: &str, new_rel: &str) -> Result<(), isize> {
        let entry = self.inner.get(old_rel).ok_or(-2isize)?;
        if matches!(entry, OverlayEntry::Directory(_)) {
            return Err(-1); // EPERM
        }
        self.inner.link_entry(new_rel, entry)
    }

    fn unlink(&self, full: &str, rel: &str, remove_directory: bool) -> Result<(), isize> {
        require_parent_directories(full)?;
        let is_directory = path_is_directory(full)?;
        match (is_directory, remove_directory) {
            (true, false) => return Err(-21),
            (false, true) => return Err(-20),
            (true, true) => {
                if list_dir_path(full)
                    .iter()
                    .any(|(child, _, _)| child != "." && child != "..")
                {
                    return Err(-39);
                }
            }
            (false, false) => {}
        }
        self.inner.unlink(rel, false, is_directory)
    }

    fn rename(
        &self,
        _old_full: &str,
        old_rel: &str,
        _new_full: &str,
        new_rel: &str,
        _is_directory: bool,
        _no_replace: bool,
    ) -> Result<(), isize> {
        let source = self.inner.get(old_rel).ok_or(-2isize)?;
        if let (OverlayEntry::Symlink(source_link), Some(OverlayEntry::Symlink(target_link))) =
            (&source, self.inner.get(new_rel))
        {
            if Arc::ptr_eq(source_link, &target_link) {
                return Ok(());
            }
        }
        self.inner.rename(old_rel, new_rel, source, false)
    }

    fn list_dir(&self, _full: &str, rel: &str) -> Vec<(String, u32, u8)> {
        let valid = rel.is_empty() || matches!(self.inner.get(rel), Some(OverlayEntry::Directory(_)));
        if !valid {
            return Vec::new();
        }
        let root_ino = self.inner.root_ino();
        let mut entries = alloc::vec![
            (String::from("."), root_ino, 2),
            (String::from(".."), 1, 2),
        ];
        entries.extend(self.inner.children(rel).into_iter().filter_map(|(child, entry)| {
            entry.dirent().map(|(ino, file_type)| (child, ino, file_type))
        }));
        entries
    }

    fn path_mode_owner(&self, rel: &str) -> Result<(u16, u32, u32), isize> {
        if rel.is_empty() {
            let dir = self.inner.root_dir();
            let (u, g) = dir.owner();
            return Ok((dir.mode(), u, g));
        }
        match self.inner.get(rel) {
            Some(entry) => overlay_entry_mode_owner(&entry),
            None => Err(-2),
        }
    }

    fn mutate_path_meta(
        &self,
        _full: &str,
        rel: &str,
        update: &mut MetaUpdater<'_>,
    ) -> Result<(), isize> {
        if rel.is_empty() {
            let dir = self.inner.root_dir();
            let (u, g) = dir.owner();
            let (m, nu, ng) = update(dir.mode(), u, g)?;
            if let Some(perm) = m {
                dir.set_mode(perm);
            }
            dir.set_owner(nu, ng);
            return Ok(());
        }
        match self.inner.get(rel) {
            Some(entry) => apply_overlay_entry_meta(&entry, update),
            None => Err(-2),
        }
    }
}

pub(in crate::fs) struct MemFsType {
    name: &'static str,
    aliases: &'static [&'static str],
    magic: u64,
    requires_dev: bool,
}

impl MemFsType {
    pub(in crate::fs) const fn tmpfs() -> Self {
        Self {
            name: "tmpfs",
            aliases: &["ramfs"],
            magic: TMPFS_MAGIC,
            requires_dev: false,
        }
    }

    pub(in crate::fs) const fn vfat() -> Self {
        Self {
            name: "vfat",
            aliases: &["msdos"],
            magic: MSDOS_MAGIC,
            requires_dev: true,
        }
    }

    pub(in crate::fs) const fn ext4() -> Self {
        Self {
            name: "ext4",
            aliases: &["ext2"],
            magic: EXT4_MAGIC,
            requires_dev: true,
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
        self.requires_dev
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        _flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(MountedKernelFs::new(MemMountFs::new(
            self.name, "", self.magic,
        )?))
    }
}

