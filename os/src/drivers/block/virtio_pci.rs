use super::{validate_block_range, BlockDevice, SECTOR_SIZE};
use crate::drivers::{pci::probe_virtio, virtio_hal::VirtioHal};
use hx_abi::{Errno, SysResult};
use hx_sync::IrqSpinLock;
use virtio_pci::{
    device::blk::VirtIOBlk,
    transport::{pci::PciTransport, DeviceType},
};

/// Level 5 IrqSpinLock-protected LA64 VirtIO-PCI block device supporting native multi-sector I/O.
///
/// `VirtioHal::share` copies arbitrary buffers into physically contiguous heap DMA bounce buffers,
/// so `read_blocks` / `write_blocks` forward multi-sector transfers directly without stack bloat.
pub struct VirtIOBlock {
    inner: IrqSpinLock<VirtIOBlk<VirtioHal, PciTransport>>,
    capacity: u64,
    readonly: bool,
}

// The transport and queue pointers refer to global MMIO or owned DMA memory,
// serialized via `IrqSpinLock`.
unsafe impl Send for VirtIOBlock {}
unsafe impl Sync for VirtIOBlock {}

impl VirtIOBlock {
    pub fn new() -> Self {
        let transport = probe_virtio(DeviceType::Block).expect("virtio PCI block device not found");
        let blk = VirtIOBlk::new(transport).expect("virtio block initialization failed");
        let capacity = blk.capacity();
        let readonly = blk.readonly();
        Self {
            inner: IrqSpinLock::new(blk),
            capacity,
            readonly,
        }
    }
}

impl BlockDevice for VirtIOBlock {
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }

    fn num_blocks(&self) -> u64 {
        self.capacity
    }

    fn is_read_only(&self) -> bool {
        self.readonly
    }

    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()> {
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        self.inner
            .lock()
            .read_blocks(start_block as usize, buf)
            .map_err(|_| Errno::EIO)
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
        if self.readonly {
            return Err(Errno::EROFS);
        }
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        self.inner
            .lock()
            .write_blocks(start_block as usize, buf)
            .map_err(|_| Errno::EIO)
    }

    fn flush(&self) -> SysResult<()> {
        self.inner.lock().flush().map_err(|_| Errno::EIO)
    }
}
