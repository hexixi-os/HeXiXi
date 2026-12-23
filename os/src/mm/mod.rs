mod address;
mod buddy;
mod elf;
mod frame_allocator;
mod heap_allocator;
mod memory_set;
mod page_table;
pub(crate) use page_table::translated_byte_prefix;
mod resident;
mod user_access;
mod vma;

use address::VPNRange;
pub use address::{
    PhysAddr, PhysAddrExt, PhysPageNum, PhysPageNumExt, StepByOne, VirtAddr, VirtPageNum,
};
pub(crate) use frame_allocator::{
    frame_alloc_charged, free_frame_count, total_frame_count, watermarks,
};
#[allow(unused_imports)]
pub use frame_allocator::{alloc_pages, alloc_pages_exact, frame_dealloc, FrameRange};
pub use frame_allocator::{frame_alloc, ram_end, set_ram_end, FrameTracker};
pub(crate) use memory_set::{fault_process_page, populate_advice, populate_current, populate_process_range, populate_ranges};
pub use memory_set::{handle_user_page_fault, kernel_token, remap_test, MemorySet, KERNEL_SPACE};
pub use hx_mm_types::MapPermission;
pub(crate) use vma::LockMode;
pub(crate) use resident::ResidentPage;
pub use vma::{PageFault, VmaBacking, USER_END};
use page_table::PTEFlags;
pub(crate) use page_table::{
    clear_child_tid, copyout_resident, futex_phys_addr, prepare_copyout, prepare_user_write,
    read_user, translated_c_bytes, try_read_user, try_write_user, write_user,
};
pub use page_table::{
    translated_byte_buffer, translated_path, PageTable, UserBuffer,
};
pub(crate) use user_access::{copy_live_bytes, zero_live_bytes, UserValue};

pub fn init() {
    heap_allocator::init_heap();
    frame_allocator::init_frame_allocator();
    KERNEL_SPACE.lock().activate();
    if cfg!(feature = "shared_zero_page") {
        resident::init_zero_page();
    }
}
