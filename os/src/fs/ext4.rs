//! 极简 EXT4 只读实现（目标：读取官方评测盘根目录里的测试脚本与 ELF）
//!
//! 目前支持：超级块、连续布局的块组描述符、inode、extent 树和目录项遍历。

use hx_abi::{Errno, StatFs, SysResult};
use super::page_cache::{self, FilePageKey};
use hx_vfs_core::CacheAccess;
use crate::config::PAGE_SIZE;
use crate::drivers::block::BLOCK_DEVICE;
use crate::mm::{FrameTracker, PhysPageNumExt};
use crate::sync::IrqSpinLock;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{Dentry, DirEntry, FileSystem, FileType};

#[path = "ext4/native.rs"]
mod native;
pub(super) use native::Ext4Inode;

pub const EXT4_MAGIC: u16 = 0xEF53;
const EXTENT_MAGIC: u16 = 0xF30A;
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const SECTOR_SIZE: usize = 512;
const LOOKUP_CACHE_CAPACITY: usize = 512;
const DIRECTORY_CACHE_CAPACITY: usize = 16;
const DIRECTORY_CACHE_MAX_BYTES: u64 = 512 * 1024;
static SECTORS_READ: AtomicUsize = AtomicUsize::new(0);

type DirectoryEntry = (String, u32, u8);

pub(super) fn directory_entry((name, ino, kind): (String, u32, u8)) -> DirEntry {
    DirEntry {
        name,
        ino: u64::from(ino),
        kind: match kind {
            2 => FileType::Directory,
            3 => FileType::CharDevice,
            4 => FileType::BlockDevice,
            5 => FileType::Fifo,
            6 => FileType::Socket,
            7 => FileType::Symlink,
            _ => FileType::Regular,
        },
    }
}

pub(super) fn read_only_xattr(
    name: &str,
    set_val: Option<(&[u8], usize)>,
    remove: bool,
) -> SysResult<Vec<u8>> {
    if set_val.is_some() || remove {
        Err(Errno::EOPNOTSUPP)
    } else if name.is_empty() {
        Ok(Vec::new())
    } else {
        Err(Errno::ENODATA)
    }
}

pub(crate) fn sectors_read() -> usize {
    SECTORS_READ.load(Ordering::Relaxed)
}

// VirtIO 用一个 DMA 描述符传输整个扇区，对齐后缓冲区始终位于同一页内。
#[repr(align(512))]
struct SectorBuffer([u8; SECTOR_SIZE]);

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// 从磁盘字节偏移读入缓冲区，优先使用多扇区批量读（最大 4 KiB），只访问覆盖请求范围的扇区。
fn read_at(dev: &dyn BlockDevice, mut offset: u64, mut buf: &mut [u8]) -> SysResult<()> {
    let mut sector = SectorBuffer([0; SECTOR_SIZE]);
    while !buf.is_empty() {
        let start = (offset % SECTOR_SIZE as u64) as usize;
        if start == 0 && buf.len() >= SECTOR_SIZE {
            let max_bytes = buf.len().min(PAGE_SIZE);
            let sectors = max_bytes / SECTOR_SIZE;
            let aligned_len = sectors * SECTOR_SIZE;
            dev.read_blocks(offset / SECTOR_SIZE as u64, &mut buf[..aligned_len])?;
            SECTORS_READ.fetch_add(sectors, Ordering::Relaxed);
            buf = &mut buf[aligned_len..];
            offset += aligned_len as u64;
            continue;
        }
        let len = buf.len().min(SECTOR_SIZE - start);
        dev.read_blocks(offset / SECTOR_SIZE as u64, &mut sector.0)?;
        SECTORS_READ.fetch_add(1, Ordering::Relaxed);
        buf[..len].copy_from_slice(&sector.0[start..start + len]);
        buf = &mut buf[len..];
        offset += len as u64;
    }
    Ok(())
}

#[derive(Clone)]
pub struct Inode {
    pub ino: u32,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub blocks: [u8; 60],
    pub flags: u32,
    pub link_count: u16,
    inline_symlink: bool,
}

impl Inode {
    pub fn is_dir(&self) -> bool {
        self.mode & 0xF000 == 0x4000
    }
    pub fn is_file(&self) -> bool {
        self.mode & 0xF000 == 0x8000
    }
    pub fn is_symlink(&self) -> bool {
        self.mode & 0xF000 == 0xA000
    }
}

pub struct Ext4Fs {
    storage: Arc<Ext4Storage>,
    root: Arc<Dentry>,
}

