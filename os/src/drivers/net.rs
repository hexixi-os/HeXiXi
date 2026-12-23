mod queue;

use super::virtio_hal::VirtioHal;
use crate::config::PAGE_SIZE;
use alloc::sync::Arc;
use core::hint::spin_loop;
use core::mem::ManuallyDrop;
use hx_abi::{Errno, SysResult};
use hx_driver_core::NetDevice;
use hx_sync::IrqSpinLock;
use queue::{NetQueue, BUFFER_SIZE, QUEUE_SIZE};
use virtio_drivers::{
    transport::{DeviceStatus, DeviceType, Transport},
    Error,
};

#[cfg(target_arch = "riscv64")]
use virtio_drivers::transport::mmio::MmioTransport as NetTransport;
#[cfg(target_arch = "loongarch64")]
use virtio_drivers::transport::pci::PciTransport as NetTransport;

const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
const FEATURE_MAC: u64 = 1 << 5;
const FEATURE_VERSION_1: u64 = 1 << 32;
const LEGACY_HEADER_SIZE: usize = 10;
const MODERN_HEADER_SIZE: usize = 12;

pub struct VirtioNet {
    // The library's PCI destructor waits indefinitely for reset. Use our own bounded reset.
    transport: ManuallyDrop<NetTransport>,
    mac: [u8; 6],
    irq: Option<u32>,
    header_size: usize,
    rx: ManuallyDrop<NetQueue>,
    tx: ManuallyDrop<NetQueue>,
}

impl VirtioNet {
    pub fn probe() -> Option<Self> {
        let (transport, irq) = probe_transport()?;
        match Self::new(transport, irq) {
            Ok(driver) => Some(driver),
            Err(error) => {
                log::warn!("VirtIO network initialization failed: {:?}", error);
                None
            }
        }
    }

    fn new(transport: NetTransport, irq: Option<u32>) -> Result<Self, Error> {
        let mut transport = ManuallyDrop::new(transport);
        if !reset(&mut transport) {
            return Err(Error::NotReady);
        }
        transport.set_status(DeviceStatus::ACKNOWLEDGE);
        let mut status = DeviceStatus::ACKNOWLEDGE | DeviceStatus::DRIVER;
        transport.set_status(status);

        let legacy = transport.requires_legacy_layout();
        let features = FEATURE_MAC | if legacy { 0 } else { FEATURE_VERSION_1 };
        if transport.read_device_features() & features != features {
            transport.set_status(status | DeviceStatus::FAILED);
            return Err(Error::Unsupported);
        }
        transport.write_driver_features(features);
        if !legacy {
            status |= DeviceStatus::FEATURES_OK;
            transport.set_status(status);
            if !transport.get_status().contains(DeviceStatus::FEATURES_OK) {
                transport.set_status(status | DeviceStatus::FAILED);
                return Err(Error::Unsupported);
            }
        }

        let mac = transport.config_space::<[u8; 6]>()?;
        let mac = unsafe { mac.as_ptr().read_volatile() };
        transport.set_guest_page_size(PAGE_SIZE as u32);
        for queue in [RX_QUEUE, TX_QUEUE] {
            if transport.queue_used(queue) || transport.max_queue_size(queue) < QUEUE_SIZE as u32 {
                transport.set_status(status | DeviceStatus::FAILED);
                return Err(Error::InvalidParam);
            }
        }

        let mut rx = NetQueue::new();
        let tx = NetQueue::new();
        rx.configure(&mut *transport, RX_QUEUE);
        tx.configure(&mut *transport, TX_QUEUE);
        for index in 0..QUEUE_SIZE {
            rx.submit(index, BUFFER_SIZE, true);
        }
        transport.set_status(status | DeviceStatus::DRIVER_OK);
        transport.notify(RX_QUEUE);

        Ok(Self {
            transport,
            mac,
            irq,
            header_size: if legacy {
                LEGACY_HEADER_SIZE
            } else {
                MODERN_HEADER_SIZE
            },
            rx: ManuallyDrop::new(rx),
            tx: ManuallyDrop::new(tx),
        })
    }

    pub fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    pub fn irq_number(&self) -> Option<u32> {
        self.irq
    }

    pub fn ack_interrupt(&mut self) {
        self.transport.ack_interrupt();
    }

    pub fn can_receive(&self) -> bool {
        self.rx.has_ready()
    }

    pub fn receive_into(&mut self, buf: &mut [u8]) -> SysResult<usize> {
        self.transport.ack_interrupt();
        let (index, length) = self.rx.complete().ok_or(Errno::EAGAIN)?;
        let result = if (self.header_size..=BUFFER_SIZE).contains(&length) {
            let payload_len = length - self.header_size;
            if payload_len > buf.len() {
                Err(Errno::EINVAL)
            } else {
                let frame = &self.rx.buffer(index)[self.header_size..length];
                buf[..payload_len].copy_from_slice(frame);
                Ok(payload_len)
            }
        } else {
            Err(Errno::EIO)
        };
        self.rx.submit(index, BUFFER_SIZE, true);
        self.transport.notify(RX_QUEUE);
        result
    }

