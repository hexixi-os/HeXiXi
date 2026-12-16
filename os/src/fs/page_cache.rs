use crate::config::PAGE_SIZE;
use crate::mm::{copy_live_bytes, frame_alloc, FrameTracker, PhysPageNumExt};
use crate::sync::IrqSpinLock;
use alloc::{
    boxed::Box,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};
use hx_vfs_core::{CacheAccess, CachedPage, PageCacheStats, PageCacheView};

static NEXT_FS_ID: AtomicUsize = AtomicUsize::new(1);

pub(super) fn new_fs_id() -> usize {
    NEXT_FS_ID.fetch_add(1, Ordering::Relaxed)
}

pub(super) const CAPACITY: usize = 4096;
const DIRTY_WATERMARK: usize = CAPACITY / 2;
const HISTORY_LIMIT: usize = CAPACITY * 2;
const SCAN_PAGES: usize = 8;
pub(super) const READAHEAD_PAGES: usize = 4;

#[cfg(all(feature = "page_cache_none", feature = "page_cache_adaptive"))]
compile_error!("select at most one optional page cache policy");

#[derive(PartialEq, Eq)]
enum Policy {
    None,
    Lru,
    Adaptive,
}

const POLICY: Policy = if cfg!(feature = "page_cache_none") {
    Policy::None
} else if cfg!(feature = "page_cache_adaptive") {
    Policy::Adaptive
} else {
    Policy::Lru
};

