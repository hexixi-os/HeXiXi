mod secondary;
#[cfg(target_arch = "riscv64")]
mod virtio_blk;
#[cfg(target_arch = "loongarch64")]
mod virtio_pci;

pub use hx_driver_core::{validate_block_range, BlockDevice, SECTOR_SIZE};
pub use secondary::{secondary_disk, SecondaryDisk};
#[cfg(target_arch = "riscv64")]
pub use virtio_blk::VirtIOBlock;
#[cfg(target_arch = "loongarch64")]
pub use virtio_pci::VirtIOBlock;

use crate::board::BlockDeviceImpl;
use alloc::sync::Arc;
use lazy_static::*;

lazy_static! {
    pub static ref BLOCK_DEVICE: Arc<dyn BlockDevice> = Arc::new(BlockDeviceImpl::new());
}

/// Thin compatibility adapter exposing an [`hx_driver_core::BlockDevice`] to the legacy
/// `easy-fs` crate without coupling the rest of the kernel to `easy_fs::BlockDevice`.
pub struct EasyFsBlockAdapter(Arc<dyn BlockDevice>);

impl EasyFsBlockAdapter {
    pub fn new(device: Arc<dyn BlockDevice>) -> Arc<Self> {
        Arc::new(Self(device))
    }
}

impl easy_fs::BlockDevice for EasyFsBlockAdapter {
    fn read_block(&self, block_id: usize, buf: &mut [u8]) {
        self.0
            .read_blocks(block_id as u64, buf)
            .expect("easy-fs block device read failed");
    }

    fn write_block(&self, block_id: usize, buf: &[u8]) {
        self.0
            .write_blocks(block_id as u64, buf)
            .expect("easy-fs block device write failed");
    }
}
