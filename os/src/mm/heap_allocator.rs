#[cfg(not(feature = "lockdep"))]
use buddy_system_allocator::LockedHeap;
use core::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "lockdep")]
use buddy_system_allocator::Heap;
#[cfg(feature = "lockdep")]
use core::alloc::{GlobalAlloc, Layout};
#[cfg(feature = "lockdep")]
use core::ptr::{null_mut, NonNull};
#[cfg(feature = "lockdep")]
use crate::sync::IrqSpinLock;

#[cfg(not(feature = "lockdep"))]
#[global_allocator]
static HEAP_ALLOCATOR: LockedHeap = LockedHeap::empty();

#[cfg(feature = "lockdep")]
struct CheckedHeap(IrqSpinLock<Heap>);

#[cfg(feature = "lockdep")]
#[global_allocator]
static HEAP_ALLOCATOR: CheckedHeap =
    CheckedHeap(IrqSpinLock::new_leveled(Heap::empty(), 7, "Heap"));

#[cfg(feature = "lockdep")]
unsafe impl GlobalAlloc for CheckedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0.lock().alloc(layout).map_or(null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // GlobalAlloc requires a live pointer returned by this allocator.
        self.0.lock().dealloc(NonNull::new_unchecked(ptr), layout);
    }
}

#[alloc_error_handler]
pub fn handle_alloc_error(layout: core::alloc::Layout) -> ! {
    panic!("Heap allocation error, layout = {:?}", layout);
}

static HEAP_END: AtomicUsize = AtomicUsize::new(0);

/// 内核堆末尾（frame allocator 从这之后开始分配物理页）
pub fn heap_end() -> usize {
    HEAP_END.load(Ordering::Relaxed)
}

/// 从物理 RAM 动态划分内核堆（一半 RAM，夹在 [64MB, 512MB]），避免大文件/多文件场景堆爆。
pub fn init_heap() {
    extern "C" {
        fn ekernel();
    }
    let start = (crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).0 + 0xFFF) & !0xFFF;
    let ram_end = crate::mm::frame_allocator::ram_end();
    let avail = ram_end.saturating_sub(start);
    let size = ((avail / 2).clamp(0x400_0000, 0x2000_0000)) & !0xFFF;
    // 清零：物理内存可能残留旧数据，避免未初始化读
    unsafe {
        let address = crate::arch::phys_to_virt(start);
        core::ptr::write_bytes(address as *mut u8, 0, size);
        #[cfg(not(feature = "lockdep"))]
        HEAP_ALLOCATOR.lock().init(address, size);
        #[cfg(feature = "lockdep")]
        HEAP_ALLOCATOR.0.lock().init(address, size);
    }
    HEAP_END.store(start + size, Ordering::Relaxed);
    println!(
        "[mm] kernel heap: {:#x}..{:#x} ({} MB)",
        start,
        start + size,
        size >> 20
    );
}
