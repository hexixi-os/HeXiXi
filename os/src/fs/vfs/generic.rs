use super::{open_directory, KernelFs, MetaUpdater};
use crate::fs::directory::DirectoryIdentity;
use crate::fs::executable::Executable;
use crate::fs::file::{File, VfsOpenFile};
use crate::fs::symlink::Symlink;
use crate::fs::OpenFlags;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, StatFs, SysResult};
use hx_vfs_core::{Dentry, FileSystem, FileType, MetaPatch};

// ============================================================================
// 6. GenericVfsFs — Plug-and-play adapter for any pure `hx_vfs_core::FileSystem`
//    (enables zero-invasive PR-30 writable EXT4 & third-party VFS plugins)
// ============================================================================

pub(super) struct GenericVfsFs(pub(super) Arc<dyn FileSystem>);

impl GenericVfsFs {
    fn resolve_dentry(&self, rel: &str, follow_final: bool) -> SysResult<Arc<Dentry>> {
        let root = self.0.root_dentry();
        if rel.is_empty() {
            return Ok(root);
        }
        hx_vfs_core::resolve_path(&root, &root, rel, follow_final)
    }

    fn resolve_parent_dentry(&self, rel: &str) -> SysResult<(Arc<Dentry>, String)> {
        let root = self.0.root_dentry();
        hx_vfs_core::resolve_parent(&root, &root, rel)
    }
}

impl FileSystem for GenericVfsFs {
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
        self.0.as_any()
    }
}

impl KernelFs for GenericVfsFs {
    fn dev_id(&self) -> Option<u64> {
        self.0
            .root_dentry()
            .inode()
            .and_then(|inode| inode.metadata().ok())
            .map(|m| m.dev)
    }

    fn root_ino(&self) -> u32 {
        self.0
            .root_dentry()
            .inode()
            .map_or(1, |inode| inode.ino() as u32)
    }

    fn path_is_directory(&self, rel: &str) -> SysResult<bool> {
        let dentry = self.resolve_dentry(rel, false)?;
        let inode = dentry.inode().ok_or(Errno::ENOENT)?;
        let meta = inode.metadata()?;
        Ok(meta.kind == FileType::Directory)
    }

    fn working_directory(&self, full: &str, rel: &str) -> SysResult<DirectoryIdentity> {
        if !self.path_is_directory(rel)? {
            return Err(Errno::ENOTDIR);
        }
        let _ = full;
        Ok(DirectoryIdentity::Permanent)
    }

    fn open_file(
        &self,
        full: &str,
        rel: &str,
        flags: OpenFlags,
        permissions: u16,
        status: u32,
    ) -> SysResult<Arc<dyn File + Send + Sync>> {
        let create = flags.contains(OpenFlags::CREAT);
        let exclusive = flags.contains(OpenFlags::CREAT | OpenFlags::EXCL);
        let directory = flags.contains(OpenFlags::DIRECTORY);

        let dentry = match self.resolve_dentry(rel, false) {
            Ok(_) if exclusive => return Err(Errno::EEXIST),
            Ok(d) => d,
            Err(Errno::ENOENT) if create && !directory => {
                let (parent, name) = self.resolve_parent_dentry(rel)?;
                parent
                    .create_child(&name, FileType::Regular, permissions)
                    ?
            }
            Err(e) => return Err(e),
        };
        let inode = dentry.inode().ok_or(Errno::ENOENT)?;
        let meta = inode.metadata()?;
        if meta.kind == FileType::Directory {
            return open_directory(full, flags, DirectoryIdentity::Permanent, status);
        }
        if directory {
            return Err(Errno::ENOTDIR);
        }
        if meta.kind == FileType::Symlink {
            return Err(Errno::ELOOP);
        }
        let opened = inode
            .open(Some(dentry), flags)
            ?;
        Ok(Arc::new(VfsOpenFile::new(opened)))
    }

