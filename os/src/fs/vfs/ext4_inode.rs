use hx_sync::SleepMutex;
use crate::fs::ext4::{self, Ext4Fs};
use crate::fs::page_cache::InodePageCache;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, OpenFlags, SeekFrom, SysResult};
use hx_sync::IrqSpinLock;
use hx_vfs_core::{Dentry, DirEntry, FileType, Inode, InodeMeta, OpenFile, PageCacheView};


/// Read-only EXT4 inode implementing [`hx_vfs_core::Inode`] and exposing the unified
/// [`PageCacheView`] (`os/src/fs/page_cache.rs`).
pub struct Ext4VfsInode {
    fs: Arc<Ext4Fs>,
    inode: ext4::Inode,
    cache: Option<Arc<dyn PageCacheView>>,
}

impl Ext4VfsInode {
    pub fn new(fs: Arc<Ext4Fs>, inode: ext4::Inode) -> Arc<Self> {
        let cache = if inode.is_file() {
            let fs_clone = Arc::clone(&fs);
            let inode_clone = inode.clone();
            let view = InodePageCache::new(fs.fs_id(), inode.ino, move |page_idx, buf| {
                fs_clone.load_raw_page(&inode_clone, page_idx, buf);
            });
            Some(Arc::new(view) as Arc<dyn PageCacheView>)
        } else {
            None
        };
        Arc::new(Self { fs, inode, cache })
    }
}

impl Inode for Ext4VfsInode {
    fn ino(&self) -> u64 {
        u64::from(self.inode.ino)
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        let kind = FileType::from_mode(self.inode.mode).unwrap_or(FileType::Regular);
        let mut meta = InodeMeta::new(
            u64::from(self.inode.ino),
            self.fs.fs_id() as u64,
            kind,
            self.inode.mode & 0o7777,
        );
        meta.uid = self.inode.uid;
        meta.gid = self.inode.gid;
        meta.size = self.inode.size;
        meta.nlink = u32::from(self.inode.link_count).max(1);
        Ok(meta)
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        if !self.inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        for (entry_name, ino, _) in self.fs.list_dir(&self.inode) {
            if entry_name == name {
                let child = self.fs.inode(ino).ok_or(Errno::ENOENT)?;
                return Ok(Ext4VfsInode::new(Arc::clone(&self.fs), child));
            }
        }
        Err(Errno::ENOENT)
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        if !self.inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        Ok(self
            .fs
            .list_dir(&self.inode)
            .into_iter()
            .skip(offset)
            .map(|(name, ino, ft)| {
                let kind = match ft {
                    2 => FileType::Directory,
                    3 => FileType::CharDevice,
                    4 => FileType::BlockDevice,
                    5 => FileType::Fifo,
                    6 => FileType::Socket,
                    7 => FileType::Symlink,
                    _ => FileType::Regular,
                };
                DirEntry {
                    name,
                    ino: u64::from(ino),
                    kind,
                }
            })
            .collect())
    }

    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> {
        self.cache.clone()
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        if self.inode.is_dir() {
            return Err(Errno::EISDIR);
        }
        Ok(self.fs.read_cached_at(&self.inode, offset as u64, buf, None))
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        let (_, writable) = flags.read_write()?;
        if writable {
            return Err(Errno::EROFS);
        }
        Ok(Arc::new(Ext4VfsOpenFile {
            dentry,
            inode: self,
            flags: IrqSpinLock::new(
                flags & !(OpenFlags::CLOEXEC | OpenFlags::CREAT | OpenFlags::EXCL | OpenFlags::NOCTTY | OpenFlags::TRUNC),
            ),
            offset: SleepMutex::new(0),
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Ext4VfsOpenFile {
    dentry: Option<Arc<Dentry>>,
    inode: Arc<Ext4VfsInode>,
    flags: IrqSpinLock<OpenFlags>,
    offset: SleepMutex<usize>,
}

impl OpenFile for Ext4VfsOpenFile {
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
        let mutable = OpenFlags::APPEND | OpenFlags::NONBLOCK | OpenFlags::ASYNC
            | OpenFlags::DIRECT | OpenFlags::NOATIME;
        let mut current = self.flags.lock();
        *current = (*current & !mutable) | (flags & mutable);
        Ok(())
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        let mut off = self.offset.lock();
        let n = self.inode.read_at(*off, buf)?;
        *off += n;
        Ok(n)
    }

    fn write(&self, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EROFS)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        self.inode.read_at(offset, buf)
    }

    fn seek(&self, pos: SeekFrom) -> SysResult<usize> {
        let size = self.inode.inode.size as i64;
        let mut off = self.offset.lock();
        let target = match pos {
            SeekFrom::Start(v) => v as i64,
            SeekFrom::Current(d) => (*off as i64).checked_add(d).ok_or(Errno::EOVERFLOW)?,
            SeekFrom::End(d) => size.checked_add(d).ok_or(Errno::EOVERFLOW)?,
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

