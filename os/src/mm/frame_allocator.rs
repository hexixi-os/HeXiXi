use super::buddy::page_desc::{Page, ALLOCATED};
use super::buddy::{Buddy, MAX_ORDER};
use super::{PhysAddr, PhysPageNum, PhysPageNumExt};
use crate::config::{MEMORY_END, PAGE_SIZE};
use crate::sync::{IrqSpinLock, PerCpu};
use core::fmt::{self, Debug, Formatter};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use lazy_static::*;

/// 实际可用的物理内存末尾（由 DTB 动态探测，缺省用配置值）
static RAM_END: AtomicUsize = AtomicUsize::new(MEMORY_END);
static TOTAL_FRAMES: AtomicUsize = AtomicUsize::new(0);
static FREE_FRAMES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watermarks {
    pub min: usize,
    pub low: usize,
    pub high: usize,
}

pub fn set_ram_end(v: usize) {
    RAM_END.store(v, Ordering::Relaxed);
}

pub fn ram_end() -> usize {
    RAM_END.load(Ordering::Relaxed)
}

pub(crate) fn total_frame_count() -> usize {
    TOTAL_FRAMES.load(Ordering::Relaxed)
}

pub(crate) fn watermarks() -> Watermarks {
    let total = TOTAL_FRAMES.load(Ordering::Relaxed);
    let min = (total / 50).max(64).min(total / 4);
    let low = (total * 3 / 50).max(192).min(total / 3);
    let high = (total * 3 / 25).max(384).min(total / 2);
    Watermarks {
        min,
        low: low.max(min),
        high: high.max(low),
    }
}

pub struct FrameTracker {
    pub ppn: PhysPageNum,
    charge: Option<&'static AtomicUsize>,
}

impl FrameTracker {
    pub fn new(ppn: PhysPageNum) -> Self {
        unsafe { core::ptr::write_bytes(ppn.bytes_ptr(), 0, PAGE_SIZE) };
        Self::new_uninit(ppn)
    }

    fn new_uninit(ppn: PhysPageNum) -> Self {
        Self { ppn, charge: None }
    }
}

impl Debug for FrameTracker {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("FrameTracker:PPN={:#x}", self.ppn.0))
    }
}