impl Ext4Fs {
    pub fn new() -> Option<Arc<Self>> {
        Self::mount_device(Arc::clone(&BLOCK_DEVICE)).ok()
    }

    pub(super) fn mount_device(dev: Arc<dyn BlockDevice>) -> SysResult<Arc<Self>> {
        let storage = Arc::new(Ext4Storage::read_superblock(dev)?);
        let root = storage.inode(2).filter(Inode::is_dir).ok_or(Errno::EINVAL)?;
        let inode = Ext4Inode::new(Arc::clone(&storage), root);
        Ok(Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs: Weak<dyn FileSystem> = weak.clone();
            Self { storage, root: Dentry::new_root(fs, inode) }
        }))
    }
}

impl core::ops::Deref for Ext4Fs {
    type Target = Ext4Storage;

    fn deref(&self) -> &Self::Target {
        &self.storage
    }
}

pub struct Ext4Storage {
    device: Arc<dyn BlockDevice>,
    id: usize,
    pub block_size: usize,
    pub inode_size: usize,
    inode_count: u32,
    stat: StatFs,
    /// 每个块组的 inode 数：官方盘 4GB 有 32 个块组，inode 可能落在任意块组
    inodes_per_group: u32,
    /// 块组描述符表的起始字节偏移与单个描述符大小
    group_desc_offset: u64,
    group_desc_size: usize,
    lookup_cache: IrqSpinLock<VecDeque<(u32, String, Inode)>>,
    directory_cache: IrqSpinLock<VecDeque<(u32, Arc<Vec<DirectoryEntry>>)>>,
}

enum BlockMapping {
    Hole,
    Unwritten,
    Physical(u64),
}

impl Ext4Storage {
    fn read_superblock(device: Arc<dyn BlockDevice>) -> SysResult<Self> {
        if device.block_size() != SECTOR_SIZE {
            return Err(Errno::EINVAL);
        }
        let mut sb = [0u8; 512];
        read_at(device.as_ref(), 1024, &mut sb)?;
        if le16(&sb, 56) != EXT4_MAGIC {
            return Err(Errno::EINVAL);
        }
        let block_log = le32(&sb, 24);
        if block_log > 6 {
            return Err(Errno::EINVAL);
        }
        let block_size = 1024usize << block_log;
        let inode_size = if le16(&sb, 88) == 0 { 128 } else { le16(&sb, 88) as usize };
        let inode_count = le32(&sb, 0);
        let inodes_per_group = le32(&sb, 40);
        if inodes_per_group == 0 || inode_size < 128 || inode_size > block_size {
            return Err(Errno::EINVAL);
        }
        let first_data_block = le32(&sb, 20) as u64;
        let incompat = le32(&sb, 96);
        let desc_size = if incompat & 0x80 != 0 {
            let d = le16(&sb, 254);
            if d == 0 { 32 } else { d as usize }
        } else {
            32
        };
        let block_count = |low, high| {
            let upper = if incompat & 0x80 != 0 { le32(&sb, high) } else { 0 };
            u64::from(le32(&sb, low)) | (u64::from(upper) << 32)
        };
        let blocks = block_count(4, 336);
        let reserved = block_count(8, 340);
        let free = block_count(12, 344);
        let stat = StatFs {
            f_type: i64::from(EXT4_MAGIC),
            f_bsize: block_size as i64,
            f_blocks: blocks,
            f_bfree: free,
            f_bavail: free.saturating_sub(reserved),
            f_files: u64::from(inode_count),
            f_ffree: u64::from(le32(&sb, 16)),
            f_namelen: 255,
            f_frsize: block_size as i64,
            f_flags: 1,
            ..StatFs::default()
        };
        Ok(Self {
            device,
            id: super::page_cache::new_fs_id(),
            block_size,
            inode_size,
            inode_count,
            stat,
            inodes_per_group,
            // 块组描述符表紧跟在超级块所在块之后：(first_data_block + 1) 号块
            group_desc_offset: (first_data_block + 1) * block_size as u64,
            group_desc_size: desc_size,
            lookup_cache: IrqSpinLock::new(VecDeque::new()),
            directory_cache: IrqSpinLock::new(VecDeque::new()),
        })
    }

    fn read_block(&self, block: u64) -> Vec<u8> {
        let mut b = vec![0u8; self.block_size];
        let _ = read_at(self.device.as_ref(), block * self.block_size as u64, &mut b);
        b
    }

