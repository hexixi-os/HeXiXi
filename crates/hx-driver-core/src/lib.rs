//! HeXiXi Layer 0 unified device driver contracts (`docs/ARCHITECTURE.md` §3.4).
//!
//! Architectural guarantees:
//! - `#![forbid(unsafe_code)]` enforced at crate level.
//! - Depends strictly on Layer 0 `hx-abi` (zero hardware, `target_arch`, or `easy-fs` coupling).
//! - Native multi-sector 4 KiB block I/O with explicit `flush()` barrier support.
//! - Directly testable on the host via `cargo test -p hx-driver-core`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

use hx_abi::{Errno, SysResult};

/// Default hardware sector size in bytes (512 B).
pub const SECTOR_SIZE: usize = 512;

/// Standard 4 KiB page-sized multi-sector transfer size (8 × 512 B sectors).
pub const PAGE_BLOCK_SIZE: usize = 4096;

/// Validates a multi-block I/O transfer against device block size and capacity.
///
/// Returns the number of blocks covered by `buf_len`, or:
/// - `Errno::EINVAL` if `block_size == 0`, `buf_len == 0`, or `buf_len % block_size != 0`;
/// - `Errno::EIO` if `start_block + count` overflows or exceeds `num_blocks`.
#[inline]
pub const fn validate_block_range(
    start_block: u64,
    buf_len: usize,
    block_size: usize,
    num_blocks: u64,
) -> SysResult<u64> {
    if block_size == 0 || buf_len == 0 || buf_len % block_size != 0 {
        return Err(Errno::EINVAL);
    }
    let count = (buf_len / block_size) as u64;
    match start_block.checked_add(count) {
        Some(end) if end <= num_blocks => Ok(count),
        _ => Err(Errno::EIO),
    }
}

/// Unified block device contract supporting multi-sector (including 4 KiB) I/O and flush barriers.
///
/// Decouples kernel storage and filesystems from `easy_fs::BlockDevice`.
pub trait BlockDevice: Send + Sync {
    /// Logical block (sector) size in bytes. Defaults to [`SECTOR_SIZE`] (512 B).
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }

    /// Total capacity measured in [`Self::block_size`] blocks.
    fn num_blocks(&self) -> u64;

    /// Returns `true` if the underlying medium is read-only.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Reads `buf.len() / self.block_size()` contiguous blocks starting at `start_block`.
    ///
    /// Callers may pass 4 KiB (8-sector) or larger buffers to amortize VirtIO descriptor overhead.
    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()>;

    /// Writes `buf.len() / self.block_size()` contiguous blocks starting at `start_block`.
    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()>;

    /// Writes a bounded batch of independent block ranges.  The default is the
    /// old sequential implementation; devices with a virtqueue ring may
    /// override it to keep multiple write requests in flight at once.
    fn write_blocks_batch(&self, requests: &[(u64, &[u8])]) -> SysResult<()> {
        for &(start_block, buf) in requests {
            self.write_blocks(start_block, buf)?;
        }
        Ok(())
    }

    /// Flushes volatile write caches to persistent storage.
    fn flush(&self) -> SysResult<()> {
        Ok(())
    }

    /// Convenience helper to read a single 4 KiB page aligned to `page_idx`.
    fn read_page(&self, page_idx: u64, buf: &mut [u8; PAGE_BLOCK_SIZE]) -> SysResult<()> {
        let bs = self.block_size();
        if bs == 0 || PAGE_BLOCK_SIZE % bs != 0 {
            return Err(Errno::EINVAL);
        }
        let sectors_per_page = (PAGE_BLOCK_SIZE / bs) as u64;
        let start = page_idx.checked_mul(sectors_per_page).ok_or(Errno::EIO)?;
        self.read_blocks(start, buf)
    }

    /// Convenience helper to write a single 4 KiB page aligned to `page_idx`.
    fn write_page(&self, page_idx: u64, buf: &[u8; PAGE_BLOCK_SIZE]) -> SysResult<()> {
        let bs = self.block_size();
        if bs == 0 || PAGE_BLOCK_SIZE % bs != 0 {
            return Err(Errno::EINVAL);
        }
        let sectors_per_page = (PAGE_BLOCK_SIZE / bs) as u64;
        let start = page_idx.checked_mul(sectors_per_page).ok_or(Errno::EIO)?;
        self.write_blocks(start, buf)
    }
}

/// Unified network interface contract consumed by `os::net` / `smoltcp` (`docs/ARCHITECTURE.md` §3.4).
pub trait NetDevice: Send + Sync {
    /// Returns the 48-bit Ethernet MAC address.
    fn mac_address(&self) -> [u8; 6];

    /// Returns `true` if at least one received frame is ready to be dequeued.
    fn can_receive(&self) -> bool;

