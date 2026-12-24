//! Writable EXT4 disk operations: CRC32C metadata checksums, block/inode bitmap allocation,
//! extent tree growth/truncation, directory entry updates, and inode persistence.
//!
//! All mutating operations execute sequentially on the single owned EXT4
//! transaction worker (`ext4::txn`); worker bodies no longer hold the old
//! global `write_lock` across block I/O.  The lock remains only as a dormant
//! compatibility field (J1 single-owner serialization replaces it).

use super::{
    le16, le32, read_at, write_at, BlockMapping, Ext4Storage, Inode, EXTENT_MAGIC,
    EXT4_EXTENTS_FL,
};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};
use hx_vfs_core::{CreateSpec, FileType, MetaPatch, RENAME_EXCHANGE, RENAME_NOREPLACE};

pub(super) const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
pub(super) const INCOMPAT_64BIT: u32 = 0x0080;
pub(super) const INCOMPAT_CSUM_SEED: u32 = 0x2000;

const EXT4_FT_REG_FILE: u8 = 1;
const EXT4_FT_DIR: u8 = 2;
const EXT4_FT_CHRDEV: u8 = 3;
const EXT4_FT_BLKDEV: u8 = 4;
const EXT4_FT_FIFO: u8 = 5;
const EXT4_FT_SOCK: u8 = 6;
const EXT4_FT_SYMLINK: u8 = 7;
const EXT4_FT_DIR_CSUM: u8 = 0xDE;

const EXT4_INODE_FLAG_INDEX: u32 = 0x0000_1000;
const EXT4_EXT_MAX_LEN: u32 = 32768;

#[inline]
pub(super) fn put_le16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(super) fn put_le32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Castagnoli CRC32C (polynomial 0x82F63B78) matching Linux `ext4_chksum`.
pub(super) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0x82F6_3B78;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

pub(super) fn file_type_to_ext4_ft(kind: FileType) -> u8 {
    match kind {
        FileType::Regular => EXT4_FT_REG_FILE,
        FileType::Directory => EXT4_FT_DIR,
        FileType::CharDevice => EXT4_FT_CHRDEV,
        FileType::BlockDevice => EXT4_FT_BLKDEV,
        FileType::Fifo => EXT4_FT_FIFO,
        FileType::Socket => EXT4_FT_SOCK,
        FileType::Symlink => EXT4_FT_SYMLINK,
    }
}

pub(super) fn file_type_mode_bits(kind: FileType) -> u16 {
    match kind {
        FileType::Regular => 0o100000,
        FileType::Directory => 0o040000,
        FileType::CharDevice => 0o020000,
        FileType::BlockDevice => 0o060000,
        FileType::Fifo => 0o010000,
        FileType::Socket => 0o140000,
        FileType::Symlink => 0o120000,
    }
}

