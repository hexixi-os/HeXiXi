use super::super::{open_directory_dentry, open_regular};
use super::{directory_entry, Ext4Fs, Ext4Storage, Inode as DiskInode, EXT4_MAGIC};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::any::Any;
use hx_abi::{Errno, OpenFlags, StatFs, SysResult};
use hx_vfs_core::{
    CacheAccess, Dentry, DirEntry, FileSystem, FileType, Inode, InodeMeta, OpenFile, PageCacheView,
};

use super::super::page_cache::InodePageCache;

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
        Ok(self.stat)
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) struct Ext4Inode {
    storage: Arc<Ext4Storage>,
    inode: DiskInode,
    cache: Option<Arc<dyn PageCacheView>>,
}

impl Ext4Inode {
    pub(super) fn new(storage: Arc<Ext4Storage>, inode: DiskInode) -> Arc<Self> {
        let cache = storage.page_cache(&inode);
        Arc::new(Self {
            storage,
            inode,
            cache,
        })
    }
}

impl Ext4Fs {
    pub(in crate::fs) fn open_inode(&self, inode: DiskInode) -> Arc<Ext4Inode> {
        Ext4Inode::new(Arc::clone(&self.storage), inode)
    }

}

impl Ext4Storage {
    fn page_cache(self: &Arc<Self>, inode: &DiskInode) -> Option<Arc<dyn PageCacheView>> {
        inode.is_file().then(|| {
            let backing = Arc::clone(self);
            let raw = inode.clone();
            Arc::new(InodePageCache::new(
                self.id,
                inode.ino,
                move |page_idx, buf| {
                    backing.load_raw_page(&raw, page_idx, buf);
                },
            )) as Arc<dyn PageCacheView>
        })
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
        u64::from(self.inode.ino)
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(self.inode.metadata(self.storage.id as u64))
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        if !self.inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let child = self
            .storage
            .lookup_child(&self.inode, name)
            .ok_or(Errno::ENOENT)?;
        Ok(Self::new(Arc::clone(&self.storage), child))
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        if !self.inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        Ok(self
            .storage
            .directory_entries(&self.inode)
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
        if !self.inode.is_symlink() {
            return Err(Errno::EINVAL);
        }
        self.storage.read_symlink(&self.inode)
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        self.cache.clone()
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        self.read_with_hint(offset, buf, CacheAccess::read())
    }

    fn read_with_hint(&self, offset: usize, buf: &mut [u8], access: CacheAccess) -> SysResult<usize> {
        if self.inode.is_dir() {
            return Err(Errno::EISDIR);
        }
        Ok(self.storage.read_cached_at(&self.inode, offset as u64, buf, access))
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
        if self.inode.is_dir() {
            return open_directory_dentry(self, dentry, flags);
        }
        let (_, writable) = flags.read_write()?;
        if writable || flags.contains(OpenFlags::TRUNC) {
            return Err(Errno::EROFS);
        }
        if flags.contains(OpenFlags::DIRECTORY) {
            return Err(Errno::ENOTDIR);
        }
        if self.inode.is_symlink() {
            return Err(Errno::ELOOP);
        }
        open_regular(self, dentry, flags)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
