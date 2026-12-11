#[path = "slub.rs"]
mod slub;

use super::{frame_allocator, PhysPageNumExt};
use crate::config::PAGE_SIZE;
use crate::sync::IrqSpinLock;
use buddy_system_allocator::Heap;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{null_mut, NonNull};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use slub::{Allocation, Slub};

const BOOT_HEAP_SIZE: usize = 4 * 1024 * 1024;
static BOOT_HEAP: IrqSpinLock<Heap> = IrqSpinLock::new_leveled(Heap::empty(), 7, "Boot heap");
static BOOT_START: AtomicUsize = AtomicUsize::new(0);
static HEAP_END: AtomicUsize = AtomicUsize::new(0);
static SLUB_READY: AtomicBool = AtomicBool::new(false);
static SLUB: IrqSpinLock<Slub> = IrqSpinLock::new_leveled(Slub::new(), 7, "SLUB");

struct KernelHeap;

#[global_allocator]
static HEAP_ALLOCATOR: KernelHeap = KernelHeap;

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !SLUB_READY.load(Ordering::Acquire) {
            return BOOT_HEAP.lock().alloc(layout).map_or(null_mut(), NonNull::as_ptr);
        }
        match Allocation::for_layout(layout) {
            Allocation::Slab(class) => {
                if let Some(slot) = SLUB.lock().alloc(class) {
                    return slot.as_ptr();
                }
                let Some(page) = frame_allocator::alloc_slab_page().or_else(|| {
                    reclaim_empty_slabs(1);
                    frame_allocator::alloc_slab_page()
                }) else {
                    return null_mut();
                };
                let base = NonNull::new_unchecked(page.bytes_ptr());
                SLUB.lock().grow(class, base).as_ptr()
            }
            Allocation::Pages(count) => {
                frame_allocator::alloc_heap_pages(count).map_or(null_mut(), |page| page.bytes_ptr())
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let pa = crate::arch::kernel_virt_to_phys(ptr as usize);
        if (BOOT_START.load(Ordering::Relaxed)..heap_end()).contains(&pa.0) {
            BOOT_HEAP.lock().dealloc(NonNull::new_unchecked(ptr), layout);
            return;
        }
        match Allocation::for_layout(layout) {
            Allocation::Slab(class) => {
                let empty = SLUB.lock().dealloc(class, NonNull::new_unchecked(ptr));
                if let Some(page) = empty {
                    free_slab(page);
                }
            }
            Allocation::Pages(count) => frame_allocator::free_heap_pages(pa.floor(), count),
        }
    }
}

fn free_slab(page: NonNull<u8>) {
    let ppn = crate::arch::kernel_virt_to_phys(page.as_ptr() as usize).floor();
    frame_allocator::free_slab_page(ppn);
}

pub(super) fn reclaim_empty_slabs(target: usize) -> usize {
    for reclaimed in 0..target {
        let empty = SLUB.lock().reclaim_empty();
        let Some(page) = empty else { return reclaimed };
        free_slab(page);
    }
    target
}

pub(super) fn enable_slub() {
    SLUB_READY.store(true, Ordering::Release);
}

#[alloc_error_handler]
pub fn handle_alloc_error(layout: core::alloc::Layout) -> ! {
    panic!("Heap allocation error, layout = {:?}", layout);
}

/// The page allocator starts after the early boot pool.
pub(super) fn heap_end() -> usize {
    HEAP_END.load(Ordering::Relaxed)
}

pub(super) fn init_heap() {
    extern "C" {
        fn ekernel();
    }
    let start = crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).ceil().0 * PAGE_SIZE;
    let available = frame_allocator::ram_end().saturating_sub(start);
    let size = BOOT_HEAP_SIZE.min(available) & !(PAGE_SIZE - 1);
    assert!(size > 0, "no memory for boot heap");
    unsafe {
        BOOT_HEAP.lock().init(crate::arch::phys_to_virt(start), size);
    }
    BOOT_START.store(start, Ordering::Relaxed);
    HEAP_END.store(start + size, Ordering::Relaxed);
    println!("[mm] boot heap: {:#x}..{:#x} ({} MiB)", start, start + size, size >> 20);
}
