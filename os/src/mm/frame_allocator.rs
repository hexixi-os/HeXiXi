use super::{PhysAddr, PhysPageNum, PhysPageNumExt};
use crate::config::MEMORY_END;
use crate::sync::{IrqSpinLock, PerCpu};
use alloc::vec::Vec;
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

struct BitmapFrameAllocator {
    start: usize,
    end: usize,
    allocated: Vec<AtomicUsize>,
    free: IrqSpinLock<Vec<PhysPageNum>>,
}

impl BitmapFrameAllocator {
    fn new(start: PhysPageNum, end: PhysPageNum) -> Self {
        let words = (end.0 - start.0 + BITS_PER_WORD - 1) / BITS_PER_WORD;
        Self {
            start: start.0,
            end: end.0,
            allocated: (0..words).map(|_| AtomicUsize::new(0)).collect(),
            // Reserve all entries up front so magazine spills never allocate memory.
            free: IrqSpinLock::new_leveled((start.0..end.0).rev().map(PhysPageNum).collect(), 7, "FrameAllocator free list"),
        }
    }

    fn allocation_bit(&self, ppn: PhysPageNum) -> (&AtomicUsize, usize) {
        let offset = ppn.0 - self.start;
        let mask = 1 << (offset % BITS_PER_WORD);
        (&self.allocated[offset / BITS_PER_WORD], mask)
    }

    fn alloc(&self, refill: bool) -> Option<PhysPageNum> {
        MAGAZINES.with_current(|local| {
            let ppn = local.pop().or_else(|| self.refill(local, refill))?;
            let (word, mask) = self.allocation_bit(ppn);
            let previous = word.fetch_or(mask, Ordering::Relaxed);
            assert_eq!(previous & mask, 0, "Frame ppn={:#x} is already allocated!", ppn.0);
            FREE_FRAMES.fetch_sub(1, Ordering::Release);
            Some(ppn)
        })
    }

    fn refill(&self, local: &FrameMagazine, refill: bool) -> Option<PhysPageNum> {
        {
            let mut free = self.free.lock();
            if let Some(ppn) = free.pop() {
                if refill {
                    for _ in 1..MAGAZINE_BATCH {
                        let Some(spare) = free.pop() else { break };
                        local.push(spare);
                    }
                }
                return Some(ppn);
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
            if let Some(ppn) = self.free.lock().pop() {
                return Some(ppn);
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
            (self.start..self.end).contains(&ppn.0),
            "Frame ppn={:#x} is outside the managed range!",
            ppn.0
        );
        let (word, mask) = self.allocation_bit(ppn);
        let previous = word.fetch_and(!mask, Ordering::Relaxed);
        assert_ne!(previous & mask, 0, "Frame ppn={:#x} has not been allocated!", ppn.0);
        MAGAZINES.with_current(|local| {
            if local.is_full() {
                let mut free = self.free.lock();
                for _ in 0..MAGAZINE_BATCH {
                    let Some(spare) = local.pop() else { break };
                    free.push(spare);
                }
            }
            // Refills, spills and steals move already free frames. Only a frame
            // returned by a caller changes the total used by the watermarks.
            FREE_FRAMES.fetch_add(1, Ordering::Release);
            local.push(ppn);
        });
    }
}

static MAGAZINES: PerCpu<FrameMagazine> = hx_sync::per_cpu_const!(FrameMagazine::new());

lazy_static! {
    static ref FRAME_ALLOCATOR: BitmapFrameAllocator = {
        extern "C" {
            fn ekernel();
        }
        // The heap occupies the physical range between ekernel and heap_end.
        let heap_end = super::heap_allocator::heap_end();
        let ekernel_pa = crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).0;
        let start = PhysAddr::from(heap_end.max(ekernel_pa)).ceil();
        let end = PhysAddr::from(ram_end()).floor();
        BitmapFrameAllocator::new(start, end)
    };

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
    let start = FRAME_ALLOCATOR.start;
    let end = FRAME_ALLOCATOR.end;
    let count = end - start;
    TOTAL_FRAMES.store(count, Ordering::Relaxed);
    FREE_FRAMES.store(count, Ordering::Relaxed);
    println!(
        "[mm] frame allocator: {:#x}..{:#x} = {} pages",
        usize::from(PhysAddr::from(PhysPageNum(start))),
        usize::from(PhysAddr::from(PhysPageNum(end))),
        count
    );
}

pub fn frame_alloc() -> Option<FrameTracker> {
    let wmark = watermarks();
    let below_low = free_frame_count() < wmark.low;
    if below_low {
        let _ = try_direct_reclaim(8);
    }
    let mut ppn = FRAME_ALLOCATOR.alloc(!below_low);
    if ppn.is_none() {
        let _ = try_direct_reclaim(16);
        ppn = FRAME_ALLOCATOR.alloc(false);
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
    FRAME_ALLOCATOR.dealloc(ppn);
    #[cfg(feature = "elf_startup_stats")]
    crate::fork_stats::on_frame_free();
}

pub(crate) fn free_frame_count() -> usize {
    FREE_FRAMES.load(Ordering::Relaxed)
}