    pub fn inode(&self, ino: u32) -> Option<Inode> {
        if ino == 0 || ino > self.inode_count {
            return None;
        }
        // inode 可能在任意块组里：按块组描述符找到该组的 inode 表。
        // （4GB 的官方盘有 32 个块组，只读块组 0 会让别组的 inode 全错）
        let group = (ino - 1) / self.inodes_per_group;
        let idx = (ino - 1) % self.inodes_per_group;
        let mut desc = [0u8; 64];
        let desc_len = self.group_desc_size.min(desc.len());
        read_at(
            self.device.as_ref(),
            self.group_desc_offset + group as u64 * self.group_desc_size as u64,
            &mut desc[..desc_len],
        ).ok()?;
        // bg_inode_table_lo(偏移 8) + bg_inode_table_hi(偏移 40，仅 64 字节描述符有)
        let mut inode_table_block = le32(&desc, 8) as u64;
        if self.group_desc_size >= 64 {
            inode_table_block |= (le32(&desc, 40) as u64) << 32;
        }
        if inode_table_block == 0 {
            return None;
        }
        let off = inode_table_block.checked_mul(self.block_size as u64)?
            .checked_add(idx as u64 * self.inode_size as u64)?;
        let mut b = vec![0u8; self.inode_size.max(128)];
        read_at(self.device.as_ref(), off, &mut b).ok()?;
        let mut blocks = [0u8; 60];
        blocks.copy_from_slice(&b[40..100]);
        let size = le32(&b, 4) as u64 | ((le32(&b, 108) as u64) << 32);
        let sectors = u64::from(le32(&b, 28)) | (u64::from(le16(&b, 116)) << 32);
        let external_xattr = le32(&b, 104) != 0 || le16(&b, 118) != 0;
        let xattr_sectors = if external_xattr { self.block_size as u64 / 512 } else { 0 };
        let uid_hi = if b.len() >= 122 { u32::from(le16(&b, 120)) << 16 } else { 0 };
        let gid_hi = if b.len() >= 124 { u32::from(le16(&b, 122)) << 16 } else { 0 };
        Some(Inode {
            ino,
            mode: le16(&b, 0),
            uid: u32::from(le16(&b, 2)) | uid_hi,
            gid: u32::from(le16(&b, 24)) | gid_hi,
            size,
            blocks,
            flags: le32(&b, 32),
            link_count: le16(&b, 26),
            inline_symlink: sectors == xattr_sectors,
        })
    }

    fn map_extent(&self, node: &[u8], logical: u32, max_depth: u16) -> BlockMapping {
        if node.len() < 12 || le16(node, 0) != EXTENT_MAGIC {
            return BlockMapping::Hole;
        }
        let entries = le16(node, 2) as usize;
        let entries = node[12..].chunks_exact(12).take(entries);
        let depth = le16(node, 6);
        if depth > max_depth {
            return BlockMapping::Hole;
        }
        if depth == 0 {
            for e in entries {
                let ee_block = le32(e, 0);
                let raw_len = le16(e, 4);
                let start = ((le16(e, 6) as u64) << 32) | le32(e, 8) as u64;
                // ee_len == 0x8000 是 32768 个已写入块，只有更大的值表示未写入。
                let unwritten = raw_len > 0x8000;
                let len = if unwritten { raw_len - 0x8000 } else { raw_len } as u32;
                if logical >= ee_block && logical - ee_block < len {
                    return if unwritten {
                        BlockMapping::Unwritten
                    } else {
                        BlockMapping::Physical(start + (logical - ee_block) as u64)
                    };
                }
            }
            BlockMapping::Hole
        } else {
            match entries.take_while(|e| le32(e, 0) <= logical).last() {
                Some(entry) => {
                    let block = ((le16(entry, 8) as u64) << 32) | le32(entry, 4) as u64;
                    self.map_extent(&self.read_block(block), logical, depth - 1)
                }
                None => BlockMapping::Hole,
            }
        }
    }

    fn map_block(&self, inode: &Inode, logical: u64) -> BlockMapping {
        let logical = match u32::try_from(logical) {
            Ok(block) => block,
            Err(_) => return BlockMapping::Hole,
        };
        if inode.flags & EXT4_EXTENTS_FL != 0 {
            self.map_extent(&inode.blocks, logical, 5)
        } else {
            // 直接块指针表（小文件）
            if logical < 12 {
                let block = le32(&inode.blocks, logical as usize * 4);
                if block != 0 {
                    return BlockMapping::Physical(block as u64);
                }
            }
            BlockMapping::Hole
        }
    }

