//! Unified VirtIO block device driver (`virtio-drivers 0.7.0`) for RV64 MMIO and LA64 PCI.
//!
//! Supports native multi-sector (including 4 KiB page-sized) DMA transfers and explicit
//! `VIRTIO_BLK_F_FLUSH` barriers through [`hx_driver_core::BlockDevice`].

use super::{validate_block_range, BlockDevice, SECTOR_SIZE};
use crate::drivers::virtio_hal::VirtioHal;
use hx_abi::{Errno, SysResult};
use hx_sync::SleepMutex;
use virtio_drivers::{
    device::blk::VirtIOBlk,
    transport::Transport,
    Error,
};

#[cfg(target_arch = "riscv64")]
use virtio_drivers::transport::mmio::MmioTransport as BlockTransport;
#[cfg(target_arch = "loongarch64")]
use virtio_drivers::transport::pci::PciTransport as BlockTransport;

const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

/// Level 5 sleeping-mutex protected primary VirtIO block device supporting native multi-sector I/O.
///
/// `read_blocks`/`write_blocks` busy-wait inside virtio-drivers, so holding an
/// IRQ-disabling spinlock across the wait would block timer/scheduler progress on this
/// CPU. A sleepable mutex lets other tasks run (and lets waiters park) during the I/O.
///
/// `VirtioHal::share` copies arbitrary buffers into physically contiguous heap DMA bounce buffers,
/// so `read_blocks` / `write_blocks` forward 4 KiB and larger multi-sector transfers directly.
pub struct VirtIOBlock {
    inner: SleepMutex<VirtIOBlk<VirtioHal, BlockTransport>>,
    capacity: u64,
    readonly: bool,
    supports_flush: bool,
}

// The transport refers to global MMIO/PCI and the driver owns its DMA rings;
// all access is serialized through a Level 5 `SleepMutex` so I/O waiters do not spin with IRQs disabled.
unsafe impl Send for VirtIOBlock {}
unsafe impl Sync for VirtIOBlock {}

impl VirtIOBlock {
    pub fn new() -> Self {
        let mut transport = probe_primary_transport();
        let supports_flush = transport.read_device_features() & VIRTIO_BLK_F_FLUSH != 0;
        let blk = VirtIOBlk::new(transport).expect("virtio primary block initialization failed");
        let capacity = blk.capacity();
        let readonly = blk.readonly();
        Self {
            inner: SleepMutex::new(blk),
            capacity,
            readonly,
            supports_flush,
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
            .map_err(block_errno)
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
        if self.readonly {
            return Err(Errno::EROFS);
        }
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        self.inner
            .lock()
            .write_blocks(start_block as usize, buf)
            .map_err(block_errno)
    }

    fn flush(&self) -> SysResult<()> {
        if !self.supports_flush {
            return Ok(());
        }
        self.inner.lock().flush().map_err(block_errno)
    }
}

fn block_errno(error: Error) -> Errno {
    log::warn!("VirtIO primary block request failed: {:?}", error);
    match error {
        Error::Unsupported => Errno::EOPNOTSUPP,
        _ => Errno::EIO,
    }
}

#[cfg(target_arch = "riscv64")]
fn probe_primary_transport() -> BlockTransport {
    use crate::board::VIRTIO_MMIO_BASE;
    use core::ptr::NonNull;
    use virtio_drivers::transport::mmio::VirtIOHeader;

    let header = NonNull::new(VIRTIO_MMIO_BASE as *mut VirtIOHeader)
        .expect("VIRTIO_MMIO_BASE must be non-null");
    unsafe { BlockTransport::new(header) }.expect("virtio MMIO primary block device not found")
}

#[cfg(target_arch = "loongarch64")]
fn probe_primary_transport() -> BlockTransport {
    use virtio_drivers::transport::DeviceType;

    crate::drivers::pci::probe_virtio(DeviceType::Block)
        .expect("virtio PCI primary block device not found")
}