    /// Returns `true` if the transmit ring has space for another Ethernet frame.
    fn can_transmit(&self) -> bool {
        true
    }

    /// Copies the next received Ethernet frame into `buf` and returns its byte length.
    ///
    /// Returns `Err(Errno::EAGAIN)` when no packet is pending, or `Err(Errno::EINVAL)` if `buf`
    /// is too small to hold the frame.
    fn receive(&self, buf: &mut [u8]) -> SysResult<usize>;

    /// Submits a raw Ethernet frame for transmission.
    ///
    /// Returns `Err(Errno::EAGAIN)` when the TX ring is full.
    fn transmit(&self, packet: &[u8]) -> SysResult<()>;

    /// Optional external IRQ number for interrupt-driven packet notification (PR-32).
    fn irq_number(&self) -> Option<u32> {
        None
    }
}

/// Unified character device contract (UART, RTC, RNG, TTY, etc.).
pub trait CharDevice: Send + Sync {
    /// Reads up to `buf.len()` bytes from the device.
    fn read_char(&self, buf: &mut [u8]) -> SysResult<usize>;

    /// Writes bytes from `buf` to the device, returning the number of bytes accepted.
    fn write_char(&self, buf: &[u8]) -> SysResult<usize>;

    /// Device-specific control operation (`ioctl`).
    fn ioctl(&self, _cmd: usize, _arg: usize) -> SysResult<usize> {
        Err(Errno::ENOTTY)
    }

    /// Optional external IRQ number for interrupt-driven character I/O.
    fn irq_number(&self) -> Option<u32> {
        None
    }
}

