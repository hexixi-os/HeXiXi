use crate::config::PAGE_SIZE;
use crate::fs::qos::{self, IoClass};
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
#[cfg(target_os = "none")]
use lazy_static::lazy_static;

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

static DIRTY_FOREGROUND: AtomicUsize = AtomicUsize::new(0);
static DIRTY_BACKGROUND: AtomicUsize = AtomicUsize::new(0);
static DIRTY_CRITICAL: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn dirty_counter(class: IoClass) -> &'static AtomicUsize {
    match class {
        IoClass::Background => &DIRTY_BACKGROUND,
        IoClass::Normal => &DIRTY_FOREGROUND,
        IoClass::Critical => &DIRTY_CRITICAL,
    }
}

#[inline]
fn dirty_add(class: IoClass) {
    dirty_counter(class).fetch_add(1, Ordering::Relaxed);
}

#[inline]
fn dirty_remove(class: IoClass) {
    let counter = dirty_counter(class);
    let mut current = counter.load(Ordering::Relaxed);
    while current != 0 {
        match counter.compare_exchange_weak(
            current,
            current - 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(next) => current = next,
        }
    }
}

/// Global dirty budget in 4 KiB pages. The background share is capped so
/// foreground writes always retain a reserved portion; Critical writes may
/// consume the full budget, including the reserve.
pub(crate) fn dirty_budget() -> usize {
    dynamic_capacity().max(64)
}

pub(crate) fn background_dirty_limit() -> usize {
    // Background may use the entire non-critical dirty allowance.  The
    // Critical reserve remains protected: as soon as a Critical writer needs
    // pages it can consume (or evict) this share, and a Normal writer evicts
    // Background pages before crossing the same boundary.
    noncritical_dirty_limit().max(1)
}

/// Dirty pages a Critical-class writer may use beyond the non-critical limit.
pub(crate) fn critical_dirty_reserve() -> usize {
    dirty_budget() / 8
}

/// Non-critical (Background + Normal) dirty pages must stay within this cap
/// so the Critical class keeps its reservation available.
fn noncritical_dirty_limit() -> usize {
    dirty_budget().saturating_sub(critical_dirty_reserve())
}

pub(crate) fn dirty_foreground_pages() -> usize {
    DIRTY_FOREGROUND.load(Ordering::Relaxed)
}

pub(crate) fn dirty_background_pages() -> usize {
    DIRTY_BACKGROUND.load(Ordering::Relaxed)
}

pub(crate) fn dirty_critical_pages() -> usize {
    DIRTY_CRITICAL.load(Ordering::Relaxed)
}

pub(crate) fn dirty_total_pages() -> usize {
    dirty_background_pages()
        .saturating_add(dirty_foreground_pages())
        .saturating_add(dirty_critical_pages())
}