    fn open_executable(&self, _full: &str, rel: &str) -> SysResult<Executable> {
        let dentry = self.resolve_dentry(rel, true)?;
        let inode = dentry.inode().ok_or(Errno::ENOENT)?;
        let meta = inode.metadata()?;
        if meta.kind != FileType::Regular {
            return Err(Errno::EACCES);
        }
        let mut data = alloc::vec![0u8; meta.size as usize];
        let mut off = 0usize;
        while off < data.len() {
            let n = inode
                .read_at(off, &mut data[off..])
                ?;
            if n == 0 {
                break;
            }
            off += n;
        }
        data.truncate(off);
        Ok(Executable::Snapshot(data))
    }

    fn find_symlink(&self, rel: &str) -> SysResult<Option<Arc<dyn File + Send + Sync>>> {
        let Ok(dentry) = self.resolve_dentry(rel, false) else {
            return Ok(None);
        };
        let Some(inode) = dentry.inode() else {
            return Ok(None);
        };
        let meta = inode.metadata()?;
        if meta.kind == FileType::Symlink {
            let target = inode.readlink()?;
            return Ok(Some(Arc::new(Symlink::new(target.into_bytes(), None, None))));
        }
        Ok(None)
    }

    fn symlink(&self, _full: &str, rel: &str, target: Vec<u8>) -> SysResult<()> {
        let target_str = core::str::from_utf8(&target).map_err(|_| Errno::EINVAL)?;
        let (parent, name) = self.resolve_parent_dentry(rel)?;
        parent
            .symlink_child(&name, target_str)
            .map(|_| ())
    }

    fn mkdir(&self, _full: &str, rel: &str, permissions: u16) -> SysResult<()> {
        let (parent, name) = self.resolve_parent_dentry(rel)?;
        parent
            .create_child(&name, FileType::Directory, permissions)
            .map(|_| ())
    }

    fn link(&self, _old_full: &str, old_rel: &str, _new_full: &str, new_rel: &str) -> SysResult<()> {
        let target = self.resolve_dentry(old_rel, false)?;
        let (parent, name) = self.resolve_parent_dentry(new_rel)?;
        parent
            .link_child(&name, &target)
            .map(|_| ())
    }

    fn unlink(&self, _full: &str, rel: &str, remove_directory: bool) -> SysResult<()> {
        let (parent, name) = self.resolve_parent_dentry(rel)?;
        parent
            .unlink_child(&name, remove_directory)
    }

    fn rename(
        &self,
        _old_full: &str,
        old_rel: &str,
        _new_full: &str,
        new_rel: &str,
        _is_directory: bool,
        _no_replace: bool,
    ) -> SysResult<()> {
        let (old_parent, old_name) = self.resolve_parent_dentry(old_rel)?;
        let (new_parent, new_name) = self.resolve_parent_dentry(new_rel)?;
        old_parent
            .rename_child(&old_name, &new_parent, &new_name)
    }

    fn list_dir(&self, _full: &str, rel: &str) -> Vec<(String, u32, u8)> {
        let Ok(dentry) = self.resolve_dentry(rel, true) else {
            return Vec::new();
        };
        let Some(inode) = dentry.inode() else {
            return Vec::new();
        };
        inode
            .readdir(0)
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.name, e.ino as u32, e.kind.ext4_file_type()))
            .collect()
    }

    fn path_mode_owner(&self, rel: &str) -> SysResult<(u16, u32, u32)> {
        let dentry = self.resolve_dentry(rel, false)?;
        let inode = dentry.inode().ok_or(Errno::ENOENT)?;
        let meta = inode.metadata()?;
        Ok((meta.mode, meta.uid, meta.gid))
    }

    fn mutate_path_meta(
        &self,
        _full: &str,
        rel: &str,
        update: &mut MetaUpdater<'_>,
    ) -> SysResult<()> {
        let dentry = self.resolve_dentry(rel, false)?;
        let inode = dentry.inode().ok_or(Errno::ENOENT)?;
        let meta = inode.metadata()?;
        let (mode, uid, gid) = update(meta.mode, meta.uid, meta.gid)?;
        inode
            .set_metadata(MetaPatch {
                mode,
                uid,
                gid,
                ..MetaPatch::default()
            })
    }
}
