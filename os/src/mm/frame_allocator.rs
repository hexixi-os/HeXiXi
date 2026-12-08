use super::{PhysAddr, PhysPageNum, PhysPageNumExt};
use crate::config::MEMORY_END;
use crate::sync::{IrqSpinLock, PerCpu};
use alloc::{vec, vec::Vec};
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
        // page cleaning
        let bytes_array = ppn.get_bytes_array();
        for i in bytes_array {
            *i = 0;
        }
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

const BITS_PER_WORD: usize = usize::BITS as usize;

#[derive(Default)]
struct BitmapFrameAllocator {
    start: usize,
    end: usize,
    allocated: Vec<usize>,
    free: Vec<PhysPageNum>,
}

impl BitmapFrameAllocator {
    fn init(&mut self, start: PhysPageNum, end: PhysPageNum) {
        self.start = start.0;
        self.end = end.0;
        let count = self.end - self.start;
        self.allocated = vec![0; (count + BITS_PER_WORD - 1) / BITS_PER_WORD];
        // Start with space for all frames so deallocation never grows the stack.
        self.free = (self.start..self.end).rev().map(PhysPageNum).collect();
        TOTAL_FRAMES.store(count, Ordering::Relaxed);
        FREE_FRAMES.store(count, Ordering::Relaxed);
        println!("last {} Physical Frames.", count);
    }

    fn allocation_bit(&mut self, ppn: PhysPageNum) -> (&mut usize, usize) {
        let offset = ppn.0 - self.start;
        let mask = 1 << (offset % BITS_PER_WORD);
        (&mut self.allocated[offset / BITS_PER_WORD], mask)
    }

    fn alloc(&mut self) -> Option<PhysPageNum> {
        let ppn = self.free.pop()?;
        let (word, mask) = self.allocation_bit(ppn);
        *word |= mask;
        FREE_FRAMES.fetch_sub(1, Ordering::Relaxed);
        Some(ppn)
    }

    fn dealloc(&mut self, ppn: PhysPageNum) {
        assert!(
            (self.start..self.end).contains(&ppn.0),
            "Frame ppn={:#x} is outside the managed range!",
            ppn.0
        );
        let (word, mask) = self.allocation_bit(ppn);
        assert_ne!(
            *word & mask,
            0,
            "Frame ppn={:#x} has not been allocated!",
            ppn.0
        );
        *word &= !mask;
        self.free.push(ppn);
        FREE_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

lazy_static! {
    static ref FRAME_ALLOCATOR: IrqSpinLock<BitmapFrameAllocator> =
        IrqSpinLock::new(BitmapFrameAllocator::default());
    static ref RECLAIMING: PerCpu<AtomicBool> = PerCpu::new_default();
}

fn try_direct_reclaim(target: usize) -> usize {
    let guard = RECLAIMING.current();
    if guard.swap(true, Ordering::Acquire) {
        return 0;
    }
    let reclaimed = crate::fs::page_cache::reclaim_batch(target);
    guard.store(false, Ordering::Release);
    reclaimed
}

pub fn init_frame_allocator() {
    extern "C" {
        fn ekernel();
    }
    // 内核堆是动态划出来的（在 ekernel 之后），帧分配器必须从堆末尾开始，
    // 否则会把内核堆的物理页当空闲帧发出去。
    let heap_end = super::heap_allocator::heap_end();
    let ekernel_pa = crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).0;
    let start = PhysAddr::from(heap_end.max(ekernel_pa)).ceil();
    let end = PhysAddr::from(ram_end()).floor();
    FRAME_ALLOCATOR.lock().init(start, end);
    println!(
        "[mm] frame allocator: {:#x}..{:#x} = {} pages",
        usize::from(PhysAddr::from(start)),
        usize::from(PhysAddr::from(end)),
        end.0 - start.0
    );
}

pub fn frame_alloc() -> Option<FrameTracker> {
    let wmark = watermarks();
    if wmark.low > 0 && FREE_FRAMES.load(Ordering::Relaxed) < wmark.low {
        let _ = try_direct_reclaim(8);
    }
    let mut ppn = FRAME_ALLOCATOR.lock().alloc();
    if ppn.is_none() && try_direct_reclaim(16) > 0 {
        ppn = FRAME_ALLOCATOR.lock().alloc();
    }
    if ppn.is_none() {
        println!("[mm] OUT OF FRAMES");
    }
    ppn.map(|ppn| {
        #[cfg(feature = "elf_startup_stats")]
        {
            crate::exec_stats::on_frame_alloc();
            crate::fork_stats::on_frame_alloc();
        }
        FrameTracker::new(ppn)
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
    FRAME_ALLOCATOR.lock().dealloc(ppn);
    #[cfg(feature = "elf_startup_stats")]
    crate::fork_stats::on_frame_free();
}

pub(crate) fn free_frame_count() -> usize {
    FREE_FRAMES.load(Ordering::Relaxed)
}