fn dirty_over_for_class(class: IoClass) -> bool {
    if !qos::dirty_class_enabled() {
        return dirty_total_pages() > dirty_budget();
    }
    match class {
        IoClass::Background => dirty_background_pages() > background_dirty_limit(),
        IoClass::Normal => {
            dirty_background_pages().saturating_add(dirty_foreground_pages())
                > noncritical_dirty_limit()
        }
        IoClass::Critical => dirty_total_pages() > dirty_budget(),
    }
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

fn registered_inode_caches() -> Vec<Arc<InodePageCache>> {
    let mut list = DIRTY_CACHES.lock();
    list.retain(|entry| entry.strong_count() > 0);
    list.iter().filter_map(Weak::upgrade).collect()
}

/// Flush dirty pages of one owner class across registered inode caches.
/// `foreground_priority` uses the blocking reservation path (used by Normal
/// and Critical writers that must free room); background work only tries once.
fn writeback_class_some(class: IoClass, mut budget: usize, foreground_priority: bool) -> usize {
    if budget == 0 {
        return 0;
    }
    let mut flushed = 0usize;
    for cache in registered_inode_caches() {
        if budget == 0 {
            break;
        }
        let done = cache.flush_dirty_batch_for(budget, Some(class), foreground_priority);
        flushed += done;
        budget = budget.saturating_sub(done);
    }
    flushed
}

/// Flush dirty pages across classes in page order without any class ordering.
/// Used only when the dirty-class mechanism is ablated: there is still a
/// global dirty budget and forward progress, but no class preference.
fn writeback_any_class(mut budget: usize, foreground_priority: bool) -> usize {
    if budget == 0 {
        return 0;
    }
    let mut flushed = 0usize;
    for cache in registered_inode_caches() {
        if budget == 0 {
            break;
        }
        let done = cache.flush_dirty_batch_for(budget, None, foreground_priority);
        flushed += done;
        budget = budget.saturating_sub(done);
    }
    flushed
}

/// Flushes up to `budget` dirty pages across registered inode caches without
/// holding `CACHE`, lowest class first: Background, then Normal, then Critical.
pub(super) fn writeback_some(budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    if !qos::dirty_class_enabled() {
        return writeback_any_class(budget, false);
    }
    let mut remaining = budget;
    let mut flushed = 0usize;
    for class in [IoClass::Background, IoClass::Normal, IoClass::Critical] {
        if remaining == 0 {
            break;
        }
        let done = writeback_class_some(class, remaining, false);
        flushed += done;
        remaining = remaining.saturating_sub(done);
    }
    flushed
}

/// One bounded background-writeback round. Background-owned dirty pages are
/// drained first, then Normal, then Critical, so a saturated background writer
/// throttles its own class before touching foreground or reserved pages.
pub(crate) fn background_writeback_step(budget: usize) -> usize {
    writeback_some(budget)
}

pub(crate) fn has_dirty_pages() -> bool {
    dirty_total_pages() != 0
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

#[derive(Clone, Copy)]
struct DirtyEntry {
    generation: u64,
    class: IoClass,
    /// Dirty 512-byte sectors in this page. A small overwrite only dirties the
    /// touched sectors; the inline Critical fast path uses this to avoid
    /// writing a full 4 KiB page (and holding the worker reservation longer).
    sectors: u16,
}

#[derive(Default)]
struct InodePages {
    tracked: BTreeMap<u64, TrackedPage>,
    dirty: BTreeMap<u64, DirtyEntry>,
    dirty_gen: u64,
}

impl InodePages {
    fn mark_dirty(&mut self, page_idx: u64, class: IoClass) {
        self.mark_dirty_sectors(page_idx, class, u16::MAX);
    }

    fn mark_dirty_sectors(&mut self, page_idx: u64, class: IoClass, sectors: u16) {
        self.dirty_gen = self.dirty_gen.wrapping_add(1);
        let previous = self.dirty.get(&page_idx).map(|entry| entry.class);
        let previous_sectors = self.dirty.get(&page_idx).map_or(0, |entry| entry.sectors);
        // Owner class is the class of the most recent dirtying writer
        // (last-writer-wins), not the highest class ever seen. A lower-class
        // overwrite is therefore charged to the lower class' quota instead of
        // living forever in the Critical reserve. When the page is cleaned
        // (`remove_dirty` / truncate) the entry disappears, so the next write
        // establishes a fresh owner.
        if previous != Some(class) {
            if let Some(previous) = previous {
                dirty_remove(previous);
                if previous > class {
                    qos::record_owner_downgrade();
                }
            }
            dirty_add(class);
        }
        self.dirty.insert(
            page_idx,
            DirtyEntry {
                generation: self.dirty_gen,
                class,
                sectors: previous_sectors | sectors,
            },
        );
    }

    fn dirty_entry(&self, page_idx: u64) -> Option<DirtyEntry> {
        self.dirty.get(&page_idx).copied()
    }

    fn remove_dirty(&mut self, page_idx: u64) -> Option<DirtyEntry> {
        let entry = self.dirty.remove(&page_idx)?;
        dirty_remove(entry.class);
        Some(entry)
    }

    fn discard_dirty_range(&mut self, start: u64, end: u64) {
        let removed: Vec<IoClass> = self.dirty.range(start..end).map(|(_, entry)| entry.class).collect();
        self.dirty.retain(|&page_idx, _| page_idx < start || page_idx >= end);
        for class in removed {
            dirty_remove(class);
        }
    }

    fn truncate_dirty_from(&mut self, first_drop: u64) {
        let removed: Vec<IoClass> = self.dirty.range(first_drop..).map(|(_, entry)| entry.class).collect();
        self.dirty.retain(|&page_idx, _| page_idx < first_drop);
        for class in removed {
            dirty_remove(class);
        }
    }
}

#[derive(Default)]
struct Writeback {
    active: AtomicBool,
    foreground_waiters: AtomicUsize,
    waiters: WaitQueue,
}

impl Writeback {
    fn try_reserve_background(&self) -> Option<WritebackReservation<'_>> {
        // A foreground waiter always makes a new background acquisition yield.
        // With the dirty layer enabled this happens per page; when ablated a
        // background batch holds one reservation and only yields between
        // batches. Either way a foreground waiter must make progress and
        // cannot be starved by a background task re-acquiring immediately.
        if self.foreground_waiters.load(Ordering::Acquire) != 0 {
            qos::record_background_reservation_yield();
            return None;
        }
        self.active
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| {
                qos::record_background_reservation_taken();
                WritebackReservation(self)
            })
    }

    fn reserve(&self) -> WritebackReservation<'_> {
        // Mark a foreground waiter so an in-progress background batch yields
        // after its current page instead of holding the inode for the batch.
        self.foreground_waiters.fetch_add(1, Ordering::AcqRel);
        let immediate = self
            .active
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        if immediate {
            qos::record_foreground_reservation_immediate();
        } else {
            qos::record_foreground_reservation_wait();
            #[cfg(target_os = "none")]
            let wait_start = crate::arch::read_ticks();
            self.waiters.wait_until_uninterruptible(|| {
                self.active
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            });
            #[cfg(target_os = "none")]
            crate::fs::latency::record(
                crate::fs::latency::WaitKind::FsyncWaitWriteback,
                crate::arch::read_ticks().saturating_sub(wait_start),
            );
        }
        self.foreground_waiters.fetch_sub(1, Ordering::AcqRel);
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

/// Offload hook used by Ext4-owned page caches.  All Ext4 metadata/data
/// mutations are serialized by the single transaction worker, so flush and
/// page-cache truncate operations for Ext4 files are submitted as jobs and run
/// there without holding the old inode writeback reservation across block I/O.
/// Non-Ext4 caches leave this None and keep the local reservation behaviour.
pub(crate) trait CacheTxnOps: Send + Sync {
    fn in_worker(&self) -> bool;
    fn submit_flush_range(
        &self,
        cache: Weak<InodePageCache>,
        start_page: u64,
        end_page: u64,
    ) -> SysResult<()>;
    fn submit_evict(
        &self,
        cache: Weak<InodePageCache>,
        max_pages: usize,
        class: Option<IoClass>,
        foreground_priority: bool,
    ) -> usize;
    fn submit_truncate(&self, cache: Weak<InodePageCache>, first_drop_page: u64);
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
    /// Optional multi-page flusher used only inside the Ext4 transaction
    /// owner.  Slot i corresponds to page_indices[i] and data[i*PAGE_SIZE..].
    batch_flusher: Option<
        Box<dyn Fn(&[u64], &[u8]) -> SysResult<()> + Send + Sync>,
    >,
    /// Optional metadata-stable in-place flusher.  Returns `Ok(false)` before
    /// writing anything when the mapped data shape cannot be handled inline.
    inline_flusher: Option<
        Box<dyn Fn(&[u64], &[u8], &[u16]) -> SysResult<bool> + Send + Sync>,
    >,
    txn_offload: Option<Arc<dyn CacheTxnOps>>,
    /// Weak self-reference used when submitting offload jobs from `&self`.
    self_ref: IrqSpinLock<Option<Weak<InodePageCache>>>,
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
            batch_flusher: None,
            inline_flusher: None,
            txn_offload: None,
            self_ref: IrqSpinLock::new_leveled(None, 3, "PageCache self reference"),
        }
    }

    pub fn with_flusher(
        mut self,
        flusher: impl Fn(u64, &[u8]) -> SysResult<()> + Send + Sync + 'static,
    ) -> Self {
        self.flusher = Some(Box::new(flusher));
        self
    }

    pub(crate) fn with_txn_offload(mut self, ops: Arc<dyn CacheTxnOps>) -> Self {
        self.txn_offload = Some(ops);
        self
    }

    pub(crate) fn with_batch_flusher(
        mut self,
        flusher: impl Fn(&[u64], &[u8]) -> SysResult<()> + Send + Sync + 'static,
    ) -> Self {
        self.batch_flusher = Some(Box::new(flusher));
        self
    }

    pub(crate) fn with_inline_flusher(
        mut self,
        flusher: impl Fn(&[u64], &[u8], &[u16]) -> SysResult<bool> + Send + Sync + 'static,
    ) -> Self {
        self.inline_flusher = Some(Box::new(flusher));
        self
    }

    pub(crate) fn bind_self(&self, cache: &Arc<InodePageCache>) {
        *self.self_ref.lock() = Some(Arc::downgrade(cache));
    }

    pub(crate) fn inode_id_value(&self) -> u32 {
        self.inode_id
    }

    pub(crate) fn dirty_matching_count(&self, class: Option<IoClass>) -> usize {
        self.pages
            .lock()
            .dirty
            .iter()
            .filter(|(_, entry)| class.map_or(true, |wanted| entry.class == wanted))
            .count()
    }

    fn offloaded(&self) -> Option<(Arc<dyn CacheTxnOps>, Weak<InodePageCache>)> {
        let ops = self.txn_offload.as_ref()?.clone();
        if ops.in_worker() {
            return None;
        }
        let weak = self.self_ref.lock().clone()?;
        Some((ops, weak))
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
        #[cfg(target_os = "none")]
        let load_start = crate::arch::read_ticks();
        let loaded = get_or_load(self.key(page_idx), access, |buf| (self.loader)(page_idx, buf));
        #[cfg(target_os = "none")]
        crate::fs::latency::record(
            crate::fs::latency::WaitKind::PageLoad,
            crate::arch::read_ticks().saturating_sub(load_start),
        );
        let Some(frame) = loaded? else {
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

    pub(super) fn pin_dirty(&self, page_idx: u64, frame: Arc<FrameTracker>, class: IoClass) {
        self.pin_dirty_sectors(page_idx, frame, class, u16::MAX);
    }

    pub(super) fn pin_dirty_sectors(
        &self,
        page_idx: u64,
        frame: Arc<FrameTracker>,
        class: IoClass,
        sectors: u16,
    ) {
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
        pages.mark_dirty_sectors(page_idx, class, sectors);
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
            (pages.dirty_entry(page_idx).map(|entry| entry.generation), frame)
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
        if pages.dirty_entry(page_idx).map(|entry| entry.generation) == generation {
            if generation.is_some() {
                if let Some(removed) = pages.remove_dirty(page_idx) {
                    qos::record_writeback_page(removed.class);
                }
            }
            if let Some(entry) = pages.tracked.get_mut(&page_idx) {
                Self::release_clean_pin(entry, cached.as_ref());
                if entry.frame.strong_count() == 0 {
                    pages.tracked.remove(&page_idx);
                }
            }
        }
        drop(pages);
        wake_dirty_evict_waiters();
        Ok(wrote)
    }

    fn writeback_pages_batch(
        &self,
        indices: &[u64],
        batch_flusher: &dyn Fn(&[u64], &[u8]) -> SysResult<()>,
    ) -> SysResult<usize> {
        const MAX_BATCH: usize = 8;
        let count = indices.len().min(MAX_BATCH);
        if count == 0 {
            return Ok(0);
        }
        let mut scratch = alloc::vec![0u8; count * PAGE_SIZE];
        let mut generations: Vec<Option<u64>> = Vec::with_capacity(count);
        let mut active: Vec<u64> = Vec::with_capacity(count);
        for &page_idx in indices.iter().take(count) {
            let (generation, frame) = {
                let pages = self.pages.lock();
                let frame = pages.tracked.get(&page_idx)
                    .and_then(|entry| entry.frame.upgrade());
                (pages.dirty_entry(page_idx).map(|entry| entry.generation), frame)
            };
            if let Some(frame) = frame.or_else(|| existing(self.key(page_idx))) {
                let start = active.len() * PAGE_SIZE;
                unsafe {
                    copy_live_bytes(
                        frame.ppn.bytes_ptr(),
                        scratch.as_mut_ptr().add(start),
                        PAGE_SIZE,
                    );
                }
                active.push(page_idx);
                generations.push(generation);
            }
        }
        if active.is_empty() {
            return Ok(0);
        }
        batch_flusher(&active, &scratch[..active.len() * PAGE_SIZE])?;
        for (slot, &page_idx) in active.iter().enumerate() {
            let generation = generations[slot];
            let cached = existing(self.key(page_idx));
            let mut pages = self.pages.lock();
            if pages.dirty_entry(page_idx).map(|entry| entry.generation) == generation {
                if generation.is_some() {
                    if let Some(removed) = pages.remove_dirty(page_idx) {
                        qos::record_writeback_page(removed.class);
                    }
                }
                if let Some(entry) = pages.tracked.get_mut(&page_idx) {
                    Self::release_clean_pin(entry, cached.as_ref());
                    if entry.frame.strong_count() == 0 {
                        pages.tracked.remove(&page_idx);
                    }
                }
            }
        }
        wake_dirty_evict_waiters();
        Ok(active.len())
    }

    /// Try to flush a metadata-stable in-place data update in the submitting
    /// task instead of queueing behind background Ext4 jobs.  Only full pages
    /// that the Ext4 callback can overwrite without touching metadata are
    /// eligible; the callback performs a preflight and returns `Ok(false)`
    /// before writing when it must fall back to the transaction owner.
    pub(crate) fn try_flush_range_inline(
        &self,
        start_page: u64,
        end_page: u64,
    ) -> SysResult<bool> {
        let Some(flusher) = self.inline_flusher.as_ref() else {
            return Ok(false);
        };
        let (dirty, has_other) = {
            let pages = self.pages.lock();
            let dirty: Vec<u64> = pages
                .dirty
                .range(start_page..end_page)
                .map(|(&index, _)| index)
                .collect();
            let has_other = pages.tracked.range(start_page..end_page).any(|(&index, entry)| {
                (entry.writable_mapping || entry.unsynced.is_some())
                    && !pages.dirty.contains_key(&index)
            });
            (dirty, has_other)
        };
        if has_other || dirty.len() > 8 {
            return Ok(false);
        }
        if dirty.is_empty() {
            return Ok(true);
        }
        let mut scratch = alloc::vec![0u8; dirty.len() * PAGE_SIZE];
        let mut generations = Vec::with_capacity(dirty.len());
        let mut masks = Vec::with_capacity(dirty.len());
        let mut active = Vec::with_capacity(dirty.len());
        for &page_idx in &dirty {
            let (generation, mask, frame) = {
                let pages = self.pages.lock();
                let frame = pages
                    .tracked
                    .get(&page_idx)
                    .and_then(|entry| entry.frame.upgrade());
                let entry = pages.dirty_entry(page_idx);
                (
                    entry.map(|entry| entry.generation),
                    entry.map_or(0, |entry| entry.sectors),
                    frame,
                )
            };
            let Some(frame) = frame.or_else(|| existing(self.key(page_idx))) else {
                return Ok(false);
            };
            let offset = active.len() * PAGE_SIZE;
            unsafe {
                copy_live_bytes(
                    frame.ppn.bytes_ptr(),
                    scratch.as_mut_ptr().add(offset),
                    PAGE_SIZE,
                );
            }
            active.push(page_idx);
            generations.push(generation);
            masks.push(mask);
        }
        if !flusher(&active, &scratch[..active.len() * PAGE_SIZE], &masks)? {
            return Ok(false);
        }
        for (slot, &page_idx) in active.iter().enumerate() {
            let generation = generations[slot];
            let cached = existing(self.key(page_idx));
            let mut pages = self.pages.lock();
            if pages.dirty_entry(page_idx).map(|entry| entry.generation) == generation {
                if generation.is_some() {
                    if let Some(removed) = pages.remove_dirty(page_idx) {
                        qos::record_writeback_page(removed.class);
                    }
                }
                if let Some(entry) = pages.tracked.get_mut(&page_idx) {
                    Self::release_clean_pin(entry, cached.as_ref());
                    if entry.frame.strong_count() == 0 {
                        pages.tracked.remove(&page_idx);
                    }
                }
            }
        }
        wake_dirty_evict_waiters();
        Ok(true)
    }

    /// Writes `src` into a cached page when caching is enabled, marking it dirty and
    /// enforcing the class dirty budget. Background writeback is performed by the
    /// kernel writeback worker; fsync and memory pressure flush synchronously.
    ///
    /// Returns `Ok(false)` when `POLICY == Policy::None` so callers can write directly to storage.
    pub(super) fn write_cached_page(
        &self,
        page_idx: u64,
        offset: usize,
        src: &[u8],
        full_overwrite: bool,
    ) -> SysResult<bool> {
        self.write_cached_page_class(page_idx, offset, src, full_overwrite, qos::current_io_class())
    }

    pub(super) fn write_cached_page_class(
        &self,
        page_idx: u64,
        offset: usize,
        src: &[u8],
        full_overwrite: bool,
        class: IoClass,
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
            let sectors = (((offset % 512) + n + 511) / 512) as u32;
            let first_sector = offset / 512;
            let mask = if sectors == 0 {
                0
            } else {
                let bits = ((1u32 << sectors) - 1) << first_sector;
                bits as u16
            };
            self.pin_dirty_sectors(page_idx, frame, class, mask);
            self.throttle_dirty(class);
            wake_background_writer();
        }
        Ok(true)
    }

    /// Enforce the class dirty budget. Background writers self-throttle only
    /// their own pages. Normal writers keep non-critical dirty pages within
    /// `budget - critical_dirty_reserve()` by evicting Background pages and
    /// then Normal pages, never Critical pages. Critical writers may use the
    /// full budget and evict Background, then Normal, and finally Critical
    /// pages only if still over budget.
    fn throttle_dirty(&self, class: IoClass) {
        #[cfg(target_os = "none")]
        let start = crate::arch::read_ticks();
        // Only a call that actually exceeded the budget counts as throttle
        // wait; the common fast path (no excess) is not a wait at all.
        #[allow(unused_mut)]
        let mut throttled = false;
        if self.txn_offload.is_some() {
            #[cfg(target_os = "none")]
            {
                // J3: the submitting task only wakes the background eviction
                // worker and sleeps on a threshold WaitQueue.  It never runs
                // writeback itself, and no reservation/lock is held while
                // waiting.  The dirty budget is still enforced as bounded
                // backpressure (Background waits at its own cap; Normal keeps
                // the Critical reserve; Critical waits only at the global cap).
                if dirty_over_for_class(class) {
                    throttled = true;
                    wake_background_writer();
                    DIRTY_EVICT_WAITERS.wait_until_uninterruptible(|| !dirty_over_for_class(class));
                }
                if throttled {
                    qos::record_dirty_throttle(class);
                    if class.is_critical() {
                        qos::record_critical_over_budget();
                    }
                    crate::fs::latency::record(
                        crate::fs::latency::WaitKind::DirtyThrottle,
                        crate::arch::read_ticks().saturating_sub(start),
                    );
                }
                return;
            }
        }
        if !qos::dirty_class_enabled() {
            // Ablated dirty layer: no class reserve and no class ordering.
            // Keep one global dirty budget so the cache cannot pin unbounded
            // dirty memory; a writer of any class flushes pages in page order.
            let budget = dirty_budget();
            for _ in 0..16 {
                let total = dirty_total_pages();
                if total <= budget {
                    break;
                }
                throttled = true;
                let excess = (total - budget).min(16);
                let done = writeback_any_class(excess, true);
                if done == 0 {
                    break;
                }
            }
        } else {
        match class {
            IoClass::Background => {
                let limit = background_dirty_limit();
                for _ in 0..8 {
                    let over = dirty_background_pages().saturating_sub(limit);
                    if over == 0 {
                        break;
                    }
                    throttled = true;
                    let done = writeback_class_some(IoClass::Background, over.min(16), false);
                    if done == 0 {
                        break;
                    }
                }
            }
            IoClass::Normal => {
                let limit = noncritical_dirty_limit();
                for _ in 0..16 {
                    let noncritical =
                        dirty_background_pages().saturating_add(dirty_foreground_pages());
                    if noncritical <= limit {
                        break;
                    }
                    throttled = true;
                    let excess = (noncritical - limit).min(16);
                    let background = dirty_background_pages();
                    let mut done = 0usize;
                    if background > 0 {
                        done += writeback_class_some(
                            IoClass::Background,
                            excess.min(background),
                            true,
                        );
                    }
                    let noncritical =
                        dirty_background_pages().saturating_add(dirty_foreground_pages());
                    if noncritical <= limit {
                        break;
                    }
                    let excess = (noncritical - limit).min(16);
                    let normal = dirty_foreground_pages();
                    if normal > 0 {
                        done += writeback_class_some(IoClass::Normal, excess.min(normal), true);
                    }
                    if done == 0 {
                        break;
                    }
                }
            }
            IoClass::Critical => {
                let budget = dirty_budget();
                for _ in 0..16 {
                    let total = dirty_total_pages();
                    if total <= budget {
                        break;
                    }
                    throttled = true;
                    let excess = (total - budget).min(16);
                    let background = dirty_background_pages();
                    let mut done = 0usize;
                    if background > 0 {
                        done += writeback_class_some(
                            IoClass::Background,
                            excess.min(background),
                            true,
                        );
                    }
                    let total = dirty_total_pages();
                    if total <= budget {
                        break;
                    }
                    throttled = true;
                    let excess = (total - budget).min(16);
                    let normal = dirty_foreground_pages();
                    if normal > 0 {
                        done += writeback_class_some(IoClass::Normal, excess.min(normal), true);
                    }
                    let total = dirty_total_pages();
                    if total <= budget {
                        break;
                    }
                    throttled = true;
                    let excess = (total - budget).min(16);
                    let critical = dirty_critical_pages();
                    if critical > 0 {
                        done +=
                            writeback_class_some(IoClass::Critical, excess.min(critical), true);
                    }
                    if done == 0 {
                        break;
                    }
                }
            }
        }
        }
        if throttled {
            qos::record_dirty_throttle(class);
            if class.is_critical() {
                qos::record_critical_over_budget();
            }
        }
        #[cfg(target_os = "none")]
        if throttled {
            crate::fs::latency::record(
                crate::fs::latency::WaitKind::DirtyThrottle,
                crate::arch::read_ticks().saturating_sub(start),
            );
        }
    }

    /// Flushes up to `max_pages` dirty pages belonging to this inode and releases their unsynced pin.
    #[allow(dead_code)] // used by the host ext4 probe
    pub(super) fn flush_dirty_batch(&self, max_pages: usize) -> usize {
        self.flush_dirty_batch_for(max_pages, None, false)
    }

    /// Flush a bounded batch, optionally only one owner class. The reservation
    /// is acquired per page so a foreground fsync overtakes a background batch
    /// after at most its current page instead of waiting for the whole batch.
    pub(super) fn flush_dirty_batch_for(
        &self,
        max_pages: usize,
        class: Option<IoClass>,
        foreground_priority: bool,
    ) -> usize {
        if max_pages == 0 || current_irq_depth() != 0 {
            return 0;
        }
        if let Some((ops, weak)) = self.offloaded() {
            let pending = self.dirty_matching_count(class);
            if pending == 0 {
                return 0;
            }
            return ops.submit_evict(weak, max_pages.min(pending), class, foreground_priority);
        }
        self.flush_dirty_batch_inner(max_pages, class, foreground_priority, true)
    }

    /// Core batch implementation.  `reserve == false` is only used inside the
    /// single Ext4 transaction worker, where all Ext4 cache flush/truncate jobs
    /// are already serialized and must not hold the writeback reservation
    /// across block I/O.
    pub(crate) fn flush_dirty_batch_inner(
        &self,
        max_pages: usize,
        class: Option<IoClass>,
        foreground_priority: bool,
        reserve: bool,
    ) -> usize {
        let Some(flusher) = &self.flusher else {
            return 0;
        };
        let mut flushed = 0usize;
        let mut scratch = alloc::vec![0u8; PAGE_SIZE];
        let batch_reservation = if reserve
            && !qos::fsync_priority_enabled()
            && !foreground_priority
        {
            match self.writeback.try_reserve_background() {
                Some(reservation) => Some(reservation),
                None => return 0,
            }
        } else {
            None
        };
        if !reserve {
            if let Some(batch) = &self.batch_flusher {
                let mut flushed = 0usize;
                while flushed < max_pages {
                    let indices: Vec<u64> = {
                        let pages = self.pages.lock();
                        pages
                            .dirty
                            .iter()
                            .filter(|(_, entry)| {
                                class.map_or(true, |wanted| entry.class == wanted)
                            })
                            .map(|(&index, _)| index)
                            .take((max_pages - flushed).min(8))
                            .collect()
                    };
                    if indices.is_empty() {
                        break;
                    }
                    match self.writeback_pages_batch(&indices, batch.as_ref()) {
                        Ok(0) => break,
                        Ok(done) => flushed += done,
                        Err(_) => break,
                    }
                }
                if flushed > 0 {
                    DIRTY_WRITEBACKS.fetch_add(flushed, Ordering::Relaxed);
                }
                return flushed;
            }
        }
        for _ in 0..max_pages {
            let page_idx = {
                let pages = self.pages.lock();
                pages.dirty.iter()
                    .find(|(_, entry)| class.map_or(true, |wanted| entry.class == wanted))
                    .map(|(&index, _)| index)
            };
            let Some(page_idx) = page_idx else { break; };
            let reservation = if !reserve || batch_reservation.is_some() {
                None
            } else if foreground_priority {
                Some(self.writeback.reserve())
            } else {
                self.writeback.try_reserve_background()
            };
            if reserve && batch_reservation.is_none() && reservation.is_none() {
                break;
            }
            let _writeback = reservation;
            let still_dirty = {
                let pages = self.pages.lock();
                pages.dirty.get(&page_idx).map_or(false, |entry| {
                    class.map_or(true, |wanted| entry.class == wanted)
                })
            };
            if !still_dirty {
                continue;
            }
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

    pub(crate) fn flush_range_inner(
        &self,
        start_page: u64,
        end_page: u64,
        reserve: bool,
    ) -> SysResult<()> {
        let _writeback = reserve.then(|| self.writeback.reserve());
        #[cfg(target_os = "none")]
        let own_start = crate::arch::read_ticks();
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
                if !reserve {
                    if let Some(batch) = &self.batch_flusher {
                        for chunk in indices.iter().copied().collect::<Vec<_>>().chunks(8) {
                            self.writeback_pages_batch(chunk, batch.as_ref())?;
                        }
                    } else {
                        let mut scratch = alloc::vec![0u8; PAGE_SIZE];
                        for index in indices {
                            self.writeback_page(index, &mut scratch, flusher)?;
                        }
                    }
                } else {
                    let mut scratch = alloc::vec![0u8; PAGE_SIZE];
                    for index in indices {
                        self.writeback_page(index, &mut scratch, flusher)?;
                    }
                }
            }
        } else {
            self.pages.lock().discard_dirty_range(start_page, end_page);
        }
        #[cfg(target_os = "none")]
        crate::fs::latency::record(
            crate::fs::latency::WaitKind::FsyncOwnWriteback,
            crate::arch::read_ticks().saturating_sub(own_start),
        );
        Ok(())
    }

    pub(crate) fn truncate_from_inner(&self, first_drop_page: u64, reserve: bool) {
        let _writeback = reserve.then(|| self.writeback.reserve());
        let retired = {
            let mut pages = self.pages.lock();
            pages.truncate_dirty_from(first_drop_page);
            pages.tracked.split_off(&first_drop_page)
        };
        discard_inode_pages(self.fs_id, self.inode_id, first_drop_page);
        drop(retired);
        wake_dirty_evict_waiters();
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
        let class = qos::current_io_class();
        if let Some(frame) = self.resident_frame(page_idx) {
            self.pin_dirty(page_idx, frame, class);
        } else {
            self.pages.lock().mark_dirty(page_idx, class);
        }
    }

    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()> {
        if let Some((ops, weak)) = self.offloaded() {
            return ops.submit_flush_range(weak, start_page, end_page);
        }
        self.flush_range_inner(start_page, end_page, true)
    }

    fn truncate_from(&self, first_drop_page: u64) {
        if let Some((ops, weak)) = self.offloaded() {
            ops.submit_truncate(weak, first_drop_page);
            return;
        }
        self.truncate_from_inner(first_drop_page, true);
    }

    fn stats(&self) -> Option<PageCacheStats> {
        Some(statistics())
    }
}

