pub const VIRTIO_MMIO_BASE: usize = crate::arch::mmio_address(0x1000_1000);
pub const VIRTIO_MMIO_SLOT_SIZE: usize = 0x1000;
pub const VIRTIO_MMIO_SLOTS: usize = 8;

pub type BlockDeviceImpl = crate::drivers::block::VirtIOBlock;
