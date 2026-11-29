use super::{validate_block_range, BlockDevice, SECTOR_SIZE};
use crate::drivers::virtio_hal::VirtioHal;
use alloc::sync::Arc;
use hx_abi::{Errno, SysResult};
use hx_sync::IrqSpinLock;
use lazy_static::lazy_static;
use virtio_pci::{
    device::blk::VirtIOBlk,
    transport::{DeviceType, Transport},
    Error,
};

#[cfg(target_arch = "riscv64")]
use virtio_pci::transport::mmio::MmioTransport as BlockTransport;
#[cfg(target_arch = "loongarch64")]
use virtio_pci::transport::pci::PciTransport as BlockTransport;

const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

pub struct SecondaryDisk {
    block: IrqSpinLock<VirtIOBlk<VirtioHal, BlockTransport>>,
    capacity: u64,
    readonly: bool,
    supports_flush: bool,
}

// The transport refers to global MMIO/PCI and the driver owns its DMA memory.
// All access is serialized through a Level 5 `IrqSpinLock`.
unsafe impl Send for SecondaryDisk {}
unsafe impl Sync for SecondaryDisk {}

lazy_static! {
    static ref SECONDARY_DISK: Option<Arc<SecondaryDisk>> = SecondaryDisk::probe().map(Arc::new);
}

pub fn secondary_disk() -> Option<Arc<SecondaryDisk>> {
    SECONDARY_DISK.as_ref().map(Arc::clone)
}

impl SecondaryDisk {
    fn probe() -> Option<Self> {
        let mut transport = probe_transport()?;
        // The library would report success for an unnegotiated FLUSH.
        let supports_flush = transport.read_device_features() & VIRTIO_BLK_F_FLUSH != 0;
        match VirtIOBlk::new(transport) {
            Ok(block) => {
                let capacity = block.capacity();
                let readonly = block.readonly();
                Some(Self {
                    block: IrqSpinLock::new(block),
                    capacity,
                    readonly,
                    supports_flush,
                })
            }
            Err(error) => {
                log::warn!("VirtIO secondary disk initialization failed: {:?}", error);
                None
            }
        }
    }

    /// Capacity measured in 512-byte sectors.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub fn readonly(&self) -> bool {
        self.readonly
    }

    pub fn flush_disk(&self) -> Result<(), isize> {
        <Self as BlockDevice>::flush(self).map_err(Errno::as_neg_isize)
    }

    pub fn read_sector(&self, sector: usize, buf: &mut [u8]) -> Result<(), isize> {
        if buf.len() != SECTOR_SIZE {
            return Err(Errno::EINVAL.as_neg_isize());
        }
        self.read_blocks(sector as u64, buf)
            .map_err(Errno::as_neg_isize)
    }
}

impl BlockDevice for SecondaryDisk {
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
        self.block
            .lock()
            .read_blocks(start_block as usize, buf)
            .map_err(block_errno)
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        let mut block = self.block.lock();
        if self.readonly || block.readonly() {
            return Err(Errno::EROFS);
        }
        block
            .write_blocks(start_block as usize, buf)
            .map_err(block_errno)
    }

    fn flush(&self) -> SysResult<()> {
        if !self.supports_flush {
            return Err(Errno::EOPNOTSUPP);
        }
        self.block.lock().flush().map_err(block_errno)
    }
}

fn block_errno(error: Error) -> Errno {
    log::warn!("VirtIO secondary disk request failed: {:?}", error);
    match error {
        Error::Unsupported => Errno::EOPNOTSUPP,
        _ => Errno::EIO,
    }
}

#[cfg(target_arch = "riscv64")]
fn probe_transport() -> Option<BlockTransport> {
    use crate::board::{VIRTIO_MMIO_BASE, VIRTIO_MMIO_SLOTS, VIRTIO_MMIO_SLOT_SIZE};
    use core::ptr::NonNull;
    use virtio_pci::transport::mmio::VirtIOHeader;

    const DEVICE_ID_OFFSET: usize = 0x008;
    const STATUS_OFFSET: usize = 0x070;

    // Slot zero is reserved for the root disk. Dropping an MMIO transport
    // resets its device, so only construct one for an unclaimed block device.
    (1..VIRTIO_MMIO_SLOTS).find_map(|slot| {
        let address = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_SLOT_SIZE;
        let device_id = unsafe { ((address + DEVICE_ID_OFFSET) as *const u32).read_volatile() };
        if device_id != DeviceType::Block as u32 {
            return None;
        }
        let status = unsafe { ((address + STATUS_OFFSET) as *const u32).read_volatile() };
        if status != 0 {
            return None;
        }
        let header = NonNull::new(address as *mut VirtIOHeader)?;
        unsafe { BlockTransport::new(header) }.ok()
    })
}

#[cfg(target_arch = "loongarch64")]
fn probe_transport() -> Option<BlockTransport> {
    crate::drivers::pci::probe_virtio_nth(DeviceType::Block, 1)
}
