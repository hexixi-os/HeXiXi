use crate::arch::{kernel_virt_to_phys, mmio_phys_to_virt, phys_to_virt};
use crate::config::PAGE_SIZE;
use alloc::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use core::ptr::{copy_nonoverlapping, NonNull};
use virtio_drivers::{BufferDirection, Hal};

pub(super) struct VirtioHal;

fn dma_buffer(layout: Layout) -> NonNull<u8> {
    NonNull::new(unsafe { alloc_zeroed(layout) }).unwrap_or_else(|| handle_alloc_error(layout))
}

fn queue_layout(pages: usize) -> Layout {
    Layout::from_size_align(pages * PAGE_SIZE, PAGE_SIZE).unwrap()
}

/// Only RAM's linear mapping guarantees physical continuity across page boundaries.
/// Framed kernel stacks and other aliases must use a bounce buffer.
pub(super) fn direct_dma_address(buffer: NonNull<[u8]>) -> Option<usize> {
    let start = buffer.as_ptr() as *mut u8 as usize;
    let end = start.checked_add(buffer.len().checked_sub(1)?)?;
    let first_pa = kernel_virt_to_phys(start).0;
    let last_pa = first_pa.checked_add(buffer.len() - 1)?;
    (first_pa >= crate::arch::RAM_BASE
        && last_pa < crate::mm::ram_end()
        && phys_to_virt(first_pa) == start
        && phys_to_virt(last_pa) == end)
        .then_some(first_pa)
}

// The kernel heap is physically contiguous and directly mapped on both architectures.
unsafe impl Hal for VirtioHal {
    fn dma_alloc(pages: usize, _: BufferDirection) -> (usize, NonNull<u8>) {
        let buffer = dma_buffer(queue_layout(pages));
        (kernel_virt_to_phys(buffer.as_ptr() as usize).0, buffer)
    }

    unsafe fn dma_dealloc(_: usize, vaddr: NonNull<u8>, pages: usize) -> i32 {
        dealloc(vaddr.as_ptr(), queue_layout(pages));
        0
    }

    unsafe fn mmio_phys_to_virt(paddr: usize, size: usize) -> NonNull<u8> {
        NonNull::new(mmio_phys_to_virt(paddr, size) as *mut u8).unwrap()
    }

    unsafe fn share(buffer: NonNull<[u8]>, direction: BufferDirection) -> usize {
        if let Some(paddr) = direct_dma_address(buffer) {
            return paddr;
        }
        let layout = Layout::array::<u8>(buffer.len()).unwrap();
        let bounce = dma_buffer(layout);
        if direction != BufferDirection::DeviceToDriver {
            copy_nonoverlapping(buffer.as_ptr() as *const u8, bounce.as_ptr(), buffer.len());
        }
        kernel_virt_to_phys(bounce.as_ptr() as usize).0
    }

    unsafe fn unshare(paddr: usize, buffer: NonNull<[u8]>, direction: BufferDirection) {
        if direct_dma_address(buffer) == Some(paddr) {
            return;
        }
        let bounce = phys_to_virt(paddr) as *mut u8;
        if direction != BufferDirection::DriverToDevice {
            copy_nonoverlapping(bounce, buffer.as_ptr() as *mut u8, buffer.len());
        }
        dealloc(bounce, Layout::array::<u8>(buffer.len()).unwrap());
    }
}
