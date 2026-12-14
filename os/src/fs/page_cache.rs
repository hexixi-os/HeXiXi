use crate::config::PAGE_SIZE;
use crate::mm::{copy_live_bytes, frame_alloc, FrameTracker, PhysPageNumExt};
use alloc::{
    boxed::Box,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};
use hx_sync::{current_irq_depth, IrqSpinLock, PollEvents, WaitQueue};
use hx_vfs_core::{CacheAccess, CachedPage, PageCacheStats, PageCacheView};

static NEXT_FS_ID: AtomicUsize = AtomicUsize::new(1);

pub(super) fn new_fs_id() -> usize {
    NEXT_FS_ID.fetch_add(1, Ordering::Relaxed)
}

pub(super) const NUM_SHARDS: usize = 16;
const FIXED_CAPACITY: usize = 256;
#[allow(dead_code)] // Used by tools/oscomp/tests/ext4_probe.rs
pub(super) const CAPACITY: usize = FIXED_CAPACITY;
const MIN_DYNAMIC_CAPACITY: usize = 256;
const MAX_DYNAMIC_CAPACITY: usize = 16384;
const MAX_SHARD_HISTORY: usize = 256;
const SCAN_PAGES: usize = 8;

static DIRECT_RECLAIMS: AtomicUsize = AtomicUsize::new(0);
static DIRTY_WRITEBACKS: AtomicUsize = AtomicUsize::new(0);
static RECLAIM_CURSOR: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn shard_index(key: FilePageKey) -> usize {
    let base = (key.fs as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (key.inode as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    ((base.wrapping_add(key.index)) as usize) & (NUM_SHARDS - 1)
}

/// Computes the current target page-cache capacity in 4 KiB pages based on
/// physical frame availability and watermarks (or fixed 256 pages when
/// `page_cache_fixed_256` is enabled for baseline comparisons).
pub(super) fn dynamic_capacity() -> usize {
    if cfg!(feature = "page_cache_fixed_256") {
        return FIXED_CAPACITY;
    }
    let total = crate::mm::total_frame_count();
    if total == 0 {
        return FIXED_CAPACITY;
    }
    let free = crate::mm::free_frame_count();
    let w = crate::mm::watermarks();
    let max_cap = (total / 2).clamp(MIN_DYNAMIC_CAPACITY, MAX_DYNAMIC_CAPACITY);
    if free <= w.min {
        MIN_DYNAMIC_CAPACITY / 2
    } else if free < w.low {
        MIN_DYNAMIC_CAPACITY
    } else if free < w.high {
        let span = w.high.saturating_sub(w.low).max(1);
        let pos = free - w.low;
        let mid_cap = (max_cap / 2).max(MIN_DYNAMIC_CAPACITY);
        MIN_DYNAMIC_CAPACITY + (mid_cap - MIN_DYNAMIC_CAPACITY) * pos / span
    } else {
        let headroom = free.saturating_sub(w.high);
        let target = MIN_DYNAMIC_CAPACITY + headroom;
        target.clamp(MIN_DYNAMIC_CAPACITY, max_cap)
    }
}

#[inline]
fn shard_capacity() -> usize {
    (dynamic_capacity() / NUM_SHARDS).max(8)
}

#[inline]
fn dirty_watermark() -> usize {
    (dynamic_capacity() / 2).clamp(128, 2048)
}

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
        if POLICY != Policy::Adaptive {
            return CacheAccess::read();
        }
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
    active: bool,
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
    fn remember(&mut self, key: FilePageKey, stamp: u64, reason: Departure, limit: usize) {
        if self.entries.contains_key(&key) {
            return;
        }
        let limit = limit.clamp(1, MAX_SHARD_HISTORY);
        while self.order.len() >= limit {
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
struct LoadingPage {
    result: IrqSpinLock<Option<SysResult<Arc<FrameTracker>>>>,
    waiters: WaitQueue,
}

impl LoadingPage {
    fn wait(&self) -> SysResult<Arc<FrameTracker>> {
        if current_irq_depth() != 0 {
            // The loader may be parked on this CPU while its I/O completes.
            return Err(Errno::EAGAIN);
        }
        self.waiters
            .wait_until_uninterruptible(|| self.result.lock().is_some());
        self.result.lock().as_ref().unwrap().clone()
    }
}

#[derive(Default)]
struct CacheShard {
    entries: BTreeMap<FilePageKey, Entry>,
    loading: BTreeMap<FilePageKey, Arc<LoadingPage>>,
    history: History,
    stats: PageCacheStats,
    clock: u64,
}

const EMPTY_SHARD: IrqSpinLock<Option<CacheShard>> = IrqSpinLock::new_leveled(None, 3, "PageCache shard");
static SHARDS: [IrqSpinLock<Option<CacheShard>>; NUM_SHARDS] = [EMPTY_SHARD; NUM_SHARDS];
static DIRTY_CACHES: IrqSpinLock<Vec<Weak<InodePageCache>>> = IrqSpinLock::new_leveled(Vec::new(), 3, "PageCache dirty caches");

pub(super) struct ExtendedStats {
    pub base: PageCacheStats,
    pub active_pages: usize,
    pub inactive_pages: usize,
    pub direct_reclaims: usize,
    pub dirty_writebacks: usize,
}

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

impl CacheShard {
    fn touch(&mut self, key: FilePageKey) -> Option<Arc<FrameTracker>> {
        let entry = self.entries.get_mut(&key)?;
        self.clock = self.clock.saturating_add(1);
        entry.used_at = self.clock;
        entry.active = true;
        Some(entry.frame.clone())
    }

    fn remember(&mut self, key: FilePageKey, reason: Departure) {
        self.clock = self.clock.saturating_add(1);
        let limit = shard_capacity().saturating_mul(2);
        self.history.remember(key, self.clock, reason, limit);
    }

    fn bypass(&mut self, key: FilePageKey) {
        self.stats.bypasses = self.stats.bypasses.saturating_add(1);
        if POLICY == Policy::Adaptive {
            self.remember(key, Departure::Bypassed);
        }
    }

    /// Evicts one unpinned clean page, preferring the oldest Inactive entry
    /// before falling back to the oldest Active entry.
    fn evict_one(&mut self) -> bool {
        let inactive_victim = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.active && Arc::strong_count(&entry.frame) == 1)
            .min_by_key(|(_, entry)| entry.used_at)
            .map(|(key, _)| *key);
        let victim = inactive_victim.or_else(|| {
            self.entries
                .iter()
                .filter(|(_, entry)| Arc::strong_count(&entry.frame) == 1)
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(key, _)| *key)
        });
        match victim {
            Some(key) => {
                self.entries.remove(&key);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                self.remember(key, Departure::Evicted);
                true
            }
            None => false,
        }
    }

    fn admit(
        &mut self,
        key: FilePageKey,
        frame: Arc<FrameTracker>,
        cap: usize,
        promoted: bool,
    ) -> Arc<FrameTracker> {
        if let Some(existing) = self.touch(key) {
            return existing;
        }
        // Shrink excess entries if dynamic capacity dropped under memory pressure.
        while self.entries.len() > cap {
            if !self.evict_one() {
                break;
            }
        }
        if self.entries.len() < cap || self.evict_one() {
            self.clock = self.clock.saturating_add(1);
            self.entries.insert(
                key,
                Entry {
                    frame: frame.clone(),
                    used_at: self.clock,
                    active: promoted,
                },
            );
        } else {
            // All resident frames can be held by active mappings.
            self.bypass(key);
        }
        frame
    }

    fn accumulate_stats(&self, out: &mut ExtendedStats) {
        out.base.hits = out.base.hits.saturating_add(self.stats.hits);
        out.base.misses = out.base.misses.saturating_add(self.stats.misses);
        out.base.evictions = out.base.evictions.saturating_add(self.stats.evictions);
        out.base.bypasses = out.base.bypasses.saturating_add(self.stats.bypasses);
        out.base.refaults = out.base.refaults.saturating_add(self.stats.refaults);
        out.base.resident_pages = out.base.resident_pages.saturating_add(self.entries.len());
        out.base.history_entries = out
            .base
            .history_entries
            .saturating_add(self.history.entries.len());
        for entry in self.entries.values() {
            if Arc::strong_count(&entry.frame) > 1 {
                out.base.pinned_pages = out.base.pinned_pages.saturating_add(1);
            }
            if entry.active {
                out.active_pages = out.active_pages.saturating_add(1);
            } else {
                out.inactive_pages = out.inactive_pages.saturating_add(1);
            }
        }
    }
}

pub(super) fn extended_statistics() -> ExtendedStats {
    let mut out = ExtendedStats {
        base: PageCacheStats::default(),
        active_pages: 0,
        inactive_pages: 0,
        direct_reclaims: DIRECT_RECLAIMS.load(Ordering::Relaxed),
        dirty_writebacks: DIRTY_WRITEBACKS.load(Ordering::Relaxed),
    };
    for shard in &SHARDS {
        if let Some(cache) = shard.lock().as_ref() {
            cache.accumulate_stats(&mut out);
        }
    }
    out
}

pub(super) fn statistics() -> PageCacheStats {
    extended_statistics().base
}

pub(super) fn get_or_load(
    key: FilePageKey,
    access: CacheAccess,
    load: impl FnOnce(&mut [u8]) -> SysResult<()>,
) -> SysResult<Option<Arc<FrameTracker>>> {
    let shard = &SHARDS[shard_index(key)];
    let cap = shard_capacity();
    let (flight, retain, promoted) = {
        let mut state = shard.lock();
        let cache = state.get_or_insert_with(CacheShard::default);
        if let Some(hit) = cache.touch(key) {
            cache.stats.hits = cache.stats.hits.saturating_add(1);
            return Ok(Some(hit));
        }
        if POLICY != Policy::None || !matches!(access, CacheAccess::Read { .. }) {
            if let Some(flight) = cache.loading.get(&key).cloned() {
                cache.stats.hits = cache.stats.hits.saturating_add(1);
                drop(state);
                return flight.wait().map(Some);
            }
        }
        cache.stats.misses = cache.stats.misses.saturating_add(1);
        let reused = cache.history.observe(key, access);
        if reused == Some(Departure::Evicted) {
            cache.stats.refaults = cache.stats.refaults.saturating_add(1);
        }
        let bypass_scan = POLICY == Policy::Adaptive
            && is_sequential(access)
            && cache.entries.len() >= cap
            && reused.is_none();
        let retain = POLICY != Policy::None && !bypass_scan;
        if !retain {
            cache.bypass(key);
            if matches!(access, CacheAccess::Read { .. }) {
                return Ok(None); // The caller reads its byte range directly.
            }
        }
        let flight = Arc::new(LoadingPage::default());
        cache.loading.insert(key, flight.clone());
        (flight, retain, reused.is_some())
    };

    // Frame allocation may reclaim entries across shards. No shard lock spans
    // allocation, disk I/O, writeback or a wait.
    let loaded = (|| {
        let frame = Arc::new(frame_alloc().ok_or(Errno::ENOMEM)?);
        load(frame.ppn.get_bytes_array())?;
        Ok(frame)
    })();
    if retain && loaded.is_ok() && current_irq_depth() == 0 {
        let needs_writeback = {
            let state = shard.lock();
            let cache = state.as_ref().unwrap();
            cache.entries.len() >= shard_capacity()
                && !cache.entries.values().any(|entry| Arc::strong_count(&entry.frame) == 1)
        };
        if needs_writeback {
            writeback_some(16);
        }
    }

    let result = {
        let mut state = shard.lock();
        let cache = state.as_mut().unwrap();
        if !cache.loading.get(&key).map_or(false, |entry| Arc::ptr_eq(entry, &flight)) {
            // Truncate or unmount removed this placeholder before the load finished.
            Err(Errno::EAGAIN)
        } else {
            cache.loading.remove(&key);
            match loaded {
                Ok(frame) if retain => Ok(cache.admit(key, frame, shard_capacity(), promoted)),
                Err(err) => {
                    if retain && err == Errno::ENOMEM {
                        cache.bypass(key);
                    }
                    Err(err)
                }
                result => result,
            }
        }
    };
    *flight.result.lock() = Some(result.clone());
    flight.waiters.wake_all(PollEvents::IN);
    result.map(Some)
}

pub(super) fn existing(key: FilePageKey) -> Option<Arc<FrameTracker>> {
    SHARDS[shard_index(key)]
        .lock()
        .as_ref()?
        .entries
        .get(&key)
        .map(|entry| entry.frame.clone())
}

pub(super) fn touch_existing(key: FilePageKey) {
    if let Some(cache) = SHARDS[shard_index(key)].lock().as_mut() {
        let _ = cache.touch(key);
    }
}

pub(super) fn discard_inode_pages(fs: usize, inode: u32, first: u64) {
    let retained = |key: &FilePageKey| key.fs != fs || key.inode != inode || key.index < first;
    for shard in &SHARDS {
        if let Some(cache) = shard.lock().as_mut() {
            cache.entries.retain(|key, _| retained(key));
            cache.loading.retain(|key, _| retained(key));
            cache.history.entries.retain(|key, _| retained(key));
            cache.history.order.retain(|(key, _)| retained(key));
        }
    }
}

/// Non-blocking direct reclaim across shards for `frame_alloc()` memory pressure.
/// Uses `try_lock()` only so it can never invert lock order or self-deadlock.
pub(crate) fn reclaim_batch(target: usize) -> usize {
    if target == 0 {
        return 0;
    }
    let start = RECLAIM_CURSOR.fetch_add(1, Ordering::Relaxed) & (NUM_SHARDS - 1);
    let mut reclaimed = 0usize;
    for step in 0..(NUM_SHARDS * 2) {
        if reclaimed >= target {
            break;
        }
        let idx = (start + step) & (NUM_SHARDS - 1);
        if let Some(mut guard) = SHARDS[idx].try_lock() {
            if guard.as_mut().map_or(false, CacheShard::evict_one) {
                reclaimed += 1;
            }
        }
    }
    if reclaimed > 0 {
        DIRECT_RECLAIMS.fetch_add(reclaimed, Ordering::Relaxed);
    }
    reclaimed
}

#[allow(dead_code)] // Used by tools/oscomp/tests/ext4_probe.rs
pub(crate) fn reclaim_one() -> bool {
    reclaim_batch(1) > 0
}

pub(super) fn discard_fs(fs: usize) {
    for shard in &SHARDS {
        if let Some(cache) = shard.lock().as_mut() {
            cache.entries.retain(|key, _| key.fs != fs);
            cache.loading.retain(|key, _| key.fs != fs);
            cache.history.discard_fs(fs);
        }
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

#[derive(Default)]
struct InodePages {
    tracked: BTreeMap<u64, TrackedPage>,
    dirty: BTreeMap<u64, u64>,
    dirty_gen: u64,
}

impl InodePages {
    fn mark_dirty(&mut self, page_idx: u64) {
        self.dirty_gen = self.dirty_gen.wrapping_add(1);
        self.dirty.insert(page_idx, self.dirty_gen);
    }
}

#[derive(Default)]
struct Writeback {
    active: AtomicBool,
    waiters: WaitQueue,
}

impl Writeback {
    fn try_reserve(&self) -> bool {
        self.active.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    fn reserve(&self) -> WritebackReservation<'_> {
        // Hold no cache lock when the flusher enters the filesystem's write path.
        self.waiters.wait_until_uninterruptible(|| self.try_reserve());
        WritebackReservation(self)
    }
}

struct WritebackReservation<'a>(&'a Writeback);

impl Drop for WritebackReservation<'_> {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::Release);
        self.0.waiters.wake_all(PollEvents::OUT);
    }
}

/// Unified [`hx_vfs_core::PageCacheView`] implementation backed by the global `lru`/`adaptive`/`none`
/// physical frame page cache (`docs/ARCHITECTURE.md` §3.5).
pub struct InodePageCache {
    fs_id: usize,
    inode_id: u32,
    loader: Box<dyn Fn(u64, &mut [u8]) -> SysResult<()> + Send + Sync>,
    flusher: Option<Box<dyn Fn(u64, &[u8]) -> SysResult<()> + Send + Sync>>,
    pages: IrqSpinLock<InodePages>,
    writeback: Writeback,
}

impl InodePageCache {
    pub fn new(
        fs_id: usize,
        inode_id: u32,
        loader: impl Fn(u64, &mut [u8]) -> SysResult<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            fs_id,
            inode_id,
            loader: Box::new(loader),
            flusher: None,
            pages: IrqSpinLock::new_leveled(InodePages::default(), 3, "PageCache inode pages"),
            writeback: Writeback::default(),
        }
    }

    pub fn with_flusher(
        mut self,
        flusher: impl Fn(u64, &[u8]) -> SysResult<()> + Send + Sync + 'static,
    ) -> Self {
        self.flusher = Some(Box::new(flusher));
        self
    }

    fn key(&self, page_idx: u64) -> FilePageKey {
        FilePageKey {
            fs: self.fs_id,
            inode: self.inode_id,
            index: page_idx,
        }
    }

    pub(super) fn resident_frame(&self, page_idx: u64) -> Option<Arc<FrameTracker>> {
        let tracked = self.pages.lock().tracked.get(&page_idx)
            .and_then(|entry| entry.frame.upgrade());
        tracked.or_else(|| existing(self.key(page_idx)))
    }

    pub(super) fn get_or_load_frame(
        &self,
        page_idx: u64,
        access: CacheAccess,
    ) -> SysResult<Option<Arc<FrameTracker>>> {
        let writable = matches!(access, CacheAccess::Write);
        {
            let mut pages = self.pages.lock();
            if let Some(entry) = pages.tracked.get_mut(&page_idx) {
                if let Some(frame) = entry.frame.upgrade() {
                    if writable {
                        entry.writable_mapping = true;
                        entry.unsynced = Some(frame.clone());
                    }
                    drop(pages);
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
            let mut pages = self.pages.lock();
            let entry = pages.tracked.entry(page_idx).or_insert_with(|| TrackedPage {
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

    pub(super) fn pin_dirty(&self, page_idx: u64, frame: Arc<FrameTracker>) {
        let mut pages = self.pages.lock();
        let entry = pages.tracked.entry(page_idx).or_insert_with(|| TrackedPage {
            frame: Arc::downgrade(&frame),
            writable_mapping: false,
            unsynced: None,
        });
        if entry.frame.strong_count() == 0 {
            entry.frame = Arc::downgrade(&frame);
        }
        entry.unsynced = Some(frame);
        pages.mark_dirty(page_idx);
    }

    fn release_clean_pin(entry: &mut TrackedPage, cached: Option<&Arc<FrameTracker>>) {
        // Count the resident entry and our temporary reference to that same frame.
        let cached_refs = if cached.map_or(false, |frame| Arc::as_ptr(frame) == entry.frame.as_ptr()) {
            2
        } else {
            0
        };
        if entry.frame.strong_count() <= cached_refs + usize::from(entry.unsynced.is_some()) {
            entry.unsynced = None;
            entry.writable_mapping = false;
        }
    }

    pub(super) fn finish_flush(&self, start_page: u64, end_page: u64) {
        let indices: Vec<_> = self.pages.lock().tracked.range(start_page..end_page)
            .map(|(&index, _)| index)
            .collect();
        for index in indices {
            let cached = existing(self.key(index));
            let mut pages = self.pages.lock();
            if !pages.dirty.contains_key(&index) {
                if let Some(entry) = pages.tracked.get_mut(&index) {
                    Self::release_clean_pin(entry, cached.as_ref());
                    if entry.frame.strong_count() == 0 {
                        pages.tracked.remove(&index);
                    }
                }
            }
        }
    }

    fn writeback_page(
        &self,
        page_idx: u64,
        scratch: &mut [u8],
        flusher: &dyn Fn(u64, &[u8]) -> SysResult<()>,
    ) -> SysResult<bool> {
        // Sample the generation before reading any bytes. A writer which completes
        // after this snapshot must leave a dirty generation for the next writeback.
        let (generation, frame) = {
            let pages = self.pages.lock();
            let frame = pages.tracked.get(&page_idx)
                .and_then(|entry| entry.frame.upgrade());
            (pages.dirty.get(&page_idx).copied(), frame)
        };
        let wrote = if let Some(frame) = frame.or_else(|| existing(self.key(page_idx))) {
            unsafe { copy_live_bytes(frame.ppn.bytes_ptr(), scratch.as_mut_ptr(), PAGE_SIZE) };
            flusher(page_idx, scratch)?;
            true
        } else {
            false
        };

        let cached = existing(self.key(page_idx));
        let mut pages = self.pages.lock();
        if pages.dirty.get(&page_idx).copied() == generation {
            pages.dirty.remove(&page_idx);
            if let Some(entry) = pages.tracked.get_mut(&page_idx) {
                Self::release_clean_pin(entry, cached.as_ref());
                if entry.frame.strong_count() == 0 {
                    pages.tracked.remove(&page_idx);
                }
            }
        }
        Ok(wrote)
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
        let dirty_len = self.pages.lock().dirty.len();
        if dirty_len >= dirty_watermark() {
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
        // Opportunistic reclaim must not wait for another inode's writeback.
        if current_irq_depth() != 0 || !self.writeback.try_reserve() {
            return 0;
        }
        let _writeback = WritebackReservation(&self.writeback);
        let dirty_indices: Vec<u64> = self.pages.lock().dirty.keys().take(max_pages).copied().collect();
        if dirty_indices.is_empty() {
            return 0;
        }
        let mut flushed = 0usize;
        let mut scratch = alloc::vec![0u8; PAGE_SIZE];
        for page_idx in dirty_indices {
            match self.writeback_page(page_idx, &mut scratch, flusher) {
                Ok(true) => flushed += 1,
                Ok(false) => {}
                Err(_) => break,
            }
        }
        if flushed > 0 {
            DIRTY_WRITEBACKS.fetch_add(flushed, Ordering::Relaxed);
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
        if self.pages.lock().dirty.contains_key(&page_idx) {
            page.mark_dirty();
        }
        Ok(Some(Arc::new(page)))
    }

    fn mark_dirty(&self, page_idx: u64) {
        if let Some(frame) = self.resident_frame(page_idx) {
            self.pin_dirty(page_idx, frame);
        } else {
            self.pages.lock().mark_dirty(page_idx);
        }
    }

    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()> {
        let _writeback = self.writeback.reserve();
        if let Some(flusher) = &self.flusher {
            let indices: BTreeSet<u64> = {
                let pages = self.pages.lock();
                pages.dirty.range(start_page..end_page).map(|(&index, _)| index)
                    .chain(
                        pages.tracked.range(start_page..end_page)
                            .filter(|(_, entry)| entry.writable_mapping || entry.unsynced.is_some())
                            .map(|(&index, _)| index),
                    )
                    .collect()
            };
            if !indices.is_empty() {
                let mut scratch = alloc::vec![0u8; PAGE_SIZE];
                for index in indices {
                    self.writeback_page(index, &mut scratch, flusher)?;
                }
            }
        } else {
            self.pages.lock().dirty
                .retain(|&page_idx, _| page_idx < start_page || page_idx >= end_page);
        }
        Ok(())
    }

    fn truncate_from(&self, first_drop_page: u64) {
        let _writeback = self.writeback.reserve();
        let retired = {
            let mut pages = self.pages.lock();
            pages.dirty.retain(|&page_idx, _| page_idx < first_drop_page);
            pages.tracked.split_off(&first_drop_page)
        };
        discard_inode_pages(self.fs_id, self.inode_id, first_drop_page);
        drop(retired);
    }

    fn stats(&self) -> Option<PageCacheStats> {
        Some(statistics())
    }
}