impl Drop for FrameTracker {
    fn drop(&mut self) {
        frame_dealloc(self.ppn);
        if let Some(charge) = self.charge {
            charge.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

const MAGAZINE_CAPACITY: usize = 64;
const MAGAZINE_BATCH: usize = 16;

struct FrameMagazine {
    frames: [AtomicUsize; MAGAZINE_CAPACITY],
    // Only the owning CPU updates the stack index, with local IRQs masked.
    len: AtomicUsize,
}

impl FrameMagazine {
    const fn new() -> Self {
        const EMPTY: AtomicUsize = AtomicUsize::new(0);
        Self {
            frames: [EMPTY; MAGAZINE_CAPACITY],
            len: AtomicUsize::new(0),
        }
    }

    fn take(slot: &AtomicUsize) -> Option<PhysPageNum> {
        slot.swap(0, Ordering::Acquire).checked_sub(1).map(PhysPageNum)
    }

    fn pop(&self) -> Option<PhysPageNum> {
        let mut len = self.len.load(Ordering::Relaxed);
        while len != 0 {
            len -= 1;
            // A remote allocation under pressure may have emptied this slot.
            if let Some(ppn) = Self::take(&self.frames[len]) {
                self.len.store(len, Ordering::Relaxed);
                return Some(ppn);
            }
        }
        self.len.store(0, Ordering::Relaxed);
        None
    }

    fn is_full(&self) -> bool {
        self.len.load(Ordering::Relaxed) == MAGAZINE_CAPACITY
    }

    fn push(&self, ppn: PhysPageNum) {
        let len = self.len.load(Ordering::Relaxed);
        self.frames[len].store(ppn.0 + 1, Ordering::Release);
        self.len.store(len + 1, Ordering::Relaxed);
    }

    fn steal(&self) -> Option<PhysPageNum> {
        // Leave the owner's stack index alone. The atomic slot transfer permits
        // stealing even when the owner is idle with interrupts disabled.
        self.frames
            .iter()
            .rev()
            .filter(|slot| slot.load(Ordering::Relaxed) != 0)
            .find_map(Self::take)
    }
}

struct FrameAllocator {
    start: usize,
    pages: &'static [Page],
    buddy: IrqSpinLock<Buddy<'static>>,
}

impl FrameAllocator {
    fn new(first: PhysPageNum, end: PhysPageNum) -> Self {
        let available = end.0 - first.0;
        let desc_size = core::mem::size_of::<Page>();
        // Carve out the descriptor array from the range before publishing
        // any free frames. It remains in the direct map for the kernel's life.
        let unit = PAGE_SIZE + desc_size;
        let reserved = (available * desc_size + unit - 1) / unit;
        let start = first.0 + reserved;
        let count = end.0 - start;
        let pages = if count == 0 {
            &[]
        } else {
            let ptr = first.bytes_ptr().cast::<Page>();
            // No other allocator manages these reserved physical pages.
            unsafe {
                for index in 0..count {
                    ptr.add(index).write(Page::new());
                }
                core::slice::from_raw_parts(ptr, count)
            }
        };
        Self {
            start,
            pages,
            buddy: IrqSpinLock::new_leveled(Buddy::new(start, pages), 7, "FrameAllocator buddy"),
        }
    }

    fn try_claim(&self, pfn: usize, count: usize, reserve: usize) -> bool {
        // Ordinary allocations leave wmark_min for the kernel heap. Check and
        // charge together: other CPUs can claim magazine pages without the buddy lock.
        if FREE_FRAMES.fetch_update(Ordering::Release, Ordering::Relaxed, |free| {
            free.checked_sub(count).filter(|&left| left >= reserve)
        }).is_err() {
            return false;
        }
        let first = pfn - self.start;
        for page in &self.pages[first..first + count] {
            assert!(
                page.ref_count.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed).is_ok(),
                "Frame range starting at PFN {pfn:#x} is already allocated"
            );
        }
        true
    }

    fn release_refs(&self, pfn: usize, count: usize) {
        let first = pfn - self.start;
        for page in &self.pages[first..first + count] {
            assert!(
                page.ref_count.compare_exchange(1, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok(),
                "Frame range starting at PFN {pfn:#x} has not been allocated"
            );
        }
    }

    fn alloc(&self, refill: bool, reserve: usize) -> Option<PhysPageNum> {
        MAGAZINES.with_current(|local| {
            let ppn = local.pop().or_else(|| self.refill(local, refill))?;
            if !self.try_claim(ppn.0, 1, reserve) {
                local.push(ppn);
                return None;
            }
            Some(ppn)
        })
    }

    fn refill(&self, local: &FrameMagazine, refill: bool) -> Option<PhysPageNum> {
        {
            let mut buddy = self.buddy.lock();
            if let Some(pfn) = buddy.alloc_pages(0) {
                if refill {
                    for _ in 1..MAGAZINE_BATCH {
                        let Some(spare) = buddy.alloc_pages(0) else { break };
                        local.push(PhysPageNum(spare));
                    }
                }
                return Some(PhysPageNum(pfn));
            }
        }
        let owner = crate::arch::hart_id();
        loop {
            for cpu in 0..hx_sync::MAX_CPUS {
                if cpu != owner {
                    if let Some(ppn) = MAGAZINES.get(cpu).steal() {
                        return Some(ppn);
                    }
                }
            }
            if let Some(pfn) = self.buddy.lock().alloc_pages(0) {
                return Some(PhysPageNum(pfn));
            }
            // A fast-path push publishes its slot after counting the frame; a
            // concurrent pop accounts for the frame before re-enabling IRQs.
            // Neither operation needs this lock to finish.
            if FREE_FRAMES.load(Ordering::Acquire) == 0 {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    fn dealloc(&self, ppn: PhysPageNum) {
        assert!(
            (self.start..self.start + self.pages.len()).contains(&ppn.0),
            "Frame ppn={:#x} is outside the managed range!",
            ppn.0
        );
        let page = &self.pages[ppn.0 - self.start];
        assert!(
            page.flags.load(Ordering::Relaxed) == ALLOCATED && page.order.load(Ordering::Relaxed) == 0,
            "PFN {:#x} is not an order-zero frame",
            ppn.0
        );
        self.release_refs(ppn.0, 1);
        MAGAZINES.with_current(|local| {
            if local.is_full() {
                let mut buddy = self.buddy.lock();
                for _ in 0..MAGAZINE_BATCH {
                    let Some(spare) = local.pop() else { break };
                    buddy.free_pages(spare.0, 0);
                }
            }
            // Refills, spills and steals move already free frames. Only a frame
            // returned by a caller changes the total used by the watermarks.
            FREE_FRAMES.fetch_add(1, Ordering::Release);
            local.push(ppn);
        });
    }

    fn alloc_exact(&self, count: usize, reserve: usize) -> Option<PhysPageNum> {
        let mut buddy = self.buddy.lock();
        let pfn = buddy.alloc_pages_exact(count).or_else(|| {
            drain_magazines(&mut buddy);
            buddy.alloc_pages_exact(count)
        })?;
        if !self.try_claim(pfn, count, reserve) {
            buddy.free_pages_exact(pfn, count);
            return None;
        }
        Some(PhysPageNum(pfn))
    }

    fn dealloc_exact(&self, ppn: PhysPageNum, count: usize) {
        let mut buddy = self.buddy.lock();
        self.release_refs(ppn.0, count);
        buddy.free_pages_exact(ppn.0, count);
        FREE_FRAMES.fetch_add(count, Ordering::Release);
    }
}

static MAGAZINES: PerCpu<FrameMagazine> = hx_sync::per_cpu_const!(FrameMagazine::new());

fn drain_magazines(buddy: &mut Buddy<'_>) {
    // Cached pages can prevent coalescing. Take published slots without
    // changing the owner's stack index or the free-frame count.
    for cpu in 0..hx_sync::MAX_CPUS {
        for slot in &MAGAZINES.get(cpu).frames {
            if slot.load(Ordering::Relaxed) != 0 {
                if let Some(page) = FrameMagazine::take(slot) {
                    buddy.free_pages(page.0, 0);
                }
            }
        }
    }
}

lazy_static! {
    static ref FRAME_ALLOCATOR: FrameAllocator = {
        extern "C" {
            fn ekernel();
        }
        // The early boot pool occupies the physical range up to heap_end.
        let heap_end = super::heap_allocator::heap_end();
        let ekernel_pa = crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).0;
        let start = PhysAddr::from(heap_end.max(ekernel_pa)).ceil();
        let end = PhysAddr::from(ram_end()).floor();
        FrameAllocator::new(start, end)
    };

    static ref RECLAIMING: PerCpu<AtomicBool> = PerCpu::new_default();
}

fn try_direct_reclaim(target: usize) -> usize {
    let guard = RECLAIMING.current();
    if guard.swap(true, Ordering::Acquire) {
        return 0;
    }
    let slabs = super::heap_allocator::reclaim_empty_slabs(target);
    let reclaimed = slabs + crate::fs::page_cache::reclaim_batch(target - slabs);
    if free_frame_count() <= watermarks().min {
        drain_magazines(&mut FRAME_ALLOCATOR.buddy.lock());
    }
    guard.store(false, Ordering::Release);
    reclaimed
}

pub fn init_frame_allocator() {
    let start = FRAME_ALLOCATOR.start;
    let count = FRAME_ALLOCATOR.pages.len();
    let end = start + count;
    TOTAL_FRAMES.store(count, Ordering::Relaxed);
    FREE_FRAMES.store(count, Ordering::Relaxed);
    super::heap_allocator::enable_slub();
    println!(
        "[mm] frame allocator: {:#x}..{:#x} = {} pages",
        usize::from(PhysAddr::from(PhysPageNum(start))),
        usize::from(PhysAddr::from(PhysPageNum(end))),
        count
    );
}

pub(super) fn alloc_slab_page() -> Option<PhysPageNum> {
    FRAME_ALLOCATOR.alloc(free_frame_count() >= watermarks().low, 0)
}

pub(super) fn free_slab_page(ppn: PhysPageNum) {
    let mut buddy = FRAME_ALLOCATOR.buddy.lock();
    FRAME_ALLOCATOR.release_refs(ppn.0, 1);
    buddy.free_pages(ppn.0, 0);
    FREE_FRAMES.fetch_add(1, Ordering::Release);
}

pub(super) fn alloc_heap_pages(count: usize) -> Option<PhysPageNum> {
    if count == 0 || count > 1 << MAX_ORDER {
        return None;
    }
    // The global allocator can run under filesystem locks. Its fallback only
    // reclaims empty slabs, since PageCache reclaim can itself allocate.
    FRAME_ALLOCATOR.alloc_exact(count, 0).or_else(|| {
        super::heap_allocator::reclaim_empty_slabs(count);
        FRAME_ALLOCATOR.alloc_exact(count, 0)
    })
}

pub(super) fn free_heap_pages(ppn: PhysPageNum, count: usize) {
    // The exact allocation's descriptor checks this count before coalescing.
    FRAME_ALLOCATOR.dealloc_exact(ppn, count);
}

pub fn frame_alloc() -> Option<FrameTracker> {
    alloc_frame_ppn().map(FrameTracker::new)
}

/// The caller must initialize the entire frame before exposing it to userspace.
pub(super) fn frame_alloc_uninit() -> Option<FrameTracker> {
    alloc_frame_ppn().map(FrameTracker::new_uninit)
}

/// A zeroed, physically contiguous allocation. Dropping it returns the pages.
pub struct FrameRange {
    first: PhysPageNum,
    count: usize,
}

#[allow(dead_code)] // Consumed by callers of the contiguous allocation API.
impl FrameRange {
    pub fn first_ppn(&self) -> PhysPageNum {
        self.first
    }

    pub fn page_count(&self) -> usize {
        self.count
    }
}

impl Drop for FrameRange {
    fn drop(&mut self) {
        if self.count == 1 {
            frame_dealloc(self.first);
        } else {
            FRAME_ALLOCATOR.dealloc_exact(self.first, self.count);
        }
    }
}

/// Allocate `2^order` pages with physical alignment to the same order.
#[allow(dead_code)]
pub fn alloc_pages(order: usize) -> Option<FrameRange> {
    if order > MAX_ORDER {
        return None;
    }
    alloc_pages_exact(1 << order)
}

/// Allocate exactly `count` contiguous pages from a rounded-up buddy block.
#[allow(dead_code)]
pub fn alloc_pages_exact(count: usize) -> Option<FrameRange> {
    if count == 0 || count > 1 << MAX_ORDER {
        return None;
    }
    let first = if count == 1 {
        alloc_frame_ppn()?
    } else {
        let wmark = watermarks();
        if free_frame_count() < wmark.low {
            let _ = try_direct_reclaim(count);
        }
        FRAME_ALLOCATOR.alloc_exact(count, wmark.min).or_else(|| {
            let _ = try_direct_reclaim(count);
            FRAME_ALLOCATOR.alloc_exact(count, wmark.min)
        })?
    };
    unsafe { core::ptr::write_bytes(first.bytes_ptr(), 0, count * PAGE_SIZE) };
    Some(FrameRange { first, count })
}

fn alloc_frame_ppn() -> Option<PhysPageNum> {
    let wmark = watermarks();
    let below_low = free_frame_count() < wmark.low;
    if below_low {
        let _ = try_direct_reclaim(8);
    }
    let mut ppn = FRAME_ALLOCATOR.alloc(!below_low, wmark.min);
    if ppn.is_none() {
        let _ = try_direct_reclaim(16);
        ppn = FRAME_ALLOCATOR.alloc(false, wmark.min);
    }
    if ppn.is_none() {
        println!("[mm] frame allocation denied free={} reserve={}", free_frame_count(), wmark.min);
    }
    ppn.map(|ppn| {
        #[cfg(feature = "elf_startup_stats")]
        {
            crate::exec_stats::on_frame_alloc();
            crate::fork_stats::on_frame_alloc();
        }
        ppn
    })
}

pub(crate) fn frame_alloc_charged(used: &'static AtomicUsize, limit: usize) -> Option<FrameTracker> {
    used.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
        (count < limit).then(|| count + 1)
    }).ok()?;
    match frame_alloc() {
        Some(mut frame) => {
            frame.charge = Some(used);
            Some(frame)
        }
        None => {
            used.fetch_sub(1, Ordering::Relaxed);
            None
        }
    }
}

pub fn frame_dealloc(ppn: PhysPageNum) {
    FRAME_ALLOCATOR.dealloc(ppn);
    #[cfg(feature = "elf_startup_stats")]
    crate::fork_stats::on_frame_free();
}

pub(crate) fn free_frame_count() -> usize {
    FREE_FRAMES.load(Ordering::Relaxed)
}
