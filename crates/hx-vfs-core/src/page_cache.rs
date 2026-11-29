use alloc::boxed::Box;
use alloc::sync::Arc;
use core::any::Any;
use core::sync::atomic::{AtomicBool, Ordering};
use hx_abi::SysResult;
use hx_mm_types::{PhysPageNum, PAGE_SIZE};
use hx_sync::IrqSpinLock;

use crate::{CacheAccess, PageCacheStats};

/// Backing storage for a single 4 KiB [`CachedPage`].
///
/// In the kernel (`os/src/fs/page_cache.rs`), this wraps a physical `Arc<FrameTracker>`
/// and exposes its [`PhysPageNum`] for zero-copy `mmap`; on the host (`cargo test`),
/// [`HeapPageBacking`] provides a safe heap-allocated 4 KiB page.
pub trait CachedPageBacking: Send + Sync + Any {
    /// Physical page number when backed by a physical kernel frame (`None` on host mock).
    fn ppn(&self) -> Option<PhysPageNum> {
        None
    }

    /// Reads bytes from `[offset..offset + dst.len()]` inside this 4 KiB page.
    fn read_bytes(&self, offset: usize, dst: &mut [u8]) -> usize;

    /// Writes `src` into `[offset..offset + src.len()]` inside this 4 KiB page.
    fn write_bytes(&self, offset: usize, src: &[u8]) -> usize;

    /// Zeroes `[offset..offset + len]` inside this 4 KiB page.
    fn zero_range(&self, offset: usize, len: usize);

    /// Downcast handle for kernel consumers (e.g. retrieving `Arc<FrameTracker>` for `mmap`).
    fn as_any(&self) -> &dyn Any;
}

/// Safe heap-backed 4 KiB page implementation for host tests and in-memory filesystems.
pub struct HeapPageBacking {
    data: IrqSpinLock<Box<[u8; PAGE_SIZE]>>,
}

impl HeapPageBacking {
    pub fn new_zeroed() -> Self {
        Self {
            data: IrqSpinLock::new(Box::new([0u8; PAGE_SIZE])),
        }
    }
}

impl CachedPageBacking for HeapPageBacking {
    fn read_bytes(&self, offset: usize, dst: &mut [u8]) -> usize {
        if offset >= PAGE_SIZE || dst.is_empty() {
            return 0;
        }
        let n = dst.len().min(PAGE_SIZE - offset);
        let guard = self.data.lock();
        dst[..n].copy_from_slice(&guard[offset..offset + n]);
        n
    }

    fn write_bytes(&self, offset: usize, src: &[u8]) -> usize {
        if offset >= PAGE_SIZE || src.is_empty() {
            return 0;
        }
        let n = src.len().min(PAGE_SIZE - offset);
        let mut guard = self.data.lock();
        guard[offset..offset + n].copy_from_slice(&src[..n]);
        n
    }

    fn zero_range(&self, offset: usize, len: usize) {
        if offset >= PAGE_SIZE || len == 0 {
            return;
        }
        let n = len.min(PAGE_SIZE - offset);
        let mut guard = self.data.lock();
        guard[offset..offset + n].fill(0);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A single 4 KiB cached file page tracked by [`PageCacheView`].
pub struct CachedPage {
    page_idx: u64,
    dirty: AtomicBool,
    backing: Arc<dyn CachedPageBacking>,
}

impl CachedPage {
    /// Wraps a custom backing store (such as a kernel `FrameTracker`).
    pub fn from_backing(page_idx: u64, backing: Arc<dyn CachedPageBacking>) -> Self {
        Self {
            page_idx,
            dirty: AtomicBool::new(false),
            backing,
        }
    }

    /// Allocates a safe zero-initialized 4 KiB heap-backed page.
    pub fn new_heap(page_idx: u64) -> Self {
        Self::from_backing(page_idx, Arc::new(HeapPageBacking::new_zeroed()))
    }

    #[inline]
    pub fn page_idx(&self) -> u64 {
        self.page_idx
    }

    #[inline]
    pub fn ppn(&self) -> Option<PhysPageNum> {
        self.backing.ppn()
    }

    #[inline]
    pub fn backing(&self) -> &Arc<dyn CachedPageBacking> {
        &self.backing
    }

    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    #[inline]
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    #[inline]
    pub fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    #[inline]
    pub fn read_bytes(&self, offset: usize, dst: &mut [u8]) -> usize {
        self.backing.read_bytes(offset, dst)
    }

    #[inline]
    pub fn write_bytes(&self, offset: usize, src: &[u8]) -> usize {
        let written = self.backing.write_bytes(offset, src);
        if written > 0 {
            self.mark_dirty();
        }
        written
    }

    #[inline]
    pub fn zero_range(&self, offset: usize, len: usize) {
        self.backing.zero_range(offset, len);
        if len > 0 && offset < PAGE_SIZE {
            self.mark_dirty();
        }
    }
}

/// Unified per-inode page cache contract (`docs/ARCHITECTURE.md` §3.5).
///
/// Keeps HeXiXi's `lru` / `adaptive` / `none` cache policies and `/proc/page_cache`
/// observability while enabling dirty-page writeback (`fsync`/`fdatasync`/eviction)
/// and shared `mmap` pages for writable EXT4 in PR-30.
pub trait PageCacheView: Send + Sync {
    /// Loads a cached page on miss. `Ok(None)` tells a buffered read to read directly
    /// from backing storage. Faults and writes require a page or return an error.
    fn get_or_load_page(
        &self,
        page_idx: u64,
        access: CacheAccess,
    ) -> SysResult<Option<Arc<CachedPage>>>;

    /// Marks `page_idx` dirty so subsequent `flush_range` or eviction writes it back.
    fn mark_dirty(&self, page_idx: u64);

    /// Flushes dirty pages in `[start_page, end_page)` (half-open range) to backing storage.
    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()>;

    /// Drops cached pages with index `>= first_drop_page` (e.g. on `truncate` or `unlink`).
    fn truncate_from(&self, first_drop_page: u64);

    /// Optional statistics snapshot for `/proc/page_cache` observability.
    fn stats(&self) -> Option<PageCacheStats> {
        None
    }
}