/// External interrupt handler callback registered with the platform IRQ router (`docs/ARCHITECTURE.md` §3.4).
///
/// Implementations run in interrupt context and must obey Architecture Redline 4
/// (Level 5~7 `IrqSpinLock` only; no sleeping or large heap allocations).
pub trait IrqHandler: Send + Sync {
    fn handle_irq(&self, irq: u32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct MemBlock {
        block_size: usize,
        read_only: bool,
        data: Mutex<Vec<u8>>,
        flushes: AtomicUsize,
    }

    impl MemBlock {
        fn new(num_blocks: usize, read_only: bool) -> Self {
            Self {
                block_size: SECTOR_SIZE,
                read_only,
                data: Mutex::new(vec![0u8; num_blocks * SECTOR_SIZE]),
                flushes: AtomicUsize::new(0),
            }
        }
    }

    impl BlockDevice for MemBlock {
        fn block_size(&self) -> usize {
            self.block_size
        }

        fn num_blocks(&self) -> u64 {
            (self.data.lock().unwrap().len() / self.block_size) as u64
        }

        fn is_read_only(&self) -> bool {
            self.read_only
        }

        fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()> {
            validate_block_range(start_block, buf.len(), self.block_size, self.num_blocks())?;
            let offset = start_block as usize * self.block_size;
            let guard = self.data.lock().unwrap();
            buf.copy_from_slice(&guard[offset..offset + buf.len()]);
            Ok(())
        }

        fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
            if self.read_only {
                return Err(Errno::EROFS);
            }
            validate_block_range(start_block, buf.len(), self.block_size, self.num_blocks())?;
            let offset = start_block as usize * self.block_size;
            let mut guard = self.data.lock().unwrap();
            guard[offset..offset + buf.len()].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&self) -> SysResult<()> {
            if self.read_only {
                return Err(Errno::EROFS);
            }
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct LoopbackNet {
        mac: [u8; 6],
        queue: Mutex<VecDeque<Vec<u8>>>,
        irq: u32,
    }

    impl NetDevice for LoopbackNet {
        fn mac_address(&self) -> [u8; 6] {
            self.mac
        }

        fn can_receive(&self) -> bool {
            !self.queue.lock().unwrap().is_empty()
        }

        fn receive(&self, buf: &mut [u8]) -> SysResult<usize> {
            let mut q = self.queue.lock().unwrap();
            let front = q.front().ok_or(Errno::EAGAIN)?;
            if buf.len() < front.len() {
                return Err(Errno::EINVAL);
            }
            let pkt = q.pop_front().unwrap();
            buf[..pkt.len()].copy_from_slice(&pkt);
            Ok(pkt.len())
        }

        fn transmit(&self, packet: &[u8]) -> SysResult<()> {
            self.queue.lock().unwrap().push_back(packet.to_vec());
            Ok(())
        }

        fn irq_number(&self) -> Option<u32> {
            Some(self.irq)
        }
    }

    struct MockChar {
        buf: Mutex<VecDeque<u8>>,
    }

    impl CharDevice for MockChar {
        fn read_char(&self, dst: &mut [u8]) -> SysResult<usize> {
            let mut q = self.buf.lock().unwrap();
            let mut n = 0;
            while n < dst.len() {
                match q.pop_front() {
                    Some(b) => {
                        dst[n] = b;
                        n += 1;
                    }
                    None => break,
                }
            }
            Ok(n)
        }

        fn write_char(&self, src: &[u8]) -> SysResult<usize> {
            let mut q = self.buf.lock().unwrap();
            q.extend(src.iter().copied());
            Ok(src.len())
        }
    }

    struct RecordingIrq {
        count: AtomicUsize,
        last_irq: AtomicU32,
    }

    impl IrqHandler for RecordingIrq {
        fn handle_irq(&self, irq: u32) {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.last_irq.store(irq, Ordering::SeqCst);
        }
    }

    #[test]
    fn block_device_multi_sector_4k_io_and_flush() {
        let dev = Arc::new(MemBlock::new(32, false));
        let blk: Arc<dyn BlockDevice> = dev.clone();
        assert_eq!(blk.block_size(), 512);
        assert_eq!(blk.num_blocks(), 32);

        let mut write_page = [0u8; PAGE_BLOCK_SIZE];
        for (i, byte) in write_page.iter_mut().enumerate() {
            *byte = ((i * 7 + 13) & 0xff) as u8;
        }
        blk.write_page(2, &write_page).unwrap();
        blk.flush().unwrap();
        assert_eq!(dev.flushes.load(Ordering::SeqCst), 1);

        let mut read_page = [0u8; PAGE_BLOCK_SIZE];
        blk.read_page(2, &mut read_page).unwrap();
        assert_eq!(read_page, write_page);

        // Verify individual sector view matches page write at sector 16..24
        let mut sector = [0u8; SECTOR_SIZE];
        blk.read_blocks(17, &mut sector).unwrap();
        assert_eq!(&sector[..], &write_page[SECTOR_SIZE..2 * SECTOR_SIZE]);
    }

    #[test]
    fn block_device_rejects_unaligned_oob_and_readonly() {
        let rw: Arc<dyn BlockDevice> = Arc::new(MemBlock::new(16, false));
        let mut unaligned = [0u8; 100];
        assert_eq!(rw.read_blocks(0, &mut unaligned), Err(Errno::EINVAL));
        assert_eq!(rw.read_blocks(0, &mut []), Err(Errno::EINVAL));

        let mut page = [0u8; PAGE_BLOCK_SIZE];
        assert_eq!(rw.read_blocks(12, &mut page), Err(Errno::EIO));
        assert_eq!(rw.read_blocks(u64::MAX, &mut page), Err(Errno::EIO));

        let ro: Arc<dyn BlockDevice> = Arc::new(MemBlock::new(8, true));
        assert!(ro.is_read_only());
        assert_eq!(ro.write_blocks(0, &page), Err(Errno::EROFS));
        assert_eq!(ro.flush(), Err(Errno::EROFS));
    }

    #[test]
    fn net_char_and_irq_device_contracts() {
        let net: Arc<dyn NetDevice> = Arc::new(LoopbackNet {
            mac: [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
            queue: Mutex::new(VecDeque::new()),
            irq: 7,
        });
        assert_eq!(net.mac_address(), [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
        assert!(!net.can_receive());
        assert!(net.can_transmit());
        assert_eq!(net.irq_number(), Some(7));

        let mut rx = [0u8; 64];
        assert_eq!(net.receive(&mut rx), Err(Errno::EAGAIN));
        net.transmit(b"ethernet-frame").unwrap();
        assert!(net.can_receive());
        let mut tiny = [0u8; 4];
        assert_eq!(net.receive(&mut tiny), Err(Errno::EINVAL));
        let n = net.receive(&mut rx).unwrap();
        assert_eq!(&rx[..n], b"ethernet-frame");

        let chr: Arc<dyn CharDevice> = Arc::new(MockChar {
            buf: Mutex::new(VecDeque::new()),
        });
        assert_eq!(chr.write_char(b"hello").unwrap(), 5);
        let mut out = [0u8; 8];
        assert_eq!(chr.read_char(&mut out).unwrap(), 5);
        assert_eq!(&out[..5], b"hello");
        assert_eq!(chr.ioctl(0x5401, 0), Err(Errno::ENOTTY));

        let irq = Arc::new(RecordingIrq {
            count: AtomicUsize::new(0),
            last_irq: AtomicU32::new(0),
        });
        let handler: Arc<dyn IrqHandler> = irq.clone();
        handler.handle_irq(11);
        assert_eq!(irq.count.load(Ordering::SeqCst), 1);
        assert_eq!(irq.last_irq.load(Ordering::SeqCst), 11);
    }
}