pub(super) fn policy_name() -> &'static str {
    match POLICY {
        Policy::None => "none",
        Policy::Lru => "lru",
        Policy::Adaptive => "adaptive",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FilePageKey {
    pub fs: usize,
    pub inode: u32,
    pub index: u64,
}

fn is_sequential(access: CacheAccess) -> bool {
    matches!(access, CacheAccess::Read { sequential: true, .. })
}

fn continues_page(access: CacheAccess) -> bool {
    matches!(access, CacheAccess::Read { continuing_page: true, .. })
}

#[derive(Default)]
pub(super) struct ReadStream {
    last: Option<(u64, u64)>, // page index and exclusive ending byte offset
    pages: usize,
}

impl ReadStream {
    pub(super) fn access(&mut self, offset: u64, length: usize) -> CacheAccess {
        let page = offset / PAGE_SIZE as u64;
        let continuing_page = match self.last {
            Some((prior, end)) if end == offset => {
                if page != prior {
                    self.pages = self.pages.saturating_add(1);
                }
                page == prior
            }
            _ => {
                self.pages = 1;
                false
            }
        };
        self.last = Some((page, offset + length as u64));
        CacheAccess::Read {
            sequential: self.pages >= SCAN_PAGES,
            continuing_page,
        }
    }
}

struct Entry {
    frame: Arc<FrameTracker>,
    used_at: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Departure {
    Evicted,
    Bypassed,
}

/// Nonresident keys only. The queue is bounded by events, including consumed
/// entries, so a scan or repeated insertion cannot grow either collection.
#[derive(Default)]
struct History {
    entries: BTreeMap<FilePageKey, (u64, Departure)>,
    order: VecDeque<(FilePageKey, u64)>,
}

impl History {
    fn remember(&mut self, key: FilePageKey, stamp: u64, reason: Departure) {
        if self.entries.contains_key(&key) {
            return;
        }
        if self.order.len() == HISTORY_LIMIT {
            let (old, stamp) = self.order.pop_front().unwrap();
            if self.entries.get(&old).map(|entry| entry.0) == Some(stamp) {
                self.entries.remove(&old);
            }
        }
        self.entries.insert(key, (stamp, reason));
        self.order.push_back((key, stamp));
    }

    fn observe(&mut self, key: FilePageKey, access: CacheAccess) -> Option<Departure> {
        let &(_, reason) = self.entries.get(&key)?;
        if reason == Departure::Bypassed && continues_page(access) {
            // A second buffer slice from the same streamed page is not reuse.
            return None;
        }
        self.entries.remove(&key);
        Some(reason)
    }

    fn discard_fs(&mut self, fs: usize) {
        self.entries.retain(|key, _| key.fs != fs);
        self.order.retain(|(key, _)| key.fs != fs);
    }
}

#[derive(Default)]
struct PageCache {
    entries: BTreeMap<FilePageKey, Entry>,
    /// `(used_at, key)` 有序索引，用于 O(log n) 取最久未使用页，
    /// 避免淘汰时对全部常驻页做线性扫描。
    lru: alloc::collections::BTreeSet<(u64, FilePageKey)>,
    history: History,
    stats: PageCacheStats,
    clock: u64,
}

static CACHE: IrqSpinLock<Option<PageCache>> = IrqSpinLock::new(None);
static DIRTY_CACHES: IrqSpinLock<Vec<Weak<InodePageCache>>> = IrqSpinLock::new(Vec::new());

pub(super) fn register_inode_cache(cache: &Arc<InodePageCache>) {
    let mut list = DIRTY_CACHES.lock();
    list.retain(|entry| entry.strong_count() > 0);
    if !list.iter().any(|entry| entry.ptr_eq(&Arc::downgrade(cache))) {
        list.push(Arc::downgrade(cache));
    }
}

/// Flushes up to `budget` dirty pages across registered inode caches without holding `CACHE`.
pub(super) fn writeback_some(mut budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    let caches: Vec<Arc<InodePageCache>> = {
        let mut list = DIRTY_CACHES.lock();
        list.retain(|entry| entry.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };
    let mut flushed = 0usize;
    for cache in caches {
        if budget == 0 {
            break;
        }
        let done = cache.flush_dirty_batch(budget);
        flushed += done;
        budget = budget.saturating_sub(done);
    }
    flushed
}

impl PageCache {
    fn touch(&mut self, key: FilePageKey) -> Option<Arc<FrameTracker>> {
        let entry = self.entries.get_mut(&key)?;
        let old_stamp = entry.used_at;
        self.clock = self.clock.saturating_add(1);
        entry.used_at = self.clock;
        let frame = entry.frame.clone();
        self.lru.remove(&(old_stamp, key));
        self.lru.insert((self.clock, key));
        Some(frame)
    }

    fn remember(&mut self, key: FilePageKey, reason: Departure) {
        self.clock = self.clock.saturating_add(1);
        self.history.remember(key, self.clock, reason);
    }

    fn bypass(&mut self, key: FilePageKey) {
        self.stats.bypasses = self.stats.bypasses.saturating_add(1);
        if POLICY == Policy::Adaptive {
            self.remember(key, Departure::Bypassed);
        }
    }

    fn evict_one(&mut self) -> bool {
        // 按 (used_at, key) 升序扫描，第一个仍未被外部持有的帧即为淘汰对象。
        // 通常只需检查队首一到两个条目；被映射持有的帧会被跳过而不移除，
        // 因此这里用不可变遍历 + 记录候选键，最后再做一次删除。
        let victim = self
            .lru
            .iter()
            .find(|(_, key)| {
                self.entries
                    .get(key)
                    .map_or(false, |entry| Arc::strong_count(&entry.frame) == 1)
            })
            .copied();
        match victim {
            Some((stamp, key)) => {
                self.lru.remove(&(stamp, key));
                self.entries.remove(&key);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                self.remember(key, Departure::Evicted);
                true
            }
            None => false,
        }
    }

    fn admit(&mut self, key: FilePageKey, frame: Arc<FrameTracker>) -> Arc<FrameTracker> {
        if let Some(existing) = self.touch(key) {
            return existing;
        }
        if self.entries.len() < CAPACITY || self.evict_one() {
            self.clock = self.clock.saturating_add(1);
            let stamp = self.clock;
            self.entries.insert(
                key,
                Entry {
                    frame: frame.clone(),
                    used_at: stamp,
                },
            );
            self.lru.insert((stamp, key));
        } else {
            // All resident frames can be held by active mappings.
            self.bypass(key);
        }
        frame
    }

    fn statistics(&self) -> PageCacheStats {
        PageCacheStats {
            resident_pages: self.entries.len(),
            pinned_pages: self
                .entries
                .values()
                .filter(|entry| Arc::strong_count(&entry.frame) > 1)
                .count(),
            history_entries: self.history.entries.len(),
            ..self.stats
        }
    }
}

pub(super) fn statistics() -> PageCacheStats {
    CACHE
        .lock()
        .as_ref()
        .map_or_else(PageCacheStats::default, PageCache::statistics)
}

pub(super) fn get_or_load(
    key: FilePageKey,
    access: CacheAccess,
    load: impl FnOnce(&mut [u8]),
) -> SysResult<Option<Arc<FrameTracker>>> {
    let retain = {
        let mut state = CACHE.lock();
        let cache = state.get_or_insert_with(PageCache::default);
        if let Some(hit) = cache.touch(key) {
            cache.stats.hits = cache.stats.hits.saturating_add(1);
            return Ok(Some(hit));
        }
        cache.stats.misses = cache.stats.misses.saturating_add(1);
        let reused = cache.history.observe(key, access);
        if reused == Some(Departure::Evicted) {
            cache.stats.refaults = cache.stats.refaults.saturating_add(1);
        }
        let bypass_scan = POLICY == Policy::Adaptive
            && is_sequential(access)
            && cache.entries.len() >= CAPACITY
            && reused.is_none();
        if POLICY == Policy::None || bypass_scan {
            cache.bypass(key);
            if matches!(access, CacheAccess::Read { .. }) {
                return Ok(None); // The caller reads its byte range directly.
            }
            false
        } else {
            true
        }
    };

    // Frame allocation may reclaim a cache entry. Keep its borrow outside allocation and I/O.
    let frame = match frame_alloc() {
        Some(frame) => Arc::new(frame),
        None => {
            if retain {
                CACHE.lock().as_mut().unwrap().bypass(key);
            }
            return Err(Errno::ENOMEM);
        }
    };
    load(frame.ppn.get_bytes_array());
    if retain {
        let needs_writeback = {
            let mut state = CACHE.lock();
            let cache = state.as_mut().unwrap();
            cache.entries.len() >= CAPACITY
                && !cache
                    .entries
                    .values()
                    .any(|entry| Arc::strong_count(&entry.frame) == 1)
        };
        if needs_writeback {
            writeback_some(16);
        }
        Ok(Some(CACHE.lock().as_mut().unwrap().admit(key, frame)))
    } else {
        Ok(Some(frame))
    }
}

/// Admits a clean page that the caller has already filled. Returns the resident frame.
pub(super) fn insert_clean_page(key: FilePageKey, frame: Arc<FrameTracker>) -> Option<Arc<FrameTracker>> {
    let mut state = CACHE.lock();
    let cache = state.get_or_insert_with(PageCache::default);
    if let Some(existing) = cache.touch(key) {
        return Some(existing);
    }
    Some(cache.admit(key, frame))
}

pub(super) fn existing(key: FilePageKey) -> Option<Arc<FrameTracker>> {
    CACHE.lock().as_ref()?.entries.get(&key).map(|entry| entry.frame.clone())
}

pub(super) fn touch_existing(key: FilePageKey) {
    if let Some(cache) = CACHE.lock().as_mut() {
        let _ = cache.touch(key);
    }
}

pub(super) fn contains(key: FilePageKey) -> bool {
    CACHE.lock().as_ref().map_or(false, |cache| cache.entries.contains_key(&key))
}

pub(super) fn discard_inode_pages(fs: usize, inode: u32, first: u64) {
    if let Some(cache) = CACHE.lock().as_mut() {
        let retained = |key: &FilePageKey| key.fs != fs || key.inode != inode || key.index < first;
        cache.entries.retain(|key, _| retained(key));
        cache.lru.retain(|(_, key)| retained(key));
        cache.history.entries.retain(|key, _| retained(key));
        cache.history.order.retain(|(key, _)| retained(key));
    }
}

pub(crate) fn reclaim_one() -> bool {
    CACHE.try_lock().map_or(false, |mut cache| {
        cache.as_mut().map_or(false, PageCache::evict_one)
    })
}

pub(super) fn discard_fs(fs: usize) {
    if let Some(cache) = CACHE.lock().as_mut() {
        cache.entries.retain(|key, _| key.fs != fs);
        cache.lru.retain(|(_, key)| key.fs != fs);
        cache.history.discard_fs(fs);
    }
}

/// Physical [`FrameTracker`] backing adapter for [`hx_vfs_core::CachedPage`].
pub struct FramePageBacking {
    frame: Arc<FrameTracker>,
}

impl FramePageBacking {
    pub fn new(frame: Arc<FrameTracker>) -> Self {
        Self { frame }
    }

    #[allow(dead_code)]
    pub fn frame(&self) -> &Arc<FrameTracker> {
        &self.frame
    }
}

impl hx_vfs_core::CachedPageBacking for FramePageBacking {
    fn ppn(&self) -> Option<hx_mm_types::PhysPageNum> {
        Some(self.frame.ppn)
    }

    fn read_bytes(&self, offset: usize, dst: &mut [u8]) -> usize {
        if offset >= PAGE_SIZE || dst.is_empty() {
            return 0;
        }
        let n = dst.len().min(PAGE_SIZE - offset);
        let bytes = self.frame.ppn.get_bytes_array();
        dst[..n].copy_from_slice(&bytes[offset..offset + n]);
        n
    }

    fn write_bytes(&self, offset: usize, src: &[u8]) -> usize {
        if offset >= PAGE_SIZE || src.is_empty() {
            return 0;
        }
        let n = src.len().min(PAGE_SIZE - offset);
        let bytes = self.frame.ppn.get_bytes_array();
        bytes[offset..offset + n].copy_from_slice(&src[..n]);
        n
    }

    fn zero_range(&self, offset: usize, len: usize) {
        if offset >= PAGE_SIZE || len == 0 {
            return;
        }
        let n = len.min(PAGE_SIZE - offset);
        let bytes = self.frame.ppn.get_bytes_array();
        bytes[offset..offset + n].fill(0);
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

struct TrackedPage {
    frame: Weak<FrameTracker>,
    writable_mapping: bool,
    unsynced: Option<Arc<FrameTracker>>,
}

/// Unified [`hx_vfs_core::PageCacheView`] implementation backed by the global `lru`/`adaptive`/`none`
/// physical frame page cache (`docs/ARCHITECTURE.md` §3.5).
pub struct InodePageCache {
    fs_id: usize,
    inode_id: u32,
    loader: Box<dyn Fn(u64, &mut [u8]) + Send + Sync>,
    readahead_loader: Option<Box<dyn Fn(u64, &mut [u8]) + Send + Sync>>,
    flusher: Option<Box<dyn Fn(u64, &[u8]) -> SysResult<()> + Send + Sync>>,
    dirty_pages: IrqSpinLock<BTreeSet<u64>>,
    tracked: IrqSpinLock<BTreeMap<u64, TrackedPage>>,
}

impl InodePageCache {
    pub fn new(
        fs_id: usize,
        inode_id: u32,
        loader: impl Fn(u64, &mut [u8]) + Send + Sync + 'static,
    ) -> Self {
        Self {
            fs_id,
            inode_id,
            loader: Box::new(loader),
            readahead_loader: None,
            flusher: None,
            dirty_pages: IrqSpinLock::new(BTreeSet::new()),
            tracked: IrqSpinLock::new(BTreeMap::new()),
        }
    }

    pub fn with_flusher(
        mut self,
        flusher: impl Fn(u64, &[u8]) -> SysResult<()> + Send + Sync + 'static,
    ) -> Self {
        self.flusher = Some(Box::new(flusher));
        self
    }

    /// Installs a batch loader for sequential readahead. It receives the first page
    /// index and a buffer of `pages * PAGE_SIZE` bytes.
    pub fn with_readahead_loader(
        mut self,
        loader: impl Fn(u64, &mut [u8]) + Send + Sync + 'static,
    ) -> Self {
        self.readahead_loader = Some(Box::new(loader));
        self
    }

    /// Reads `pages` consecutive pages ahead of the demand stream and admits them cleanly.
    /// Returns the number of newly admitted pages.
    pub(super) fn prefetch_pages(&self, start_page: u64, pages: usize) -> usize {
        if pages == 0 || POLICY == Policy::None {
            return 0;
        }
        let Some(loader) = &self.readahead_loader else {
            return 0;
        };
        let pages = pages.min(8);
        let mut buf = alloc::vec![0u8; pages * PAGE_SIZE];
        loader(start_page, &mut buf);
        let mut loaded = 0usize;
        for i in 0..pages {
            let key = self.key(start_page + i as u64);
            if existing(key).is_some() {
                continue;
            }
            let Some(frame) = frame_alloc().map(Arc::new) else {
                break;
            };
            // SAFETY: the frame is freshly allocated and exclusively owned here.
            unsafe {
                copy_live_bytes(
                    buf[i * PAGE_SIZE..].as_ptr(),
                    frame.ppn.bytes_ptr(),
                    PAGE_SIZE,
                );
            }
            if insert_clean_page(key, frame).is_some() {
                loaded += 1;
            }
        }
        loaded
    }

    fn key(&self, page_idx: u64) -> FilePageKey {
        FilePageKey {
            fs: self.fs_id,
            inode: self.inode_id,
            index: page_idx,
        }
    }

    pub(super) fn resident_frame(&self, page_idx: u64) -> Option<Arc<FrameTracker>> {
        self.tracked
            .lock()
            .get(&page_idx)
            .and_then(|entry| entry.frame.upgrade())
            .or_else(|| existing(self.key(page_idx)))
    }

    pub(super) fn get_or_load_frame(
        &self,
        page_idx: u64,
        access: CacheAccess,
    ) -> SysResult<Option<Arc<FrameTracker>>> {
        let writable = matches!(access, CacheAccess::Write);
        {
            let mut tracked = self.tracked.lock();
            if let Some(entry) = tracked.get_mut(&page_idx) {
                if let Some(frame) = entry.frame.upgrade() {
                    if writable {
                        entry.writable_mapping = true;
                        entry.unsynced = Some(frame.clone());
                    }
                    drop(tracked);
                    touch_existing(self.key(page_idx));
                    return Ok(Some(frame));
                }
            }
        }
        let Some(frame) =
            get_or_load(self.key(page_idx), access, |buf| (self.loader)(page_idx, buf))?
        else {
            return Ok(None);
        };
        if matches!(access, CacheAccess::Fault | CacheAccess::Write) {
            let mut tracked = self.tracked.lock();
            let entry = tracked.entry(page_idx).or_insert_with(|| TrackedPage {
                frame: Arc::downgrade(&frame),
                writable_mapping: false,
                unsynced: None,
            });
            if entry.frame.strong_count() == 0 {
                entry.frame = Arc::downgrade(&frame);
                entry.writable_mapping = false;
            }
            if writable {
                entry.writable_mapping = true;
                entry.unsynced = Some(frame.clone());
            }
        }
        Ok(Some(frame))
    }

    pub(super) fn finish_flush(&self, start_page: u64, end_page: u64) {
        let mut tracked = self.tracked.lock();
        for (&page_idx, entry) in tracked.range_mut(start_page..end_page) {
            let cached = usize::from(contains(self.key(page_idx)));
            if entry.frame.strong_count() <= cached + usize::from(entry.unsynced.is_some()) {
                entry.unsynced = None;
                entry.writable_mapping = false;
            }
        }
        tracked.retain(|_, entry| entry.frame.strong_count() != 0);
    }

    pub(super) fn pin_dirty(&self, page_idx: u64, frame: Arc<FrameTracker>) {
        {
            let mut tracked = self.tracked.lock();
            let entry = tracked.entry(page_idx).or_insert_with(|| TrackedPage {
                frame: Arc::downgrade(&frame),
                writable_mapping: false,
                unsynced: None,
            });
            if entry.frame.strong_count() == 0 {
                entry.frame = Arc::downgrade(&frame);
            }
            entry.unsynced = Some(frame);
        }
        self.dirty_pages.lock().insert(page_idx);
    }

    /// Writes `src` into a cached page when caching is enabled, marking it dirty and triggering
    /// bounded writeback when dirty pages exceed [`DIRTY_WATERMARK`].
    ///
    /// Returns `Ok(false)` when `POLICY == Policy::None` so callers can write directly to storage.
    pub(super) fn write_cached_page(
        &self,
        page_idx: u64,
        offset: usize,
        src: &[u8],
        full_overwrite: bool,
    ) -> SysResult<bool> {
        if POLICY == Policy::None || self.flusher.is_none() {
            return Ok(false);
        }
        let frame = if full_overwrite {
            if let Some(existing) = self.resident_frame(page_idx) {
                existing
            } else {
                let Some(loaded) = self.get_or_load_frame(page_idx, CacheAccess::Write)? else {
                    return Ok(false);
                };
                loaded
            }
        } else {
            let Some(loaded) = self.get_or_load_frame(page_idx, CacheAccess::Write)? else {
                return Ok(false);
            };
            loaded
        };
        let n = src.len().min(PAGE_SIZE.saturating_sub(offset));
        if n > 0 {
            // `src` may alias the same page-cache frame when writing from a MAP_SHARED buffer.
            unsafe {
                core::ptr::copy(src.as_ptr(), frame.ppn.bytes_ptr().add(offset), n);
            }
            self.pin_dirty(page_idx, frame);
        }
        let dirty_len = self.dirty_pages.lock().len();
        if dirty_len >= DIRTY_WATERMARK {
            self.flush_dirty_batch(dirty_len / 2);
        }
        Ok(true)
    }

    /// Flushes up to `max_pages` dirty pages belonging to this inode and releases their unsynced pin.
    pub(super) fn flush_dirty_batch(&self, max_pages: usize) -> usize {
        if max_pages == 0 {
            return 0;
        }
        let Some(flusher) = &self.flusher else {
            return 0;
        };
        let dirty_indices: Vec<u64> = self
            .dirty_pages
            .lock()
            .iter()
            .take(max_pages)
            .copied()
            .collect();
        if dirty_indices.is_empty() {
            return 0;
        }
        let mut flushed = 0usize;
        let mut scratch = alloc::vec![0u8; PAGE_SIZE];
        for page_idx in dirty_indices {
            if let Some(frame) = self.resident_frame(page_idx) {
                unsafe { copy_live_bytes(frame.ppn.bytes_ptr(), scratch.as_mut_ptr(), PAGE_SIZE) };
                if flusher(page_idx, &scratch).is_ok() {
                    self.dirty_pages.lock().remove(&page_idx);
                    self.finish_flush(page_idx, page_idx.saturating_add(1));
                    flushed += 1;
                } else {
                    break;
                }
            } else {
                self.dirty_pages.lock().remove(&page_idx);
            }
        }
        flushed
    }

    pub(super) fn flush_all(&self) -> SysResult<()> {
        self.flush_range(0, u64::MAX)
    }
}

impl PageCacheView for InodePageCache {
    fn get_or_load_page(
        &self,
        page_idx: u64,
        access: CacheAccess,
    ) -> SysResult<Option<Arc<CachedPage>>> {
        let Some(frame) = self.get_or_load_frame(page_idx, access)? else {
            return Ok(None);
        };
        let page = CachedPage::from_backing(page_idx, Arc::new(FramePageBacking::new(frame)));
        if self.dirty_pages.lock().contains(&page_idx) {
            page.mark_dirty();
        }
        Ok(Some(Arc::new(page)))
    }

    fn mark_dirty(&self, page_idx: u64) {
        if let Some(frame) = self.resident_frame(page_idx) {
            self.pin_dirty(page_idx, frame);
        } else {
            self.dirty_pages.lock().insert(page_idx);
        }
    }

    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()> {
        let mut pages: BTreeMap<u64, Arc<FrameTracker>> = BTreeMap::new();
        {
            let tracked = self.tracked.lock();
            for (&page_idx, entry) in tracked.range(start_page..end_page) {
                if entry.writable_mapping || entry.unsynced.is_some() {
                    if let Some(frame) = entry.frame.upgrade() {
                        pages.insert(page_idx, frame);
                    }
                }
            }
        }
        let dirty: Vec<u64> = self
            .dirty_pages
            .lock()
            .range(start_page..end_page)
            .copied()
            .collect();
        for page_idx in dirty {
            if !pages.contains_key(&page_idx) {
                if let Some(frame) = self.resident_frame(page_idx) {
                    pages.insert(page_idx, frame);
                }
            }
        }
        if let Some(flusher) = &self.flusher {
            let mut scratch = alloc::vec![0u8; PAGE_SIZE];
            for (page_idx, frame) in pages {
                unsafe { copy_live_bytes(frame.ppn.bytes_ptr(), scratch.as_mut_ptr(), PAGE_SIZE) };
                flusher(page_idx, &scratch)?;
                self.dirty_pages.lock().remove(&page_idx);
            }
            self.finish_flush(start_page, end_page);
        } else {
            self.dirty_pages
                .lock()
                .retain(|&page_idx| page_idx < start_page || page_idx >= end_page);
        }
        Ok(())
    }

    fn truncate_from(&self, first_drop_page: u64) {
        let retired = self.tracked.lock().split_off(&first_drop_page);
        self.dirty_pages
            .lock()
            .retain(|&page_idx| page_idx < first_drop_page);
        discard_inode_pages(self.fs_id, self.inode_id, first_drop_page);
        drop(retired);
    }

    fn stats(&self) -> Option<PageCacheStats> {
        Some(statistics())
    }
}