    /// 从文件偏移读取，返回实际写入的字节数。跨过 EOF 时保留输出缓冲区的剩余内容。
    pub fn read_file_at(&self, inode: &Inode, mut offset: u64, buf: &mut [u8]) -> usize {
        let len = inode.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let block_size = self.block_size as u64;
        let mut remaining = &mut buf[..len];
        while !remaining.is_empty() {
            let in_block = (offset % block_size) as usize;
            let count = remaining.len().min(self.block_size - in_block);
            let (chunk, rest) = remaining.split_at_mut(count);
            match self.map_block(inode, offset / block_size) {
                BlockMapping::Physical(block) => {
                    if read_at(self.device.as_ref(), block * block_size + in_block as u64, chunk).is_err() {
                        return len - count - rest.len();
                    }
                }
                // 稀疏文件的“洞”（extent 没覆盖的逻辑块）按 POSIX 语义读作全零；
                // 未写入（fallocate 预分配）的 extent 同样读作零。
                // 以前把洞当成文件结尾，会让 ELF 被截断、exec 时 panic
                // （mkfs.ext4 -d / cp 默认都会把全零块做成洞）。
                BlockMapping::Hole | BlockMapping::Unwritten => chunk.fill(0),
            }
            offset += count as u64;
            remaining = rest;
        }
        len
    }

    pub fn read_file(&self, inode: &Inode) -> Vec<u8> {
        let mut out = vec![0; inode.size as usize];
        self.read_file_at(inode, 0, &mut out);
        out
    }

    pub(super) fn read_symlink(&self, inode: &Inode) -> SysResult<Vec<u8>> {
        if !(1..4096).contains(&inode.size) {
            return Err(Errno::EIO);
        }
        let size = inode.size as usize;
        let target = if inode.inline_symlink {
            inode.blocks.get(..size).ok_or(Errno::EIO)?.to_vec()
        } else {
            self.read_file(inode)
        };
        if target.contains(&0) { Err(Errno::EIO) } else { Ok(target) }
    }

    pub(super) fn inode_identity(&self, inode: &Inode) -> (u64, u64) {
        (self.id as u64, u64::from(inode.ino))
    }

    fn file_page(&self, inode: &Inode, index: u64, access: CacheAccess) -> Option<Arc<FrameTracker>> {
        let key = FilePageKey {
            fs: self.id,
            inode: inode.ino,
            index,
        };
        page_cache::get_or_load(key, access, |bytes| {
            self.read_file_at(inode, index * PAGE_SIZE as u64, bytes);
        }).ok().flatten()
    }

    pub(super) fn read_cached_at(
        &self,
        inode: &Inode,
        mut offset: u64,
        buf: &mut [u8],
        access: CacheAccess,
    ) -> usize {
        if !inode.is_file() {
            return self.read_file_at(inode, offset, buf);
        }
        let len = inode.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let mut remaining = &mut buf[..len];
        while !remaining.is_empty() {
            let in_page = (offset % PAGE_SIZE as u64) as usize;
            let count = remaining.len().min(PAGE_SIZE - in_page);
            let (chunk, rest) = remaining.split_at_mut(count);
            if let Some(frame) = self.file_page(inode, offset / PAGE_SIZE as u64, access) {
                // Cache frames stay immutable; writable private mappings copy them first.
                let bytes =
                    unsafe { core::slice::from_raw_parts(frame.ppn.bytes_ptr(), PAGE_SIZE) };
                chunk.copy_from_slice(&bytes[in_page..in_page + count]);
            } else {
                self.read_file_at(inode, offset, chunk);
            }
            offset += count as u64;
            remaining = rest;
        }
        len
    }

    pub(super) fn load_raw_page(&self, inode: &Inode, page_idx: u64, buf: &mut [u8]) {
        buf.fill(0);
        self.read_file_at(inode, page_idx * PAGE_SIZE as u64, buf);
    }

    pub fn list_dir(&self, inode: &Inode) -> Vec<(String, u32, u8)> {
        match Arc::try_unwrap(self.directory_entries(inode)) {
            Ok(entries) => entries,
            Err(entries) => (*entries).clone(),
        }
    }