fn dir_entry_min_len(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

fn has_dir_csum_tail(block: &[u8]) -> bool {
    let len = block.len();
    if len < 12 {
        return false;
    }
    let tail = &block[len - 12..];
    le32(tail, 0) == 0 && le16(tail, 4) == 12 && tail[6] == 0 && tail[7] == EXT4_FT_DIR_CSUM
}

impl Ext4Storage {
    #[inline]
    pub(super) fn has_metadata_csum(&self) -> bool {
        self.ro_compat_features & RO_COMPAT_METADATA_CSUM != 0
    }

    #[inline]
    pub(super) fn check_writable(&self) -> SysResult<()> {
        if self.readonly {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }

    pub(super) fn write_block(&self, block: u64, data: &[u8]) -> SysResult<()> {
        if data.len() != self.block_size {
            return Err(Errno::EINVAL);
        }
        write_at(self.device.as_ref(), block * self.block_size as u64, data)
    }

    /// Persist only changed 512-byte sectors of a metadata block. Allocation
    /// bitmaps are a full 4 KiB block but a normal allocation flips only one
    /// or two adjacent bits, so writing the whole block needlessly multiplies
    /// metadata write bytes and background eviction latency.
    fn write_block_changes(&self, block: u64, before: &[u8], after: &[u8]) -> SysResult<()> {
        if before.len() != self.block_size || after.len() != self.block_size {
            return Err(Errno::EINVAL);
        }
        let base = block * self.block_size as u64;
        let mut off = 0usize;
        while off < after.len() {
            let end = (off + 512).min(after.len());
            if before[off..end] != after[off..end] {
                write_at(self.device.as_ref(), base + off as u64, &after[off..end])?;
            }
            off = end;
        }
        Ok(())
    }

    pub(super) fn sync_device(&self) -> SysResult<()> {
        self.device.flush()
    }

    fn read_superblock_raw(&self) -> SysResult<[u8; 1024]> {
        let mut sb = [0u8; 1024];
        read_at(self.device.as_ref(), 1024, &mut sb)?;
        Ok(sb)
    }

    fn write_superblock_raw(&self, sb: &mut [u8; 1024]) -> SysResult<()> {
        if self.has_metadata_csum() {
            let csum = crc32c(!0u32, &sb[..0x3fc]);
            put_le32(sb, 0x3fc, csum);
        }
        write_at(self.device.as_ref(), 1024, sb)
    }

    fn read_group_desc(&self, group: u32) -> SysResult<Vec<u8>> {
        let mut desc = vec![0u8; self.group_desc_size];
        let off = self.group_desc_offset + u64::from(group) * self.group_desc_size as u64;
        read_at(self.device.as_ref(), off, &mut desc)?;
        Ok(desc)
    }

    fn write_group_desc(&self, group: u32, desc: &mut [u8]) -> SysResult<()> {
        if self.has_metadata_csum() && desc.len() >= 32 {
            put_le16(desc, 0x1e, 0);
            let mut crc = crc32c(self.csum_seed, &group.to_le_bytes());
            crc = crc32c(crc, desc);
            put_le16(desc, 0x1e, (crc & 0xffff) as u16);
        }
        let off = self.group_desc_offset + u64::from(group) * self.group_desc_size as u64;
        write_at(self.device.as_ref(), off, desc)
    }

    fn desc_block_bitmap(&self, desc: &[u8]) -> u64 {
        let lo = u64::from(le32(desc, 0));
        if self.group_desc_size >= 64 {
            lo | (u64::from(le32(desc, 32)) << 32)
        } else {
            lo
        }
    }

    fn desc_inode_bitmap(&self, desc: &[u8]) -> u64 {
        let lo = u64::from(le32(desc, 4));
        if self.group_desc_size >= 64 {
            lo | (u64::from(le32(desc, 36)) << 32)
        } else {
            lo
        }
    }

    fn desc_inode_table(&self, desc: &[u8]) -> u64 {
        let lo = u64::from(le32(desc, 8));
        if self.group_desc_size >= 64 {
            lo | (u64::from(le32(desc, 40)) << 32)
        } else {
            lo
        }
    }

    fn desc_free_blocks(&self, desc: &[u8]) -> u32 {
        let lo = u32::from(le16(desc, 12));
        if self.group_desc_size >= 64 {
            lo | (u32::from(le16(desc, 44)) << 16)
        } else {
            lo
        }
    }

    fn set_desc_free_blocks(&self, desc: &mut [u8], val: u32) {
        put_le16(desc, 12, (val & 0xffff) as u16);
        if self.group_desc_size >= 64 {
            put_le16(desc, 44, (val >> 16) as u16);
        }
    }

    fn desc_free_inodes(&self, desc: &[u8]) -> u32 {
        let lo = u32::from(le16(desc, 14));
        if self.group_desc_size >= 64 {
            lo | (u32::from(le16(desc, 46)) << 16)
        } else {
            lo
        }
    }

    fn set_desc_free_inodes(&self, desc: &mut [u8], val: u32) {
        put_le16(desc, 14, (val & 0xffff) as u16);
        if self.group_desc_size >= 64 {
            put_le16(desc, 46, (val >> 16) as u16);
        }
    }

    fn desc_used_dirs(&self, desc: &[u8]) -> u32 {
        let lo = u32::from(le16(desc, 16));
        if self.group_desc_size >= 64 {
            lo | (u32::from(le16(desc, 48)) << 16)
        } else {
            lo
        }
    }

    fn set_desc_used_dirs(&self, desc: &mut [u8], val: u32) {
        put_le16(desc, 16, (val & 0xffff) as u16);
        if self.group_desc_size >= 64 {
            put_le16(desc, 48, (val >> 16) as u16);
        }
    }

    fn update_block_bitmap_csum(&self, desc: &mut [u8], bitmap: &[u8]) {
        if !self.has_metadata_csum() {
            return;
        }
        let used_bytes = ((self.blocks_per_group as usize) + 7) / 8;
        let len = used_bytes.min(bitmap.len());
        let csum = crc32c(self.csum_seed, &bitmap[..len]);
        put_le16(desc, 24, (csum & 0xffff) as u16);
        if self.group_desc_size >= 64 {
            put_le16(desc, 56, (csum >> 16) as u16);
        }
    }

    fn update_inode_bitmap_csum(&self, desc: &mut [u8], bitmap: &[u8]) {
        if !self.has_metadata_csum() {
            return;
        }
        let used_bytes = ((self.inodes_per_group as usize) + 7) / 8;
        let len = used_bytes.min(bitmap.len());
        let csum = crc32c(self.csum_seed, &bitmap[..len]);
        put_le16(desc, 26, (csum & 0xffff) as u16);
        if self.group_desc_size >= 64 {
            put_le16(desc, 58, (csum >> 16) as u16);
        }
    }

    fn adjust_sb_free_blocks(&self, delta: i64) -> SysResult<()> {
        let mut sb = self.read_superblock_raw()?;
        let is_64 = self.incompat_features & INCOMPAT_64BIT != 0;
        let cur_lo = u64::from(le32(&sb, 12));
        let cur_hi = if is_64 { u64::from(le32(&sb, 344)) } else { 0 };
        let cur = cur_lo | (cur_hi << 32);
        let next = if delta >= 0 {
            cur.saturating_add(delta as u64)
        } else {
            cur.saturating_sub((-delta) as u64)
        };
        put_le32(&mut sb, 12, (next & 0xffff_ffff) as u32);
        if is_64 {
            put_le32(&mut sb, 344, (next >> 32) as u32);
        }
        self.write_superblock_raw(&mut sb)?;
        self.stat.lock().f_bfree = next;
        self.stat.lock().f_bavail = next.saturating_sub(self.reserved_blocks);
        Ok(())
    }

    fn adjust_sb_free_inodes(&self, delta: i64) -> SysResult<()> {
        let mut sb = self.read_superblock_raw()?;
        let cur = u64::from(le32(&sb, 16));
        let next = if delta >= 0 {
            cur.saturating_add(delta as u64)
        } else {
            cur.saturating_sub((-delta) as u64)
        };
        put_le32(&mut sb, 16, next as u32);
        self.write_superblock_raw(&mut sb)?;
        self.stat.lock().f_ffree = next;
        Ok(())
    }

    fn alloc_block_locked(&self, hint_group: u32) -> SysResult<u64> {
        let groups = self.group_count.max(1);
        for offset in 0..groups {
            let group = (hint_group + offset) % groups;
            let mut desc = self.read_group_desc(group)?;
            let free = self.desc_free_blocks(&desc);
            if free == 0 {
                continue;
            }
            let bitmap_blk = self.desc_block_bitmap(&desc);
            if bitmap_blk == 0 {
                continue;
            }
            let mut bitmap = self.read_block(bitmap_blk);
            let original_bitmap = bitmap.clone();
            let group_start =
                self.first_data_block + u64::from(group) * u64::from(self.blocks_per_group);
            let max_in_group = self
                .blocks_count
                .saturating_sub(group_start)
                .min(u64::from(self.blocks_per_group)) as usize;
            let mut found = None;
            for bit in 0..max_in_group {
                let byte = bit / 8;
                let mask = 1u8 << (bit % 8);
                if byte < bitmap.len() && bitmap[byte] & mask == 0 {
                    bitmap[byte] |= mask;
                    found = Some(bit);
                    break;
                }
            }
            if let Some(bit) = found {
                self.write_block_changes(bitmap_blk, &original_bitmap, &bitmap)?;
                // Clear BG_BLOCK_UNINIT (0x02) if set
                let bg_flags = le16(&desc, 18) & !0x0002;
                put_le16(&mut desc, 18, bg_flags);
                self.set_desc_free_blocks(&mut desc, free - 1);
                self.update_block_bitmap_csum(&mut desc, &bitmap);
                self.write_group_desc(group, &mut desc)?;
                self.adjust_sb_free_blocks(-1)?;

                let phys = group_start + bit as u64;
                let zero = vec![0u8; self.block_size];
                self.write_block(phys, &zero)?;
                return Ok(phys);
            }
        }
        Err(Errno::ENOSPC)
    }

    /// Allocate `count` contiguous free blocks and update bitmap/descriptor/
    /// superblock once.  The caller immediately overwrites every returned block
    /// with full-block data, so the allocator does not pre-zero them.
    fn alloc_blocks_contiguous_locked(
        &self,
        hint_group: u32,
        count: usize,
    ) -> SysResult<Vec<u64>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let groups = self.group_count.max(1);
        for offset in 0..groups {
            let group = (hint_group + offset) % groups;
            let mut desc = self.read_group_desc(group)?;
            let free = self.desc_free_blocks(&desc) as usize;
            if free < count {
                continue;
            }
            let bitmap_blk = self.desc_block_bitmap(&desc);
            if bitmap_blk == 0 {
                continue;
            }
            let mut bitmap = self.read_block(bitmap_blk);
            let original_bitmap = bitmap.clone();
            let group_start =
                self.first_data_block + u64::from(group) * u64::from(self.blocks_per_group);
            let max_in_group = self
                .blocks_count
                .saturating_sub(group_start)
                .min(u64::from(self.blocks_per_group)) as usize;
            let mut found = None;
            let mut run_start = 0usize;
            let mut run_len = 0usize;
            for bit in 0..max_in_group {
                let byte = bit / 8;
                let mask = 1u8 << (bit % 8);
                let is_free = byte < bitmap.len() && bitmap[byte] & mask == 0;
                if is_free {
                    if run_len == 0 {
                        run_start = bit;
                    }
                    run_len += 1;
                    if run_len >= count {
                        found = Some(run_start);
                        break;
                    }
                } else {
                    run_len = 0;
                }
            }
            if let Some(start) = found {
                for bit in start..start + count {
                    bitmap[bit / 8] |= 1u8 << (bit % 8);
                }
                self.write_block_changes(bitmap_blk, &original_bitmap, &bitmap)?;
                let bg_flags = le16(&desc, 18) & !0x0002;
                put_le16(&mut desc, 18, bg_flags);
                self.set_desc_free_blocks(&mut desc, free.saturating_sub(count) as u32);
                self.update_block_bitmap_csum(&mut desc, &bitmap);
                self.write_group_desc(group, &mut desc)?;
                self.adjust_sb_free_blocks(-(count as i64))?;
                let mut out = Vec::with_capacity(count);
                for bit in start..start + count {
                    out.push(group_start + bit as u64);
                }
                return Ok(out);
            }
        }
        Err(Errno::ENOSPC)
    }

    fn free_block_locked(&self, phys: u64) -> SysResult<()> {
        if phys < self.first_data_block || phys >= self.blocks_count {
            return Ok(());
        }
        let rel = phys - self.first_data_block;
        let group = (rel / u64::from(self.blocks_per_group)) as u32;
        let bit = (rel % u64::from(self.blocks_per_group)) as usize;
        if group >= self.group_count {
            return Ok(());
        }
        let mut desc = self.read_group_desc(group)?;
        let bitmap_blk = self.desc_block_bitmap(&desc);
        if bitmap_blk == 0 {
            return Ok(());
        }
        let mut bitmap = self.read_block(bitmap_blk);
        let original_bitmap = bitmap.clone();
        let byte = bit / 8;
        let mask = 1u8 << (bit % 8);
        if byte < bitmap.len() && bitmap[byte] & mask != 0 {
            bitmap[byte] &= !mask;
            self.write_block_changes(bitmap_blk, &original_bitmap, &bitmap)?;
            let free = self.desc_free_blocks(&desc);
            self.set_desc_free_blocks(&mut desc, free + 1);
            self.update_block_bitmap_csum(&mut desc, &bitmap);
            self.write_group_desc(group, &mut desc)?;
            self.adjust_sb_free_blocks(1)?;
        }
        Ok(())
    }

    fn alloc_inode_locked(
        &self,
        hint_group: u32,
        mode: u16,
        uid: u32,
        gid: u32,
        is_dir: bool,
    ) -> SysResult<Inode> {
        let groups = self.group_count.max(1);
        for offset in 0..groups {
            let group = (hint_group + offset) % groups;
            let mut desc = self.read_group_desc(group)?;
            let free = self.desc_free_inodes(&desc);
            if free == 0 {
                continue;
            }
            let bitmap_blk = self.desc_inode_bitmap(&desc);
            if bitmap_blk == 0 {
                continue;
            }
            let mut bitmap = self.read_block(bitmap_blk);
            let original_bitmap = bitmap.clone();
            let start_bit = if group == 0 {
                self.first_ino.saturating_sub(1) as usize
            } else {
                0
            };
            let max_bits = self.inodes_per_group as usize;
            let mut found = None;
            for bit in start_bit..max_bits {
                let byte = bit / 8;
                let mask = 1u8 << (bit % 8);
                if byte < bitmap.len() && bitmap[byte] & mask == 0 {
                    bitmap[byte] |= mask;
                    found = Some(bit);
                    break;
                }
            }
            if let Some(bit) = found {
                self.write_block_changes(bitmap_blk, &original_bitmap, &bitmap)?;
                // Clear BG_INODE_UNINIT (0x01)
                let bg_flags = le16(&desc, 18) & !0x0001;
                put_le16(&mut desc, 18, bg_flags);
                self.set_desc_free_inodes(&mut desc, free - 1);
                if is_dir {
                    let dirs = self.desc_used_dirs(&desc);
                    self.set_desc_used_dirs(&mut desc, dirs + 1);
                }
                // Update bg_itable_unused if needed
                let unused_lo = u32::from(le16(&desc, 28));
                let unused_hi = if self.group_desc_size >= 64 {
                    u32::from(le16(&desc, 60)) << 16
                } else {
                    0
                };
                let unused = unused_lo | unused_hi;
                let max_unused = self.inodes_per_group.saturating_sub(bit as u32 + 1);
                if unused > max_unused {
                    put_le16(&mut desc, 28, (max_unused & 0xffff) as u16);
                    if self.group_desc_size >= 64 {
                        put_le16(&mut desc, 60, (max_unused >> 16) as u16);
                    }
                }
                self.update_inode_bitmap_csum(&mut desc, &bitmap);
                self.write_group_desc(group, &mut desc)?;
                self.adjust_sb_free_inodes(-1)?;

                let ino = group * self.inodes_per_group + bit as u32 + 1;
                let mut blocks = [0u8; 60];
                // Empty extent tree root: magic=0xF30A, entries=0, max=4, depth=0
                put_le16(&mut blocks, 0, EXTENT_MAGIC);
                put_le16(&mut blocks, 2, 0);
                put_le16(&mut blocks, 4, 4);
                put_le16(&mut blocks, 6, 0);
                let inode = Inode {
                    ino,
                    mode,
                    uid,
                    gid,
                    size: 0,
                    blocks,
                    flags: EXT4_EXTENTS_FL,
                    link_count: if is_dir { 2 } else { 1 },
                    inline_symlink: false,
                    sectors_512: 0,
                    generation: 1,
                };
                self.write_inode_locked(&inode)?;
                return Ok(inode);
            }
        }
        Err(Errno::ENOSPC)
    }

    pub(super) fn free_inode_locked(&self, ino: u32, is_dir: bool) -> SysResult<()> {
        if ino == 0 || ino > self.inode_count {
            return Ok(());
        }
        if let Some(mut disk) = self.inode(ino) {
            if !disk.inline_symlink {
                let _ = self.truncate_blocks_locked(&mut disk, 0);
            }
            disk.link_count = 0;
            disk.size = 0;
            let _ = self.write_inode_locked(&disk);
        }
        let group = (ino - 1) / self.inodes_per_group;
        let bit = ((ino - 1) % self.inodes_per_group) as usize;
        let mut desc = self.read_group_desc(group)?;
        let bitmap_blk = self.desc_inode_bitmap(&desc);
        if bitmap_blk == 0 {
            return Ok(());
        }
        let mut bitmap = self.read_block(bitmap_blk);
        let original_bitmap = bitmap.clone();
        let byte = bit / 8;
        let mask = 1u8 << (bit % 8);
        if byte < bitmap.len() && bitmap[byte] & mask != 0 {
            bitmap[byte] &= !mask;
            self.write_block_changes(bitmap_blk, &original_bitmap, &bitmap)?;
            let free = self.desc_free_inodes(&desc);
            self.set_desc_free_inodes(&mut desc, free + 1);
            if is_dir {
                let dirs = self.desc_used_dirs(&desc);
                self.set_desc_used_dirs(&mut desc, dirs.saturating_sub(1));
            }
            self.update_inode_bitmap_csum(&mut desc, &bitmap);
            self.write_group_desc(group, &mut desc)?;
            self.adjust_sb_free_inodes(1)?;
        }
        Ok(())
    }

    pub(super) fn write_inode_locked(&self, inode: &Inode) -> SysResult<()> {
        if inode.ino == 0 || inode.ino > self.inode_count {
            return Err(Errno::EINVAL);
        }
        let group = (inode.ino - 1) / self.inodes_per_group;
        let idx = (inode.ino - 1) % self.inodes_per_group;
        let desc = self.read_group_desc(group)?;
        let inode_table_block = self.desc_inode_table(&desc);
        if inode_table_block == 0 {
            return Err(Errno::EIO);
        }
        let off = inode_table_block
            .checked_mul(self.block_size as u64)
            .and_then(|base| base.checked_add(u64::from(idx) * self.inode_size as u64))
            .ok_or(Errno::EIO)?;
        let raw_len = self.inode_size.max(128);
        let mut b = vec![0u8; raw_len];
        let _ = read_at(self.device.as_ref(), off, &mut b);

        put_le16(&mut b, 0, inode.mode);
        put_le16(&mut b, 2, (inode.uid & 0xffff) as u16);
        put_le32(&mut b, 4, (inode.size & 0xffff_ffff) as u32);
        // ext4_inode.i_dtime is at offset 20.  A deleted/unlinked inode must
        // carry a non-zero deletion time so e2fsck recognizes an unclean
        // crash in the middle of reclaim instead of reporting a corrupt
        // allocated inode with zero dtime.  Reused inodes clear it again.
        if inode.link_count == 0 {
            put_le32(&mut b, 20, 1);
        } else {
            put_le32(&mut b, 20, 0);
        }
        put_le16(&mut b, 24, (inode.gid & 0xffff) as u16);
        put_le16(&mut b, 26, inode.link_count);
        put_le32(&mut b, 28, (inode.sectors_512 & 0xffff_ffff) as u32);
        put_le32(&mut b, 32, inode.flags);
        b[40..100].copy_from_slice(&inode.blocks);
        put_le32(&mut b, 100, inode.generation);
        if !inode.is_dir() {
            put_le32(&mut b, 108, (inode.size >> 32) as u32);
        }
        put_le16(&mut b, 116, ((inode.sectors_512 >> 32) & 0xffff) as u16);
        if raw_len >= 124 {
            put_le16(&mut b, 120, (inode.uid >> 16) as u16);
            put_le16(&mut b, 122, (inode.gid >> 16) as u16);
        }
        if raw_len >= 160 && le16(&b, 128) == 0 {
            // i_extra_isize = 32 for 256-byte inodes
            put_le16(&mut b, 128, 32);
        }

        if self.has_metadata_csum() {
            put_le16(&mut b, 124, 0);
            if raw_len >= 132 {
                put_le16(&mut b, 130, 0);
            }
            let mut crc = crc32c(self.csum_seed, &inode.ino.to_le_bytes());
            crc = crc32c(crc, &inode.generation.to_le_bytes());
            crc = crc32c(crc, &b);
            put_le16(&mut b, 124, (crc & 0xffff) as u16);
            if raw_len >= 132 {
                put_le16(&mut b, 130, (crc >> 16) as u16);
            }
        }
        write_at(self.device.as_ref(), off, &b)
    }

    fn write_extent_block_csum(&self, inode: &Inode, block: &mut [u8]) {
        if !self.has_metadata_csum() || block.len() < 16 {
            return;
        }
        let tail_off = block.len() - 4;
        let mut crc = crc32c(self.csum_seed, &inode.ino.to_le_bytes());
        crc = crc32c(crc, &inode.generation.to_le_bytes());
        crc = crc32c(crc, &block[..tail_off]);
        put_le32(block, tail_off, crc);
    }

    fn write_dir_block_csum(&self, inode: &Inode, block: &mut [u8]) {
        if !self.has_metadata_csum() || !has_dir_csum_tail(block) {
            return;
        }
        let tail_off = block.len() - 12;
        let mut crc = crc32c(self.csum_seed, &inode.ino.to_le_bytes());
        crc = crc32c(crc, &inode.generation.to_le_bytes());
        crc = crc32c(crc, &block[..tail_off]);
        put_le32(block, tail_off + 8, crc);
    }

    /// Ensures logical block `logical` is backed by a writable physical block.
    fn ensure_block_mapped_locked(&self, inode: &mut Inode, logical: u32) -> SysResult<u64> {
        match self.map_block(inode, u64::from(logical)) {
            BlockMapping::Physical(phys) => return Ok(phys),
            BlockMapping::Hole | BlockMapping::Unwritten => {}
        }
        if inode.flags & EXT4_EXTENTS_FL == 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let hint_group = (inode.ino.saturating_sub(1)) / self.inodes_per_group;
        let phys = self.alloc_block_locked(hint_group)?;
        if let Err(err) = self.insert_extent_locked(inode, logical, phys) {
            let _ = self.free_block_locked(phys);
            return Err(err);
        }
        inode.sectors_512 = inode
            .sectors_512
            .saturating_add((self.block_size / 512) as u64);
        Ok(phys)
    }

    fn insert_leaf_entry(node: &mut [u8], logical: u32, phys: u64) -> Result<(), ()> {
        let entries = le16(node, 2) as usize;
        let max_entries = le16(node, 4) as usize;

        // Check merge with existing adjacent extent
        for i in 0..entries {
            let off = 12 + i * 12;
            let ee_block = le32(node, off);
            let raw_len = le16(node, off + 4);
            if raw_len > 0x8000 {
                continue;
            }
            let ee_len = u32::from(raw_len);
            let ee_start = ((u64::from(le16(node, off + 6))) << 32) | u64::from(le32(node, off + 8));
            if ee_block + ee_len == logical
                && ee_start + u64::from(ee_len) == phys
                && ee_len < EXT4_EXT_MAX_LEN
            {
                put_le16(node, off + 4, (ee_len + 1) as u16);
                return Ok(());
            }
        }

        if entries >= max_entries {
            return Err(());
        }

        // Keep extents sorted by logical block
        let mut insert_pos = entries;
        for i in 0..entries {
            let off = 12 + i * 12;
            if le32(node, off) > logical {
                insert_pos = i;
                break;
            }
        }
        for i in (insert_pos..entries).rev() {
            let src = 12 + i * 12;
            let dst = 12 + (i + 1) * 12;
            let mut tmp = [0u8; 12];
            tmp.copy_from_slice(&node[src..src + 12]);
            node[dst..dst + 12].copy_from_slice(&tmp);
        }
        let off = 12 + insert_pos * 12;
        put_le32(node, off, logical);
        put_le16(node, off + 4, 1);
        put_le16(node, off + 6, ((phys >> 32) & 0xffff) as u16);
        put_le32(node, off + 8, (phys & 0xffff_ffff) as u32);
        put_le16(node, 2, (entries + 1) as u16);
        Ok(())
    }

    /// Validate an on-disk extent leaf before indexing its entries.  This is
    /// a corruption boundary check, not a substitute for single-owner
    /// serialization: a damaged/metadata-overwritten leaf must fail the job
    /// with EIO instead of panicking while freeing or extending its blocks.
    fn check_leaf_node(node: &[u8]) -> SysResult<()> {
        if node.len() < 12 || le16(node, 0) != EXTENT_MAGIC || le16(node, 6) != 0 {
            return Err(Errno::EIO);
        }
        let entries = le16(node, 2) as usize;
        let max_entries = le16(node, 4) as usize;
        if entries > max_entries || 12 + max_entries * 12 > node.len() {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn insert_extent_locked(&self, inode: &mut Inode, logical: u32, phys: u64) -> SysResult<()> {
        if le16(&inode.blocks, 0) != EXTENT_MAGIC {
            put_le16(&mut inode.blocks, 0, EXTENT_MAGIC);
            put_le16(&mut inode.blocks, 2, 0);
            put_le16(&mut inode.blocks, 4, 4);
            put_le16(&mut inode.blocks, 6, 0);
        }
        let depth = le16(&inode.blocks, 6);
        let hint_group = (inode.ino.saturating_sub(1)) / self.inodes_per_group;

        if depth == 0 {
            if Self::insert_leaf_entry(&mut inode.blocks, logical, phys).is_ok() {
                return Ok(());
            }
            // Split root (depth 0 -> depth 1) into a dedicated leaf block
            let leaf_blk = self.alloc_block_locked(hint_group)?;
            let mut leaf = vec![0u8; self.block_size];
            let max_leaf = ((self.block_size - 16) / 12) as u16;
            let old_entries = le16(&inode.blocks, 2);
            put_le16(&mut leaf, 0, EXTENT_MAGIC);
            put_le16(&mut leaf, 2, old_entries);
            put_le16(&mut leaf, 4, max_leaf);
            put_le16(&mut leaf, 6, 0);
            let copy_len = 12 * old_entries as usize;
            leaf[12..12 + copy_len].copy_from_slice(&inode.blocks[12..12 + copy_len]);
            Self::insert_leaf_entry(&mut leaf, logical, phys).map_err(|_| Errno::ENOSPC)?;
            let first_logical = le32(&leaf, 12);
            self.write_extent_block_csum(inode, &mut leaf);
            self.write_block(leaf_blk, &leaf)?;

            // Convert root into depth-1 index node
            inode.blocks.fill(0);
            put_le16(&mut inode.blocks, 0, EXTENT_MAGIC);
            put_le16(&mut inode.blocks, 2, 1);
            put_le16(&mut inode.blocks, 4, 4);
            put_le16(&mut inode.blocks, 6, 1);
            put_le32(&mut inode.blocks, 12, first_logical);
            put_le32(&mut inode.blocks, 16, (leaf_blk & 0xffff_ffff) as u32);
            put_le16(&mut inode.blocks, 20, ((leaf_blk >> 32) & 0xffff) as u16);
            inode.sectors_512 = inode
                .sectors_512
                .saturating_add((self.block_size / 512) as u64);
            return Ok(());
        }

        if depth == 1 {
            let idx_entries = le16(&inode.blocks, 2) as usize;
            let idx_max = le16(&inode.blocks, 4) as usize;
            let mut target_idx = 0usize;
            for i in 0..idx_entries {
                let off = 12 + i * 12;
                if le32(&inode.blocks, off) <= logical {
                    target_idx = i;
                }
            }
            let off = 12 + target_idx * 12;
            let leaf_blk =
                ((u64::from(le16(&inode.blocks, off + 8))) << 32) | u64::from(le32(&inode.blocks, off + 4));
            let mut leaf = self.read_block(leaf_blk);
            Self::check_leaf_node(&leaf)?;
            if Self::insert_leaf_entry(&mut leaf, logical, phys).is_ok() {
                if logical < le32(&inode.blocks, off) {
                    put_le32(&mut inode.blocks, off, logical);
                }
                self.write_extent_block_csum(inode, &mut leaf);
                self.write_block(leaf_blk, &leaf)?;
                return Ok(());
            }
            // Allocate a new leaf block if root index has space
            if idx_entries >= idx_max {
                return Err(Errno::EFBIG);
            }
            let new_leaf_blk = self.alloc_block_locked(hint_group)?;
            let mut new_leaf = vec![0u8; self.block_size];
            let max_leaf = ((self.block_size - 16) / 12) as u16;
            put_le16(&mut new_leaf, 0, EXTENT_MAGIC);
            put_le16(&mut new_leaf, 2, 0);
            put_le16(&mut new_leaf, 4, max_leaf);
            put_le16(&mut new_leaf, 6, 0);
            Self::insert_leaf_entry(&mut new_leaf, logical, phys).map_err(|_| Errno::ENOSPC)?;
            self.write_extent_block_csum(inode, &mut new_leaf);
            self.write_block(new_leaf_blk, &new_leaf)?;

            // Insert index entry sorted by logical block
            let mut pos = idx_entries;
            for i in 0..idx_entries {
                if le32(&inode.blocks, 12 + i * 12) > logical {
                    pos = i;
                    break;
                }
            }
            for i in (pos..idx_entries).rev() {
                let src = 12 + i * 12;
                let dst = 12 + (i + 1) * 12;
                let mut tmp = [0u8; 12];
                tmp.copy_from_slice(&inode.blocks[src..src + 12]);
                inode.blocks[dst..dst + 12].copy_from_slice(&tmp);
            }
            let dst = 12 + pos * 12;
            put_le32(&mut inode.blocks, dst, logical);
            put_le32(&mut inode.blocks, dst + 4, (new_leaf_blk & 0xffff_ffff) as u32);
            put_le16(&mut inode.blocks, dst + 8, ((new_leaf_blk >> 32) & 0xffff) as u16);
            put_le16(&mut inode.blocks, dst + 10, 0);
            put_le16(&mut inode.blocks, 2, (idx_entries + 1) as u16);
            inode.sectors_512 = inode
                .sectors_512
                .saturating_add((self.block_size / 512) as u64);
            return Ok(());
        }

        Err(Errno::EFBIG)
    }

    fn truncate_leaf_node(&self, node: &mut [u8], keep_blocks: u32) -> SysResult<u64> {
        let entries = le16(node, 2) as usize;
        let mut kept: Vec<[u8; 12]> = Vec::new();
        let mut freed_blocks = 0u64;

        for i in 0..entries {
            let off = 12 + i * 12;
            let ee_block = le32(node, off);
            let raw_len = le16(node, off + 4);
            let unwritten = raw_len > 0x8000;
            let len = if unwritten { raw_len - 0x8000 } else { raw_len } as u32;
            let start =
                ((u64::from(le16(node, off + 6))) << 32) | u64::from(le32(node, off + 8));

            if ee_block >= keep_blocks {
                for b in 0..u64::from(len) {
                    let _ = self.free_block_locked(start + b);
                    freed_blocks += 1;
                }
            } else if ee_block + len > keep_blocks {
                let new_len = keep_blocks - ee_block;
                for b in u64::from(new_len)..u64::from(len) {
                    let _ = self.free_block_locked(start + b);
                    freed_blocks += 1;
                }
                let mut entry = [0u8; 12];
                entry.copy_from_slice(&node[off..off + 12]);
                let encoded = if unwritten {
                    (new_len as u16) + 0x8000
                } else {
                    new_len as u16
                };
                put_le16(&mut entry, 4, encoded);
                kept.push(entry);
            } else {
                let mut entry = [0u8; 12];
                entry.copy_from_slice(&node[off..off + 12]);
                kept.push(entry);
            }
        }

        put_le16(node, 2, kept.len() as u16);
        for (i, entry) in kept.iter().enumerate() {
            node[12 + i * 12..12 + (i + 1) * 12].copy_from_slice(entry);
        }
        Ok(freed_blocks)
    }

    pub(super) fn truncate_blocks_locked(&self, inode: &mut Inode, new_size: u64) -> SysResult<()> {
        let block_size = self.block_size as u64;
        let keep_blocks = ((new_size + block_size - 1) / block_size) as u32;

        if inode.flags & EXT4_EXTENTS_FL != 0 && le16(&inode.blocks, 0) == EXTENT_MAGIC {
            let depth = le16(&inode.blocks, 6);
            let mut freed = 0u64;
            if depth == 0 {
                freed += self.truncate_leaf_node(&mut inode.blocks, keep_blocks)?;
            } else if depth == 1 {
                let idx_entries = le16(&inode.blocks, 2) as usize;
                let mut kept_idx: Vec<[u8; 12]> = Vec::new();
                for i in 0..idx_entries {
                    let off = 12 + i * 12;
                    let leaf_blk = ((u64::from(le16(&inode.blocks, off + 8))) << 32)
                        | u64::from(le32(&inode.blocks, off + 4));
                    let mut leaf = self.read_block(leaf_blk);
                    Self::check_leaf_node(&leaf)?;
                    freed += self.truncate_leaf_node(&mut leaf, keep_blocks)?;
                    if le16(&leaf, 2) == 0 {
                        let _ = self.free_block_locked(leaf_blk);
                        freed += 1;
                    } else {
                        self.write_extent_block_csum(inode, &mut leaf);
                        self.write_block(leaf_blk, &leaf)?;
                        let mut entry = [0u8; 12];
                        entry.copy_from_slice(&inode.blocks[off..off + 12]);
                        kept_idx.push(entry);
                    }
                }
                if kept_idx.is_empty() {
                    inode.blocks.fill(0);
                    put_le16(&mut inode.blocks, 0, EXTENT_MAGIC);
                    put_le16(&mut inode.blocks, 2, 0);
                    put_le16(&mut inode.blocks, 4, 4);
                    put_le16(&mut inode.blocks, 6, 0);
                } else {
                    put_le16(&mut inode.blocks, 2, kept_idx.len() as u16);
                    for (i, entry) in kept_idx.iter().enumerate() {
                        inode.blocks[12 + i * 12..12 + (i + 1) * 12].copy_from_slice(entry);
                    }
                }
            }
            let freed_sectors = freed * (self.block_size / 512) as u64;
            inode.sectors_512 = inode.sectors_512.saturating_sub(freed_sectors);
        }

        // Zero trailing bytes in the last partially-occupied block if shrinking
        let rem = (new_size % block_size) as usize;
        if new_size < inode.size && rem != 0 {
            let last_logical = new_size / block_size;
            if let BlockMapping::Physical(phys) = self.map_block(inode, last_logical) {
                let mut blk = self.read_block(phys);
                blk[rem..].fill(0);
                self.write_block(phys, &blk)?;
            }
        }

        inode.size = new_size;
        self.write_inode_locked(inode)
    }

    fn write_file_data_locked(
        &self,
        inode: &mut Inode,
        mut offset: u64,
        mut data: &[u8],
    ) -> SysResult<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let total = data.len();
        let block_size = self.block_size as u64;
        while !data.is_empty() {
            let logical = u32::try_from(offset / block_size).map_err(|_| Errno::EFBIG)?;
            let in_block = (offset % block_size) as usize;
            let count = data.len().min(self.block_size - in_block);
            let phys = self.ensure_block_mapped_locked(inode, logical)?;
            if in_block == 0 && count == self.block_size {
                self.write_block(phys, &data[..count])?;
            } else {
                let mut blk = self.read_block(phys);
                blk[in_block..in_block + count].copy_from_slice(&data[..count]);
                self.write_block(phys, &blk)?;
            }
            offset += count as u64;
            data = &data[count..];
        }
        if offset > inode.size {
            inode.size = offset;
        }
        Ok(total)
    }

    pub(super) fn write_file_at_locked(
        &self,
        inode: &mut Inode,
        offset: u64,
        data: &[u8],
    ) -> SysResult<usize> {
        self.check_writable()?;
        let before = inode.clone();
        let total = self.write_file_data_locked(inode, offset, data)?;
        if total > 0 && !Self::same_inode_metadata(&before, inode) {
            self.write_inode_locked(inode)?;
        }
        Ok(total)
    }

    fn same_inode_metadata(a: &Inode, b: &Inode) -> bool {
        a.ino == b.ino
            && a.mode == b.mode
            && a.uid == b.uid
            && a.gid == b.gid
            && a.size == b.size
            && a.blocks == b.blocks
            && a.flags == b.flags
            && a.link_count == b.link_count
            && a.inline_symlink == b.inline_symlink
            && a.sectors_512 == b.sectors_512
            && a.generation == b.generation
    }

    /// Batched worker-side data write: all pages in one job share a single
    /// inode load and a single final inode-table write instead of rewriting
    /// the inode metadata block for every 4 KiB page.
    pub(super) fn write_file_pages_batch_locked(
        &self,
        ino: u32,
        writes: &[(u64, &[u8])],
    ) -> SysResult<Inode> {
        self.check_writable()?;
        let original = self.inode(ino).ok_or(Errno::ENOENT)?;
        let mut disk = original.clone();
        let block_size = self.block_size;
        let hint_group = (disk.ino.saturating_sub(1)) / self.inodes_per_group;
        let mut wrote_any = false;
        let mut failure = None;
        let mut i = 0usize;
        while i < writes.len() {
            let (offset, data) = writes[i];
            if offset % block_size as u64 == 0
                && data.len() >= block_size
                && data.len() % block_size == 0
            {
                let start_logical = (offset / block_size as u64) as u32;
                let mut j = i;
                let mut total_blocks = 0usize;
                while j < writes.len() {
                    let (next_off, next_data) = writes[j];
                    if next_off % block_size as u64 != 0
                        || next_data.len() < block_size
                        || next_data.len() % block_size != 0
                        || next_off / block_size as u64
                            != u64::from(start_logical) + total_blocks as u64
                    {
                        break;
                    }
                    total_blocks += next_data.len() / block_size;
                    j += 1;
                }
                let all_holes = (0..total_blocks).all(|k| {
                    matches!(
                        self.map_block(&disk, u64::from(start_logical) + k as u64),
                        BlockMapping::Hole
                    )
                });
                if j > i && all_holes && total_blocks <= 16 {
                    if let Ok(phys) = self.alloc_blocks_contiguous_locked(hint_group, total_blocks)
                    {
                        let mut inserted = 0usize;
                        let mut insert_err = None;
                        for (k, &block) in phys.iter().enumerate() {
                            if let Err(err) = self.insert_extent_locked(
                                &mut disk,
                                start_logical + k as u32,
                                block,
                            ) {
                                insert_err = Some(err);
                                break;
                            }
                            inserted += 1;
                            disk.sectors_512 = disk
                                .sectors_512
                                .saturating_add((block_size / 512) as u64);
                        }
                        if let Some(err) = insert_err {
                            // Some extents may already reference the allocated
                            // blocks; never free them without removing extents.
                            // Leave the failure visible rather than corrupting
                            // metadata in a rare out-of-space split path.
                            let _ = inserted;
                            failure = Some(err);
                            break;
                        }
                        let dev_block = self.device.block_size();
                        if dev_block == 0 || block_size % dev_block != 0 {
                            failure = Some(Errno::EINVAL);
                            break;
                        }
                        let sectors_per_fs_block = (block_size / dev_block) as u64;
                        let mut batch: Vec<(u64, &[u8])> = Vec::with_capacity(total_blocks);
                        let mut data_slot = 0usize;
                        for &(_, chunk_data) in &writes[i..j] {
                            for chunk in chunk_data.chunks(block_size) {
                                batch.push((
                                    phys[data_slot].saturating_mul(sectors_per_fs_block),
                                    chunk,
                                ));
                                data_slot += 1;
                            }
                        }
                        if let Err(err) = self.device.write_blocks_batch(&batch) {
                            failure = Some(err);
                            break;
                        }
                        // The contiguous-hole batch path wrote the data blocks
                        // directly, so it must also publish the extended EOF in
                        // the inode metadata.  Without this, a file created empty
                        // and overwritten in exact full blocks kept on-disk size 0.
                        let batch_end = writes[i..j]
                            .iter()
                            .map(|(off, data)| off.saturating_add(data.len() as u64))
                            .max()
                            .unwrap_or(disk.size);
                        if batch_end > disk.size {
                            disk.size = batch_end;
                        }
                        wrote_any = true;
                        i = j;
                        continue;
                    }
                }
            }
            match self.write_file_data_locked(&mut disk, offset, data) {
                Ok(_) => {
                    wrote_any = true;
                    i += 1;
                }
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        if wrote_any && !Self::same_inode_metadata(&original, &disk) {
            self.write_inode_locked(&disk)?;
        }
        if let Some(err) = failure {
            return Err(err);
        }
        Ok(disk)
    }

    /// Inline metadata-stable variant of the batched page write.  It only
    /// accepts full-block overwrites of already mapped blocks inside the
    /// current inode size, and preflights every block before issuing any
    /// device write.  No allocation, bitmap, extent or inode metadata state is
    /// modified; a caller holding the Ext4 transaction owner/reservation may
    /// therefore execute this data-only write without the single owner queue.
    pub(super) fn write_file_pages_inplace_locked(
        &self,
        ino: u32,
        writes: &[(u64, &[u8])],
        dirty_sectors: &[u16],
    ) -> SysResult<bool> {
        self.check_writable()?;
        if writes.is_empty() {
            return Ok(true);
        }
        if writes.len() != dirty_sectors.len() {
            return Ok(false);
        }
        let disk = self.inode(ino).ok_or(Errno::ENOENT)?;
        let block_size = self.block_size;
        let dev_block = self.device.block_size();
        if dev_block != 512 || block_size % 512 != 0 {
            return Ok(false);
        }
        let sectors_per_fs_block = (block_size / 512) as u64;
        let mut batch: Vec<(u64, &[u8])> = Vec::with_capacity(writes.len());
        for (idx, &(offset, data)) in writes.iter().enumerate() {
            if offset % block_size as u64 != 0 || data.len() != block_size {
                return Ok(false);
            }
            let mask = dirty_sectors[idx];
            if mask == 0 || (mask as u64) >> sectors_per_fs_block != 0 {
                return Ok(false);
            }
            let end = offset
                .checked_add(data.len() as u64)
                .ok_or(Errno::EFBIG)?;
            if end > disk.size {
                return Ok(false);
            }
            let logical = u32::try_from(offset / block_size as u64).map_err(|_| Errno::EFBIG)?;
            let phys = match self.map_block(&disk, u64::from(logical)) {
                BlockMapping::Physical(phys) => phys,
                BlockMapping::Hole | BlockMapping::Unwritten => return Ok(false),
            };
            let base = phys.saturating_mul(sectors_per_fs_block);
            let mut bit = 0usize;
            while bit < sectors_per_fs_block as usize {
                if mask & (1u16 << bit) == 0 {
                    bit += 1;
                    continue;
                }
                let start = bit;
                while bit < sectors_per_fs_block as usize && mask & (1u16 << bit) != 0 {
                    bit += 1;
                }
                batch.push((
                    base + start as u64,
                    &data[start * 512..bit * 512],
                ));
            }
        }
        self.device.write_blocks_batch(&batch)?;
        Ok(true)
    }

    fn dir_add_entry_locked(
        &self,
        dir: &mut Inode,
        name: &str,
        child_ino: u32,
        ftype: u8,
    ) -> SysResult<()> {
        let name_bytes = name.as_bytes();
        if name_bytes.is_empty() || name_bytes.len() > 255 {
            return Err(Errno::ENAMETOOLONG);
        }
        // If directory uses HTree index flag, clear it so linear scan stays consistent
        if dir.flags & EXT4_INODE_FLAG_INDEX != 0 {
            dir.flags &= !EXT4_INODE_FLAG_INDEX;
        }
        let need = dir_entry_min_len(name_bytes.len());
        let block_size = self.block_size;
        let num_blocks = ((dir.size + block_size as u64 - 1) / block_size as u64) as u32;

        for logical in 0..num_blocks {
            let phys = match self.map_block(dir, u64::from(logical)) {
                BlockMapping::Physical(p) => p,
                _ => continue,
            };
            let mut blk = self.read_block(phys);
            let limit = if has_dir_csum_tail(&blk) {
                block_size - 12
            } else {
                block_size
            };
            let mut off = 0usize;
            while off + 8 <= limit {
                let ino = le32(&blk, off);
                let rec_len = le16(&blk, off + 4) as usize;
                let nlen = blk[off + 6] as usize;
                if rec_len < 8 || off + rec_len > limit {
                    break;
                }
                if ino == 0 && rec_len >= need {
                    put_le32(&mut blk, off, child_ino);
                    put_le16(&mut blk, off + 4, rec_len as u16);
                    blk[off + 6] = name_bytes.len() as u8;
                    blk[off + 7] = ftype;
                    blk[off + 8..off + 8 + name_bytes.len()].copy_from_slice(name_bytes);
                    self.write_dir_block_csum(dir, &mut blk);
                    self.write_block(phys, &blk)?;
                    self.write_inode_locked(dir)?;
                    self.invalidate_dir_caches(dir.ino);
                    return Ok(());
                }
                let used = dir_entry_min_len(nlen);
                if ino != 0 && rec_len >= used + need {
                    let new_off = off + used;
                    let new_rec_len = rec_len - used;
                    put_le16(&mut blk, off + 4, used as u16);
                    put_le32(&mut blk, new_off, child_ino);
                    put_le16(&mut blk, new_off + 4, new_rec_len as u16);
                    blk[new_off + 6] = name_bytes.len() as u8;
                    blk[new_off + 7] = ftype;
                    blk[new_off + 8..new_off + 8 + name_bytes.len()].copy_from_slice(name_bytes);
                    self.write_dir_block_csum(dir, &mut blk);
                    self.write_block(phys, &blk)?;
                    self.write_inode_locked(dir)?;
                    self.invalidate_dir_caches(dir.ino);
                    return Ok(());
                }
                off += rec_len;
            }
        }

        // Append a new directory block
        let phys = self.ensure_block_mapped_locked(dir, num_blocks)?;
        let mut blk = vec![0u8; block_size];
        let rec_len = if self.has_metadata_csum() {
            let tail_off = block_size - 12;
            put_le32(&mut blk, tail_off, 0);
            put_le16(&mut blk, tail_off + 4, 12);
            blk[tail_off + 6] = 0;
            blk[tail_off + 7] = EXT4_FT_DIR_CSUM;
            tail_off
        } else {
            block_size
        };
        put_le32(&mut blk, 0, child_ino);
        put_le16(&mut blk, 4, rec_len as u16);
        blk[6] = name_bytes.len() as u8;
        blk[7] = ftype;
        blk[8..8 + name_bytes.len()].copy_from_slice(name_bytes);
        self.write_dir_block_csum(dir, &mut blk);
        self.write_block(phys, &blk)?;
        dir.size = (u64::from(num_blocks) + 1) * block_size as u64;
        self.write_inode_locked(dir)?;
        self.invalidate_dir_caches(dir.ino);
        Ok(())
    }

    fn dir_remove_entry_locked(&self, dir: &mut Inode, name: &str) -> SysResult<(u32, u8)> {
        let block_size = self.block_size;
        let num_blocks = ((dir.size + block_size as u64 - 1) / block_size as u64) as u32;
        for logical in 0..num_blocks {
            let phys = match self.map_block(dir, u64::from(logical)) {
                BlockMapping::Physical(p) => p,
                _ => continue,
            };
            let mut blk = self.read_block(phys);
            let limit = if has_dir_csum_tail(&blk) {
                block_size - 12
            } else {
                block_size
            };
            let mut off = 0usize;
            let mut prev_off: Option<usize> = None;
            while off + 8 <= limit {
                let ino = le32(&blk, off);
                let rec_len = le16(&blk, off + 4) as usize;
                let nlen = blk[off + 6] as usize;
                let ftype = blk[off + 7];
                if rec_len < 8 || off + rec_len > limit {
                    break;
                }
                if ino != 0 && off + 8 + nlen <= limit && &blk[off + 8..off + 8 + nlen] == name.as_bytes() {
                    if let Some(prev) = prev_off {
                        let prev_len = le16(&blk, prev + 4) as usize;
                        put_le16(&mut blk, prev + 4, (prev_len + rec_len) as u16);
                    } else {
                        put_le32(&mut blk, off, 0);
                    }
                    self.write_dir_block_csum(dir, &mut blk);
                    self.write_block(phys, &blk)?;
                    self.invalidate_dir_caches(dir.ino);
                    return Ok((ino, ftype));
                }
                prev_off = Some(off);
                off += rec_len;
            }
        }
        Err(Errno::ENOENT)
    }

    fn dir_replace_entry_ino_locked(
        &self,
        dir: &Inode,
        name: &str,
        new_ino: u32,
        new_ftype: u8,
    ) -> SysResult<()> {
        let block_size = self.block_size;
        let num_blocks = ((dir.size + block_size as u64 - 1) / block_size as u64) as u32;
        for logical in 0..num_blocks {
            let phys = match self.map_block(dir, u64::from(logical)) {
                BlockMapping::Physical(p) => p,
                _ => continue,
            };
            let mut blk = self.read_block(phys);
            let limit = if has_dir_csum_tail(&blk) {
                block_size - 12
            } else {
                block_size
            };
            let mut off = 0usize;
            while off + 8 <= limit {
                let ino = le32(&blk, off);
                let rec_len = le16(&blk, off + 4) as usize;
                let nlen = blk[off + 6] as usize;
                if rec_len < 8 || off + rec_len > limit {
                    break;
                }
                if ino != 0 && off + 8 + nlen <= limit && &blk[off + 8..off + 8 + nlen] == name.as_bytes() {
                    put_le32(&mut blk, off, new_ino);
                    blk[off + 7] = new_ftype;
                    self.write_dir_block_csum(dir, &mut blk);
                    self.write_block(phys, &blk)?;
                    self.invalidate_dir_caches(dir.ino);
                    return Ok(());
                }
                off += rec_len;
            }
        }
        Err(Errno::ENOENT)
    }

    fn init_empty_dir_block_locked(&self, dir: &mut Inode, parent_ino: u32) -> SysResult<()> {
        let phys = self.ensure_block_mapped_locked(dir, 0)?;
        let block_size = self.block_size;
        let mut blk = vec![0u8; block_size];
        let limit = if self.has_metadata_csum() {
            let tail_off = block_size - 12;
            put_le32(&mut blk, tail_off, 0);
            put_le16(&mut blk, tail_off + 4, 12);
            blk[tail_off + 6] = 0;
            blk[tail_off + 7] = EXT4_FT_DIR_CSUM;
            tail_off
        } else {
            block_size
        };
        // "." entry (12 bytes)
        put_le32(&mut blk, 0, dir.ino);
        put_le16(&mut blk, 4, 12);
        blk[6] = 1;
        blk[7] = EXT4_FT_DIR;
        blk[8] = b'.';
        // ".." entry (rest of block)
        put_le32(&mut blk, 12, parent_ino);
        put_le16(&mut blk, 16, (limit - 12) as u16);
        blk[18] = 2;
        blk[19] = EXT4_FT_DIR;
        blk[20] = b'.';
        blk[21] = b'.';
        self.write_dir_block_csum(dir, &mut blk);
        self.write_block(phys, &blk)?;
        dir.size = block_size as u64;
        self.write_inode_locked(dir)
    }

    fn dir_is_empty_locked(&self, dir: &Inode) -> bool {
        self.read_directory(dir)
            .iter()
            .all(|(name, _, _)| name == "." || name == "..")
    }

    // --- High-level locked operations called by Ext4Inode ---

    fn validate_entry_name(name: &str, reject_slash: bool) -> SysResult<()> {
        if name.is_empty() || name == "." || name == ".." || (reject_slash && name.contains('/')) {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    fn open_dir_locked(&self, dir_ino: u32) -> SysResult<Inode> {
        let dir = self.inode(dir_ino).ok_or(Errno::ENOENT)?;
        if !dir.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        Ok(dir)
    }

    fn open_dir_for_insert_locked(&self, dir_ino: u32, name: &str) -> SysResult<Inode> {
        let dir = self.open_dir_locked(dir_ino)?;
        if self.lookup_child_uncached(&dir, name).is_some() {
            return Err(Errno::EEXIST);
        }
        Ok(dir)
    }

    pub(super) fn create_child(
        self: &Arc<Self>,
        dir_ino: u32,
        name: &str,
        spec: CreateSpec,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        match self.submit_txn_job(super::txn::JobKind::Create {
            storage: Arc::downgrade(self),
            dir: dir_ino,
            name: name.into(),
            spec,
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn create_child_locked_job(&self, dir_ino: u32, name: &str, spec: CreateSpec) -> SysResult<Inode> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        let mut dir = self.open_dir_for_insert_locked(dir_ino, name)?;
        let is_dir = spec.kind == FileType::Directory;
        let mode = file_type_mode_bits(spec.kind) | (spec.mode & 0o7777);
        let hint_group = (dir_ino.saturating_sub(1)) / self.inodes_per_group;
        let mut child = self.alloc_inode_locked(hint_group, mode, spec.uid, spec.gid, is_dir)?;
        if is_dir {
            if let Err(err) = self.init_empty_dir_block_locked(&mut child, dir_ino) {
                let _ = self.free_inode_locked(child.ino, true);
                return Err(err);
            }
            dir.link_count = dir.link_count.saturating_add(1);
        }
        let ftype = file_type_to_ext4_ft(spec.kind);
        if let Err(err) = self.dir_add_entry_locked(&mut dir, name, child.ino, ftype) {
            if is_dir {
                dir.link_count = dir.link_count.saturating_sub(1);
                let _ = self.write_inode_locked(&dir);
            }
            let _ = self.free_inode_locked(child.ino, is_dir);
            return Err(err);
        }
        Ok(child)
    }

    pub(super) fn create_symlink(
        self: &Arc<Self>,
        dir_ino: u32,
        name: &str,
        target: &[u8],
        uid: u32,
        gid: u32,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        if target.is_empty() || target.len() >= 4096 || target.contains(&0) {
            return Err(Errno::EINVAL);
        }
        match self.submit_txn_job(super::txn::JobKind::CreateSymlink {
            storage: Arc::downgrade(self),
            dir: dir_ino,
            name: name.into(),
            target: target.into(),
            uid,
            gid,
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn create_symlink_locked_job(
        &self,
        dir_ino: u32,
        name: &str,
        target: &[u8],
        uid: u32,
        gid: u32,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        if target.is_empty() || target.len() >= 4096 || target.contains(&0) {
            return Err(Errno::EINVAL);
        }
        let mut dir = self.open_dir_for_insert_locked(dir_ino, name)?;
        let hint_group = (dir_ino.saturating_sub(1)) / self.inodes_per_group;
        let mut child = self.alloc_inode_locked(hint_group, 0o120777, uid, gid, false)?;
        if target.len() <= 60 {
            child.flags &= !EXT4_EXTENTS_FL;
            child.blocks.fill(0);
            child.blocks[..target.len()].copy_from_slice(target);
            child.size = target.len() as u64;
            child.inline_symlink = true;
            child.sectors_512 = 0;
            self.write_inode_locked(&child)?;
        } else if let Err(err) = self.write_file_at_locked(&mut child, 0, target) {
            let _ = self.free_inode_locked(child.ino, false);
            return Err(err);
        }
        if let Err(err) = self.dir_add_entry_locked(&mut dir, name, child.ino, EXT4_FT_SYMLINK) {
            let _ = self.free_inode_locked(child.ino, false);
            return Err(err);
        }
        Ok(child)
    }

    pub(super) fn link_entry(
        self: &Arc<Self>,
        dir_ino: u32,
        name: &str,
        target_ino: u32,
    ) -> SysResult<u16> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        match self.submit_txn_job(super::txn::JobKind::Link {
            storage: Arc::downgrade(self),
            dir: dir_ino,
            name: name.into(),
            target_ino,
        })? {
            super::txn::JobValue::Links(links) => Ok(links),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn link_entry_locked_job(&self, dir_ino: u32, name: &str, target_ino: u32) -> SysResult<u16> {
        self.check_writable()?;
        Self::validate_entry_name(name, true)?;
        let mut dir = self.open_dir_for_insert_locked(dir_ino, name)?;
        let mut target = self.inode(target_ino).ok_or(Errno::ENOENT)?;
        if target.is_dir() {
            return Err(Errno::EPERM);
        }
        let kind = FileType::from_mode(target.mode).unwrap_or(FileType::Regular);
        target.link_count = target.link_count.checked_add(1).ok_or(Errno::EMLINK)?;
        self.dir_add_entry_locked(&mut dir, name, target.ino, file_type_to_ext4_ft(kind))?;
        self.write_inode_locked(&target)?;
        Ok(target.link_count)
    }

    /// Removes a directory entry and decrements target's link count.
    /// Returns `(target_ino, new_link_count, is_dir)`.
    pub(super) fn unlink_entry(
        self: &Arc<Self>,
        dir_ino: u32,
        name: &str,
        is_dir: bool,
    ) -> SysResult<(u32, u16, bool)> {
        self.check_writable()?;
        Self::validate_entry_name(name, false)?;
        match self.submit_txn_job(super::txn::JobKind::Unlink {
            storage: Arc::downgrade(self),
            dir: dir_ino,
            name: name.into(),
            is_dir,
        })? {
            super::txn::JobValue::Unlink { ino, links, is_dir } => Ok((ino, links, is_dir)),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn unlink_entry_locked_job(
        &self,
        dir_ino: u32,
        name: &str,
        is_dir: bool,
    ) -> SysResult<(u32, u16, bool)> {
        self.check_writable()?;
        Self::validate_entry_name(name, false)?;
        let mut dir = self.open_dir_locked(dir_ino)?;
        let mut target = self.lookup_child_uncached(&dir, name).ok_or(Errno::ENOENT)?;
        if is_dir {
            if !target.is_dir() {
                return Err(Errno::ENOTDIR);
            }
            if !self.dir_is_empty_locked(&target) {
                return Err(Errno::ENOTEMPTY);
            }
        } else if target.is_dir() {
            return Err(Errno::EISDIR);
        }

        self.dir_remove_entry_locked(&mut dir, name)?;
        if is_dir {
            dir.link_count = dir.link_count.saturating_sub(1);
            self.write_inode_locked(&dir)?;
            target.link_count = 0;
        } else {
            target.link_count = target.link_count.saturating_sub(1);
        }
        self.write_inode_locked(&target)?;
        Ok((target.ino, target.link_count, target.is_dir()))
    }

    fn exchange_entries_locked(
        &self,
        old: (&Inode, &str, &Inode),
        new: (&Inode, &str, &Inode),
    ) -> SysResult<()> {
        let (old_dir, old_name, src) = old;
        let (new_dir, new_name, dst) = new;
        if src.ino == dst.ino {
            return Ok(());
        }
        let file_type = |entry: &Inode| {
            file_type_to_ext4_ft(FileType::from_mode(entry.mode).unwrap_or(FileType::Regular))
        };
        let mut edits = Vec::with_capacity(4);
        edits.push((old_dir, old_name, src.ino, file_type(src), dst.ino, file_type(dst)));
        edits.push((new_dir, new_name, dst.ino, file_type(dst), src.ino, file_type(src)));
        let cross_dir = old_dir.ino != new_dir.ino;
        if cross_dir && src.is_dir() {
            edits.push((src, "..", old_dir.ino, EXT4_FT_DIR, new_dir.ino, EXT4_FT_DIR));
        }
        if cross_dir && dst.is_dir() {
            edits.push((dst, "..", new_dir.ino, EXT4_FT_DIR, old_dir.ino, EXT4_FT_DIR));
        }
        let mut parents = None;
        if cross_dir && src.is_dir() != dst.is_dir() {
            let (loses, gains) = if src.is_dir() { (old_dir, new_dir) } else { (new_dir, old_dir) };
            let mut lose = loses.clone();
            let mut gain = gains.clone();
            lose.link_count = lose.link_count.saturating_sub(1);
            gain.link_count = gain.link_count.checked_add(1).ok_or(Errno::EMLINK)?;
            parents = Some((loses, gains, lose, gain));
        }

        let mut applied = 0;
        let result = (|| {
            for &(dir, name, _, _, ino, kind) in &edits {
                applied += 1;
                self.dir_replace_entry_ino_locked(dir, name, ino, kind)?;
            }
            if let Some((_, _, lose, gain)) = &parents {
                self.write_inode_locked(lose)?;
                self.write_inode_locked(gain)?;
            }
            Ok(())
        })();
        if result.is_err() {
            if applied == edits.len() {
                if let Some((loses, gains, _, _)) = &parents {
                    let _ = self.write_inode_locked(loses);
                    let _ = self.write_inode_locked(gains);
                }
            }
            for &(dir, name, ino, kind, _, _) in edits[..applied].iter().rev() {
                let _ = self.dir_replace_entry_ino_locked(dir, name, ino, kind);
            }
        }
        result
    }

    pub(super) fn rename_entry(
        self: &Arc<Self>,
        old_dir_ino: u32,
        old_name: &str,
        new_dir_ino: u32,
        new_name: &str,
        flags: u32,
    ) -> SysResult<Option<(u32, u16, bool)>> {
        self.check_writable()?;
        if old_name.is_empty() || new_name.is_empty() || old_name == "." || old_name == ".."
            || new_name == "." || new_name == ".."
        {
            return Err(Errno::EINVAL);
        }
        if !matches!(flags, 0 | RENAME_NOREPLACE | RENAME_EXCHANGE) {
            return Err(Errno::EINVAL);
        }
        match self.submit_txn_job(super::txn::JobKind::Rename {
            storage: Arc::downgrade(self),
            old_dir: old_dir_ino,
            old_name: old_name.into(),
            new_dir: new_dir_ino,
            new_name: new_name.into(),
            flags,
        })? {
            super::txn::JobValue::Rename(result) => Ok(result),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn rename_entry_locked_job(
        &self,
        old_dir_ino: u32,
        old_name: &str,
        new_dir_ino: u32,
        new_name: &str,
        flags: u32,
    ) -> SysResult<Option<(u32, u16, bool)>> {
        self.check_writable()?;
        if old_name.is_empty() || new_name.is_empty() || old_name == "." || old_name == ".."
            || new_name == "." || new_name == ".."
        {
            return Err(Errno::EINVAL);
        }
        if !matches!(flags, 0 | RENAME_NOREPLACE | RENAME_EXCHANGE) {
            return Err(Errno::EINVAL);
        }
        let mut old_dir = self.inode(old_dir_ino).ok_or(Errno::ENOENT)?;
        let mut new_dir = if old_dir_ino == new_dir_ino {
            old_dir.clone()
        } else {
            self.inode(new_dir_ino).ok_or(Errno::ENOENT)?
        };
        if !old_dir.is_dir() || !new_dir.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let src = self.lookup_child_uncached(&old_dir, old_name).ok_or(Errno::ENOENT)?;
        let existing = self.lookup_child_uncached(&new_dir, new_name);
        if flags == RENAME_EXCHANGE {
            let dst = existing.ok_or(Errno::ENOENT)?;
            self.exchange_entries_locked((&old_dir, old_name, &src), (&new_dir, new_name, &dst))?;
            return Ok(None);
        }
        if let Some(ref dst) = existing {
            if flags & RENAME_NOREPLACE != 0 {
                return Err(Errno::EEXIST);
            }
            if dst.ino == src.ino {
                return Ok(None);
            }
            if src.is_dir() && !dst.is_dir() {
                return Err(Errno::ENOTDIR);
            }
            if !src.is_dir() && dst.is_dir() {
                return Err(Errno::EISDIR);
            }
            if dst.is_dir() && !self.dir_is_empty_locked(dst) {
                return Err(Errno::ENOTEMPTY);
            }
        }

        let src_kind = FileType::from_mode(src.mode).unwrap_or(FileType::Regular);
        let src_ft = file_type_to_ext4_ft(src_kind);

        let mut displaced = None;
        if let Some(mut dst) = existing {
            self.dir_replace_entry_ino_locked(&new_dir, new_name, src.ino, src_ft)?;
            if dst.is_dir() {
                dst.link_count = 0;
            } else {
                dst.link_count = dst.link_count.saturating_sub(1);
            }
            self.write_inode_locked(&dst)?;
            displaced = Some((dst.ino, dst.link_count, dst.is_dir()));
        } else {
            self.dir_add_entry_locked(&mut new_dir, new_name, src.ino, src_ft)?;
            if old_dir_ino == new_dir_ino {
                old_dir = new_dir.clone();
            }
        }

        self.dir_remove_entry_locked(&mut old_dir, old_name)?;
        if src.is_dir() && old_dir_ino != new_dir_ino {
            let _ = self.dir_replace_entry_ino_locked(&src, "..", new_dir_ino, EXT4_FT_DIR);
            old_dir.link_count = old_dir.link_count.saturating_sub(1);
            self.write_inode_locked(&old_dir)?;
            if displaced.is_none() {
                new_dir.link_count = new_dir.link_count.saturating_add(1);
                self.write_inode_locked(&new_dir)?;
            }
        }
        Ok(displaced)
    }

    pub(super) fn update_inode_meta(
        self: &Arc<Self>,
        ino: u32,
        patch: MetaPatch,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        match self.submit_txn_job(super::txn::JobKind::UpdateMeta {
            storage: Arc::downgrade(self),
            ino,
            patch,
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn update_inode_meta_locked_job(&self, ino: u32, patch: MetaPatch) -> SysResult<Inode> {
        self.check_writable()?;
        let mut disk = self.inode(ino).ok_or(Errno::ENOENT)?;
        disk.mode = patch.updated_mode(disk.mode, disk.metadata(self.id as u64).kind);
        if let Some(uid) = patch.uid {
            disk.uid = uid;
        }
        if let Some(gid) = patch.gid {
            disk.gid = gid;
        }
        if let Some(size) = patch.size {
            self.truncate_blocks_locked(&mut disk, size)?;
        } else {
            self.write_inode_locked(&disk)?;
        }
        Ok(disk)
    }

    pub(super) fn fallocate_inode(
        self: &Arc<Self>,
        ino: u32,
        offset: u64,
        length: u64,
        keep_size: bool,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        match self.submit_txn_job(super::txn::JobKind::Fallocate {
            storage: Arc::downgrade(self),
            ino,
            offset,
            length,
            keep_size,
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn fallocate_inode_locked_job(
        &self,
        ino: u32,
        offset: u64,
        length: u64,
        keep_size: bool,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        let mut disk = self.inode(ino).ok_or(Errno::ENOENT)?;
        if !disk.is_file() {
            return Err(Errno::ENODEV);
        }
        let end = offset.checked_add(length).ok_or(Errno::EFBIG)?;
        let block_size = self.block_size as u64;
        let first_blk = offset / block_size;
        let last_blk = (end + block_size - 1) / block_size;
        for logical in first_blk..last_blk {
            let l = u32::try_from(logical).map_err(|_| Errno::EFBIG)?;
            self.ensure_block_mapped_locked(&mut disk, l)?;
        }
        if !keep_size && end > disk.size {
            disk.size = end;
        }
        self.write_inode_locked(&disk)?;
        Ok(disk)
    }

    /// Acquire the global Ext4 write transaction lock and, in the kernel,
    /// record how long the acquiring task waited for it, split by its I/O
    /// class. This is the H1 attribution probe for the mechanism model v2:
    /// block-layer priority cannot hide time spent queued on this lock.
    #[allow(dead_code)]
    #[cfg_attr(feature = "lockdep", track_caller)]
    fn lock_write(&self) -> hx_sync::SleepMutexGuard<'_, ()> {
        #[cfg(target_os = "none")]
        let (class, start) = (crate::fs::qos::current_io_class(), crate::arch::read_ticks());
        let guard = self.write_lock.lock();
        #[cfg(target_os = "none")]
        {
            let waited = crate::arch::read_ticks().saturating_sub(start);
            if waited != 0 {
                use crate::fs::latency::WaitKind;
                let kind = match class {
                    crate::fs::qos::IoClass::Background => WaitKind::Ext4WriteLockBackground,
                    crate::fs::qos::IoClass::Normal => WaitKind::Ext4WriteLockNormal,
                    crate::fs::qos::IoClass::Critical => WaitKind::Ext4WriteLockCritical,
                };
                crate::fs::latency::record(kind, waited);
            }
        }
        guard
    }

    /// Submit a WriteRange job and sleep on its result.  No EXT4 write lock or
    /// inode lock is held while the caller waits; the owned job buffer keeps
    /// the data alive until the single transaction worker completes it.
    pub(super) fn write_file_range(
        self: &Arc<Self>,
        ino: u32,
        offset: u64,
        data: &[u8],
    ) -> SysResult<Inode> {
        self.check_writable()?;
        if super::txn::in_txn_worker_context() {
            return self.write_file_range_locked_job(ino, offset, data);
        }
        match self.submit_txn_job(super::txn::JobKind::WriteRange {
            storage: Arc::downgrade(self),
            ino,
            offset,
            data: data.to_vec().into_boxed_slice(),
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    /// Worker side of WriteRange: the old synchronous implementation, still
    /// taking the global write transaction lock for the duration of this job.
    pub(super) fn write_file_range_locked_job(
        &self,
        ino: u32,
        offset: u64,
        data: &[u8],
    ) -> SysResult<Inode> {
        self.check_writable()?;
        let mut disk = self.inode(ino).ok_or(Errno::ENOENT)?;
        self.write_file_at_locked(&mut disk, offset, data)?;
        Ok(disk)
    }

    pub(super) fn truncate_inode(
        self: &Arc<Self>,
        ino: u32,
        new_size: u64,
    ) -> SysResult<Inode> {
        self.check_writable()?;
        match self.submit_txn_job(super::txn::JobKind::Truncate {
            storage: Arc::downgrade(self),
            ino,
            size: new_size,
        })? {
            super::txn::JobValue::Inode(inode) => Ok(inode),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(super) fn truncate_inode_locked_job(&self, ino: u32, new_size: u64) -> SysResult<Inode> {
        self.check_writable()?;
        let mut disk = self.inode(ino).ok_or(Errno::ENOENT)?;
        self.truncate_blocks_locked(&mut disk, new_size)?;
        Ok(disk)
    }

    pub(super) fn reclaim_unlinked_inode(self: &Arc<Self>, ino: u32, is_dir: bool) {
        if self.readonly {
            return;
        }
        let _ = self.submit_txn_job(super::txn::JobKind::ReclaimInode {
            storage: Arc::downgrade(self),
            ino,
            is_dir,
        });
    }

    pub(super) fn reclaim_unlinked_inode_locked_job(&self, ino: u32, is_dir: bool) -> SysResult<()> {
        let _ = self.free_inode_locked(ino, is_dir);
        Ok(())
    }

    fn lookup_child_uncached(&self, dir: &Inode, name: &str) -> Option<Inode> {
        let entries = self.read_directory(dir);
        let (_, ino, _) = entries.iter().find(|(child, _, _)| child == name)?;
        self.inode(*ino)
    }

    pub(super) fn invalidate_dir_caches(&self, dir_ino: u32) {
        self.directory_cache
            .lock()
            .retain(|(ino, _)| *ino != dir_ino);
        self.lookup_cache
            .lock()
            .retain(|(parent, _, _)| *parent != dir_ino);
    }
}
