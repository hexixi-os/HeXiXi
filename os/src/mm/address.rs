use super::PageTableEntry;
use crate::config::PAGE_SIZE;

pub use hx_mm_types::{PhysAddr, PhysPageNum, StepByOne, VPNRange, VirtAddr, VirtPageNum};

/// Direct-map kernel memory accessors on [`PhysAddr`].
pub trait PhysAddrExt {
    fn kernel_address(self) -> usize;
    fn get_mut<T>(&self) -> &'static mut T;
}

impl PhysAddrExt for PhysAddr {
    #[inline]
    fn kernel_address(self) -> usize {
        crate::arch::phys_to_virt(self.0)
    }

    #[inline]
    fn get_mut<T>(&self) -> &'static mut T {
        assert_ne!(self.0, 0, "null physical address");
        unsafe { &mut *(self.kernel_address() as *mut T) }
    }
}

/// Direct-map kernel memory accessors on [`PhysPageNum`].
pub trait PhysPageNumExt {
    fn get_pte_array(&self) -> &'static mut [PageTableEntry];
    fn get_bytes_array(&self) -> &'static mut [u8];
    fn bytes_ptr(self) -> *mut u8;
    fn get_mut<T>(&self) -> &'static mut T;
}

impl PhysPageNumExt for PhysPageNum {
    #[inline]
    fn get_pte_array(&self) -> &'static mut [PageTableEntry] {
        let pa: PhysAddr = (*self).into();
        unsafe { core::slice::from_raw_parts_mut(pa.kernel_address() as *mut PageTableEntry, 512) }
    }

    #[inline]
    fn get_bytes_array(&self) -> &'static mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.bytes_ptr(), PAGE_SIZE) }
    }

    #[inline]
    fn bytes_ptr(self) -> *mut u8 {
        PhysAddr::from(self).kernel_address() as *mut u8
    }

    #[inline]
    fn get_mut<T>(&self) -> &'static mut T {
        let pa: PhysAddr = (*self).into();
        pa.get_mut()
    }
}