impl Drop for InodePageCache {
    fn drop(&mut self) {
        let pages = self.pages.lock();
        for entry in pages.dirty.values() {
            dirty_remove(entry.class);
        }
    }
}

#[cfg(target_os = "none")]
lazy_static! {
    static ref BACKGROUND_WRITEBACK_WAKE: WaitQueue = WaitQueue::new();
    static ref DIRTY_EVICT_WAITERS: WaitQueue = WaitQueue::new();
}

#[cfg(target_os = "none")]
static BACKGROUND_WRITEBACK_PENDING: AtomicBool = AtomicBool::new(false);

/// Wake the kernel writeback worker. The pending flag collapses a burst of
/// writers into one wait-queue wakeup; the worker clears it before each pass.
#[cfg(target_os = "none")]
pub(crate) fn wake_background_writer() {
    if !BACKGROUND_WRITEBACK_PENDING.swap(true, Ordering::AcqRel) {
        BACKGROUND_WRITEBACK_WAKE.wake_all(PollEvents::all());
    }
}

#[cfg(not(target_os = "none"))]
pub(crate) fn wake_background_writer() {}

#[cfg(target_os = "none")]
fn wake_dirty_evict_waiters() {
    DIRTY_EVICT_WAITERS.wake_all(PollEvents::all());
}