    fn directory_entries(&self, inode: &Inode) -> Arc<Vec<DirectoryEntry>> {
        // An EXT4 image is read-only. Keep recently traversed directories so a walk
        // can stat each sibling without reading and parsing the parent again.
        if inode.size > DIRECTORY_CACHE_MAX_BYTES {
            return Arc::new(self.read_directory(inode));
        }
        let mut cache = self.directory_cache.lock();
        if let Some(index) = cache.iter().position(|(ino, _)| *ino == inode.ino) {
            let entry = cache.remove(index).unwrap();
            let entries = Arc::clone(&entry.1);
            cache.push_back(entry);
            return entries;
        }
        drop(cache);
        let entries = Arc::new(self.read_directory(inode));
        let mut cache = self.directory_cache.lock();
        if let Some((_, cached)) = cache.iter().find(|(ino, _)| *ino == inode.ino) {
            return Arc::clone(cached);
        }
        if cache.len() == DIRECTORY_CACHE_CAPACITY {
            cache.pop_front();
        }
        cache.push_back((inode.ino, Arc::clone(&entries)));
        entries
    }

    fn read_directory(&self, inode: &Inode) -> Vec<DirectoryEntry> {
        let mut out = Vec::new();
        let data = self.read_file(inode);
        let mut off = 0usize;
        while off + 8 <= data.len() {
            let ino = le32(&data, off);
            let rec_len = le16(&data, off + 4) as usize;
            let name_len = data[off + 6] as usize;
            let ftype = data[off + 7];
            if rec_len < 8 || off + rec_len > data.len() {
                break;
            }
            if ino != 0 && name_len > 0 && off + 8 + name_len <= data.len() {
                let name = core::str::from_utf8(&data[off + 8..off + 8 + name_len])
                    .unwrap_or("?")
                    .into();
                out.push((name, ino, ftype));
            }
            off += rec_len;
        }
        out
    }

    pub(super) fn lookup_child(&self, dir: &Inode, name: &str) -> Option<Inode> {
        self.lookup_cached(dir.ino, name, || {
            let entries = self.directory_entries(dir);
            let (_, ino, _) = entries.iter().find(|(child, _, _)| child == name)?;
            self.inode(*ino)
        })
    }

    fn lookup_cached(&self, parent: u32, name: &str, load: impl FnOnce() -> Option<Inode>) -> Option<Inode> {
        {
            let mut cache = self.lookup_cache.lock();
            if let Some(idx) = cache.iter().position(|(dir, child, _)| *dir == parent && child == name) {
                let entry = cache.remove(idx).unwrap();
                let inode = entry.2.clone();
                cache.push_back(entry);
                return Some(inode);
            }
        }
        let inode = load()?;
        let mut cache = self.lookup_cache.lock();
        if !cache.iter().any(|(dir, child, _)| *dir == parent && child == name) {
            if cache.len() == LOOKUP_CACHE_CAPACITY {
                cache.pop_front();
            }
            cache.push_back((parent, String::from(name), inode.clone()));
        }
        Some(inode)
    }
}

impl Drop for Ext4Storage {
    fn drop(&mut self) {
        page_cache::discard_fs(self.id);
    }
}

/// 启动时探测并在命中时打印根目录（临时验证用）
pub fn probe() -> bool {
    let fs = match Ext4Fs::new() {
        Some(fs) => fs,
        None => {
            println!("[ext4] no ext4 superblock on this disk");
            return false;
        }
    };
    println!("[ext4] block_size={} inode_size={}", fs.block_size, fs.inode_size);
    if let Some(root) = fs.inode(2) {
        println!("[ext4] root inode: dir={} size={}", root.is_dir(), root.size);
        for (name, ino, ftype) in fs.list_dir(&root) {
            let kind = match ftype { 1 => "file", 2 => "dir", _ => "?" };
            let size = fs.inode(ino).map(|i| i.size).unwrap_or(0);
            println!("[ext4]   {} ino={} type={} size={}", name, ino, kind, size);
        }
    }
    true
}

/// Content pinned to a disk inode for executable loading and OverlayFS copy-up.
pub struct Ext4Source {
    storage: Arc<Ext4Storage>,
    inode: Inode,
}

impl Ext4Source {
    pub(super) fn new(fs: &Ext4Fs, inode: Inode) -> Self {
        Self::from_storage(Arc::clone(&fs.storage), inode)
    }

    fn from_storage(storage: Arc<Ext4Storage>, inode: Inode) -> Self {
        Self { storage, inode }
    }

    pub(super) fn owner(&self) -> (u32, u32) {
        (self.inode.uid, self.inode.gid)
    }

    pub(super) fn len(&self) -> usize {
        self.inode.size as usize
    }

    pub(super) fn read_at(&self, offset: usize, buffer: &mut [u8]) -> usize {
        self.storage
            .read_cached_at(&self.inode, offset as u64, buffer, CacheAccess::read())
    }
}
