use super::{errno, page_cache, PersistentNode};
use crate::config::PAGE_SIZE;
use crate::mm::{copy_live_bytes, zero_live_bytes, PhysPageNumExt};
use core::ops::Range;
use hx_abi::SysResult;
use hx_vfs_core::{CacheAccess, PageCacheView};

fn page_range(offset: usize, length: usize) -> Range<u64> {
    let end = offset.saturating_add(length);
    let start = (offset / PAGE_SIZE) as u64;
    let end_page = (end / PAGE_SIZE + usize::from(end % PAGE_SIZE != 0)) as u64;
    start..end_page
}

impl PersistentNode {
    pub(super) fn read_cached_at(
        &self,
        mut offset: usize,
        mut out: &mut [u8],
        mut access: CacheAccess,
    ) -> usize {
        let size = self.inode.size();
        let count = size.saturating_sub(offset).min(out.len());
        out = &mut out[..count];
        let cache = self.cache.as_ref();
        while !out.is_empty() {
            let page_offset = offset % PAGE_SIZE;
            let n = out.len().min(PAGE_SIZE - page_offset);
            let page = cache.and_then(|c| {
                c.get_or_load_frame((offset / PAGE_SIZE) as u64, access)
                    .ok()
                    .flatten()
            });
            if let Some(page) = page {
                unsafe {
                    copy_live_bytes(page.ppn.bytes_ptr().add(page_offset), out.as_mut_ptr(), n)
                };
            } else {
                self.inode.read_at(offset, &mut out[..n]);
            }
            out = &mut out[n..];
            offset += n;
            if let CacheAccess::Read {
                continuing_page, ..
            } = &mut access
            {
                *continuing_page = false;
            }
        }
        count
    }

    fn zero_tail(&self, offset: usize) {
        let page_offset = offset % PAGE_SIZE;
        if page_offset != 0 {
            if let Some(page) = self
                .cache
                .as_ref()
                .and_then(|c| c.resident_frame((offset / PAGE_SIZE) as u64))
            {
                unsafe {
                    zero_live_bytes(
                        page.ppn.bytes_ptr().add(page_offset),
                        PAGE_SIZE - page_offset,
                    )
                };
            }
        }
    }

    pub(super) fn write_cached_at(&self, offset: usize, input: &[u8]) -> SysResult<usize> {
        let old_size = self.inode.size();
        let written = self.inode.try_write_at(offset, input).map_err(errno)?;
        if written == 0 {
            return Ok(0);
        }
        if offset > old_size {
            self.zero_tail(old_size);
        }
        let mut remaining = &input[..written];
        let mut offset = offset;
        let cache = self.cache.as_ref();
        while !remaining.is_empty() {
            let page_offset = offset % PAGE_SIZE;
            let count = remaining.len().min(PAGE_SIZE - page_offset);
            if let Some(page) = cache.and_then(|c| c.resident_frame((offset / PAGE_SIZE) as u64)) {
                unsafe {
                    copy_live_bytes(
                        remaining.as_ptr(),
                        page.ppn.bytes_ptr().add(page_offset),
                        count,
                    )
                };
            }
            offset += count;
            remaining = &remaining[count..];
        }
        Ok(written)
    }

    pub(super) fn resize(&self, size: usize) -> SysResult<()> {
        let old_size = self.inode.size();
        if size == old_size {
            return Ok(());
        }
        self.inode.resize(size).map_err(errno)?;
        self.zero_tail(size.min(old_size));
        if size < old_size {
            let first = size / PAGE_SIZE + usize::from(size % PAGE_SIZE != 0);
            if let Some(cache) = &self.cache {
                cache.truncate_from(first as u64);
            } else {
                page_cache::discard_inode_pages(self.fs_id, self.inode.id(), first as u64);
            }
            crate::task::invalidate_file_pages(self.identity(), first * PAGE_SIZE);
        }
        Ok(())
    }

    pub(super) fn writeback(&self, offset: usize, length: usize) -> SysResult<()> {
        let Some(cache) = &self.cache else {
            return Ok(());
        };
        let pages = page_range(offset, length);
        cache.flush_range(pages.start, pages.end)
    }

    pub(super) fn finish_writeback(&self, offset: usize, length: usize) {
        if let Some(cache) = &self.cache {
            let pages = page_range(offset, length);
            cache.finish_flush(pages.start, pages.end);
        }
    }
}
