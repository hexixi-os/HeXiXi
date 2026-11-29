use super::{validate_block_range, BlockDevice, SECTOR_SIZE};
use crate::board::VIRTIO_MMIO_BASE;
use crate::config::PAGE_SIZE;
use crate::mm::{
    frame_alloc, frame_dealloc, kernel_token, FrameTracker, PageTable, PhysAddr, PhysPageNum,
    StepByOne, VirtAddr,
};
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};
use hx_sync::IrqSpinLock;
use lazy_static::*;
use virtio_drivers::{Hal, VirtIOBlk, VirtIOHeader};

/// Level 5 IrqSpinLock-protected RV64 VirtIO-MMIO block device implementing [`BlockDevice`].
pub struct VirtIOBlock {
    inner: IrqSpinLock<VirtIOBlk<'static, VirtioHal>>,
    capacity: u64,
}

// `VirtIOBlk` owns its MMIO header pointer and DMA virtqueue; all access is serialized by `IrqSpinLock`.
unsafe impl Send for VirtIOBlock {}
unsafe impl Sync for VirtIOBlock {}

lazy_static! {
    static ref QUEUE_FRAMES: IrqSpinLock<Vec<FrameTracker>> = IrqSpinLock::new(Vec::new());
}

#[repr(align(512))]
struct AlignedSector([u8; SECTOR_SIZE]);

#[inline]
fn within_single_page(ptr: usize, len: usize) -> bool {
    len != 0 && (ptr / PAGE_SIZE) == ((ptr + len - 1) / PAGE_SIZE)
}

impl BlockDevice for VirtIOBlock {
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }

    fn num_blocks(&self) -> u64 {
        self.capacity
    }

    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()> {
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        let mut blk = self.inner.lock();
        let mut bounce = AlignedSector([0u8; SECTOR_SIZE]);
        for (i, chunk) in buf.chunks_exact_mut(SECTOR_SIZE).enumerate() {
            let block_id = (start_block + i as u64) as usize;
            if within_single_page(chunk.as_ptr() as usize, SECTOR_SIZE) {
                blk.read_block(block_id, chunk).map_err(|_| Errno::EIO)?;
            } else {
                blk.read_block(block_id, &mut bounce.0)
                    .map_err(|_| Errno::EIO)?;
                chunk.copy_from_slice(&bounce.0);
            }
        }
        Ok(())
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        let mut blk = self.inner.lock();
        let mut bounce = AlignedSector([0u8; SECTOR_SIZE]);
        for (i, chunk) in buf.chunks_exact(SECTOR_SIZE).enumerate() {
            let block_id = (start_block + i as u64) as usize;
            if within_single_page(chunk.as_ptr() as usize, SECTOR_SIZE) {
                blk.write_block(block_id, chunk).map_err(|_| Errno::EIO)?;
            } else {
                bounce.0.copy_from_slice(chunk);
                blk.write_block(block_id, &bounce.0)
                    .map_err(|_| Errno::EIO)?;
            }
        }
        Ok(())
    }
}

impl VirtIOBlock {
    pub fn new() -> Self {
        unsafe {
            let header = &mut *(VIRTIO_MMIO_BASE as *mut VirtIOHeader);
            let capacity = (header.config_space() as *const u64).read_volatile();
            let blk = VirtIOBlk::<VirtioHal>::new(header).unwrap();
            Self {
                inner: IrqSpinLock::new(blk),
                capacity,
            }
        }
    }
}

pub struct VirtioHal;

impl Hal for VirtioHal {
    fn dma_alloc(pages: usize) -> usize {
        let mut ppn_base = PhysPageNum(0);
        for i in 0..pages {
            let frame = frame_alloc().unwrap();
            if i == 0 {
                ppn_base = frame.ppn;
            }
            assert_eq!(frame.ppn.0, ppn_base.0 + i);
            QUEUE_FRAMES.lock().push(frame);
        }
        let pa: PhysAddr = ppn_base.into();
        pa.0
    }

    fn dma_dealloc(pa: usize, pages: usize) -> i32 {
        let pa = PhysAddr::from(pa);
        let mut ppn_base: PhysPageNum = pa.into();
        for _ in 0..pages {
            frame_dealloc(ppn_base);
            ppn_base.step();
        }
        0
    }

    fn phys_to_virt(addr: usize) -> usize {
        addr
    }

    fn virt_to_phys(vaddr: usize) -> usize {
        PageTable::from_token(kernel_token())
            .translate_va(VirtAddr::from(vaddr))
            .unwrap()
            .0
    }
}
