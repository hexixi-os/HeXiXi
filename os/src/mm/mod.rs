mod address;
mod address_space;
pub(crate) use address_space::Mm;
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
pub use frame_allocator::frame_dealloc;
pub use frame_allocator::{frame_alloc, ram_end, set_ram_end, FrameTracker};
pub(crate) use memory_set::{fault_mm_page, populate_mm_range, UserContextLease};
pub use memory_set::{handle_user_page_fault, kernel_token, remap_test, MemorySet, KERNEL_SPACE};
pub use hx_mm_types::MapPermission;
pub use vma::{PageFault, VmaBacking, USER_END};
use page_table::PTEFlags;
pub(crate) use page_table::{
    copyout_resident, futex_phys_addr, prepare_copyout, prepare_tid_word, prepare_user_write, read_user, store_tid_word,
    translated_c_bytes, try_read_user,
    try_write_user, write_tid_word, write_user,
};
pub use page_table::{
    translated_byte_buffer, translated_path, PageTable, UserBuffer,
};
pub(crate) use user_access::{copy_live_bytes, zero_live_bytes, UserValue};

pub fn init() {
    heap_allocator::init_heap();
    frame_allocator::init_frame_allocator();
    KERNEL_SPACE.lock().activate();
}