    pub fn can_send(&mut self) -> bool {
        self.reap_transmit();
        self.tx.free_slot().is_some()
    }

    /// Queues an Ethernet frame and returns false if no transmit buffer is free.
    pub fn send(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > BUFFER_SIZE - self.header_size {
            return false;
        }
        self.reap_transmit();
        let index = match self.tx.free_slot() {
            Some(index) => index,
            None => return false,
        };
        let length = self.header_size + bytes.len();
        let buffer = self.tx.buffer(index);
        buffer[..self.header_size].fill(0);
        buffer[self.header_size..length].copy_from_slice(bytes);
        self.tx.submit(index, length, false);
        self.transport.notify(TX_QUEUE);
        true
    }

    fn reap_transmit(&mut self) {
        for _ in 0..QUEUE_SIZE {
            if self.tx.complete().is_none() {
                break;
            }
        }
    }
}

// `VirtioNet` owns its MMIO/PCI transport and DMA rings; `VirtioNetDevice` serializes access
// with a Level 5 `IrqSpinLock`.
unsafe impl Send for VirtioNet {}

/// Level 5 `IrqSpinLock`-protected VirtIO network driver implementing [`hx_driver_core::NetDevice`].
pub struct VirtioNetDevice {
    mac: [u8; 6],
    irq: Option<u32>,
    inner: IrqSpinLock<VirtioNet>,
}

impl VirtioNetDevice {
    pub fn probe() -> Option<Arc<Self>> {
        let nic = VirtioNet::probe()?;
        let mac = nic.mac_address();
        let irq = nic.irq_number();
        Some(Arc::new(Self {
            mac,
            irq,
            inner: IrqSpinLock::new_leveled(nic, 5, "VirtIO net queue"),
        }))
    }

    pub fn ack_irq(&self) {
        if let Some(mut nic) = self.inner.try_lock() {
            nic.ack_interrupt();
        }
    }
}

impl NetDevice for VirtioNetDevice {
    fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    fn can_receive(&self) -> bool {
        self.inner.lock().can_receive()
    }

    fn can_transmit(&self) -> bool {
        self.inner.lock().can_send()
    }

    fn receive(&self, buf: &mut [u8]) -> SysResult<usize> {
        self.inner.lock().receive_into(buf)
    }

    fn transmit(&self, packet: &[u8]) -> SysResult<()> {
        if self.inner.lock().send(packet) {
            Ok(())
        } else {
            Err(Errno::EAGAIN)
        }
    }

    fn irq_number(&self) -> Option<u32> {
        self.irq
    }
}

impl Drop for VirtioNet {
    fn drop(&mut self) {
        if reset(&mut self.transport) {
            // Reset releases device ownership of every posted RX and in-flight TX buffer.
            unsafe {
                ManuallyDrop::drop(&mut self.rx);
                ManuallyDrop::drop(&mut self.tx);
            }
        } else {
            log::warn!("VirtIO network reset timed out; retaining DMA memory");
        }
    }
}

fn reset(transport: &mut NetTransport) -> bool {
    transport.set_status(DeviceStatus::empty());
    for _ in 0..1024 {
        if transport.get_status().is_empty() {
            return true;
        }
        spin_loop();
    }
    false
}

#[cfg(target_arch = "riscv64")]
fn probe_transport() -> Option<(NetTransport, Option<u32>)> {
    use crate::board::{VIRTIO_MMIO_BASE, VIRTIO_MMIO_SLOTS, VIRTIO_MMIO_SLOT_SIZE};
    use core::ptr::NonNull;
    use virtio_drivers::transport::mmio::VirtIOHeader;

    const DEVICE_ID_OFFSET: usize = 0x008;

    (0..VIRTIO_MMIO_SLOTS).find_map(|slot| {
        let address = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_SLOT_SIZE;
        // Dropping a transport resets its device. Only construct one for a NIC.
        let device_id = unsafe { ((address + DEVICE_ID_OFFSET) as *const u32).read_volatile() };
        if device_id != DeviceType::Network as u32 {
            return None;
        }
        let header = NonNull::new(address as *mut VirtIOHeader)?;
        // QEMU riscv64 `virt` wires virtio-mmio slot `k` (0..8) to PLIC IRQ `1 + k`.
        let transport = unsafe { NetTransport::new(header) }.ok()?;
        Some((transport, Some((1 + slot) as u32)))
    })
}

#[cfg(target_arch = "loongarch64")]
fn probe_transport() -> Option<(NetTransport, Option<u32>)> {
    super::pci::probe_virtio(DeviceType::Network).map(|transport| (transport, None))
}