#[cfg(not(target_os = "none"))]
fn wake_dirty_evict_waiters() {}

/// Kernel background writeback execution context. It runs as a normal task
/// (so blocking locks and I/O waits are schedulable) whose scheduling policy
/// is SCHED_BATCH, hence its block requests are Background class. The task
/// yields after each bounded batch and parks when there is no dirty work.
#[cfg(target_os = "none")]
pub(crate) fn background_worker_entry() -> ! {
    loop {
        qos::record_background_worker_pass();
        BACKGROUND_WRITEBACK_PENDING.store(false, Ordering::Release);
        let flushed = background_writeback_step(16);
        if flushed == 0 {
            let token = crate::sync::register_event(&BACKGROUND_WRITEBACK_WAKE);
            if BACKGROUND_WRITEBACK_PENDING.load(Ordering::Acquire) {
                drop(token);
                // New work arrived while this pass could not flush a page.
                // Requeue instead of spinning, so foreground tasks keep their slices.
                crate::task::suspend_current_and_run_next();
                continue;
            }
            let delay = if has_dirty_pages() { 2_000_000 } else { 50_000_000 };
            let deadline = crate::timer::get_time_ns().saturating_add(delay);
            let _ = crate::sync::park_registered(alloc::vec![token], Some(deadline));
        } else {
            crate::task::suspend_current_and_run_next();
        }
    }
}
