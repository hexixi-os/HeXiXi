//! VirtIO block I/O for RV64 MMIO and LA64 PCI.

use super::{validate_block_range, BlockDevice, SECTOR_SIZE};
use crate::drivers::virtio_hal::{direct_dma_address, VirtioHal};
use alloc::{collections::VecDeque, sync::Arc, vec, vec::Vec};
use core::{
    cell::UnsafeCell,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering},
};
use hx_abi::{Errno, SysResult};
use crate::fs::qos::{self, IoClass};
use hx_sync::{current_irq_depth, IrqSpinLock, PollEvents, WaitQueue};
use virtio_drivers::{
    device::blk::{BlkReq, BlkResp, VirtIOBlk},
    transport::{DeviceType, Transport},
    Error,
};

#[cfg(target_arch = "loongarch64")]
use virtio_drivers::transport::pci::PciTransport as BlockTransport;
#[cfg(target_arch = "riscv64")]
use virtio_drivers::transport::{mmio::MmioTransport, DeviceStatus};

const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const FRONT_PER_BACK: usize = 4;
const MAX_CRITICAL_STREAK: usize = 8;
type Driver = VirtIOBlk<VirtioHal, BlockTransport>;

#[cfg(target_arch = "riscv64")]
struct BlockTransport(MmioTransport);

#[cfg(target_arch = "riscv64")]
impl Transport for BlockTransport {
    fn device_type(&self) -> DeviceType {
        self.0.device_type()
    }

    fn read_device_features(&mut self) -> u64 {
        // 0.7 never updates used_event, so negotiating EVENT_IDX would
        // suppress completion interrupts after the first used entry.
        const VIRTIO_F_RING_EVENT_IDX: u64 = 1 << 29;
        self.0.read_device_features() & !VIRTIO_F_RING_EVENT_IDX
    }

    fn write_driver_features(&mut self, features: u64) {
        self.0.write_driver_features(features);
    }

    fn max_queue_size(&mut self, queue: u16) -> u32 {
        self.0.max_queue_size(queue)
    }

    fn notify(&mut self, queue: u16) {
        self.0.notify(queue);
    }

    fn get_status(&self) -> DeviceStatus {
        self.0.get_status()
    }

    fn set_status(&mut self, status: DeviceStatus) {
        self.0.set_status(status);
    }

    fn set_guest_page_size(&mut self, size: u32) {
        self.0.set_guest_page_size(size);
    }

    fn requires_legacy_layout(&self) -> bool {
        self.0.requires_legacy_layout()
    }

    fn queue_set(&mut self, queue: u16, size: u32, desc: usize, avail: usize, used: usize) {
        self.0.queue_set(queue, size, desc, avail, used);
    }

    fn queue_unset(&mut self, queue: u16) {
        self.0.queue_unset(queue);
    }

    fn queue_used(&mut self, queue: u16) -> bool {
        self.0.queue_used(queue)
    }

    fn ack_interrupt(&mut self) -> bool {
        self.0.ack_interrupt()
    }

    fn config_space<T: 'static>(&self) -> virtio_drivers::Result<NonNull<T>> {
        self.0.config_space()
    }
}

#[derive(Clone, Copy)]
enum DmaData {
    Read(NonNull<[u8]>),
    Write(NonNull<[u8]>),
    Flush,
}

// Allocated in directly mapped RAM. The queue lock serializes software access to
// req/resp, and VirtIO owns them between submission and completion.
struct Request {
    req: UnsafeCell<BlkReq>,
    resp: UnsafeCell<BlkResp>,
    result: IrqSpinLock<Option<Result<(), Error>>>,
    waiters: WaitQueue,
}

unsafe impl Sync for Request {}

struct InFlight {
    request: Arc<Request>,
    data: DmaData,
    background: bool,
    dispatched_tick: usize,
    order: u64,
    flush: bool,
}

// A request waiting in the software scheduler. Its caller remains blocked
// with the buffer borrowed, so the direct-mapped DmaData stays valid.
struct Pending {
    request: Arc<Request>,
    sector: usize,
    data: DmaData,
    /// Effective class used for software queueing (Normal when the block
    /// layer is ablated).
    class: IoClass,
    /// Class derived from the issuing thread; kept for accounting only.
    account_class: IoClass,
    enqueued_tick: usize,
    throttled: bool,
    order: u64,
    flush: bool,
}

struct Queue {
    driver: Option<Driver>,
    in_flight: Vec<Option<InFlight>>,
    pending: usize,
    flushing: bool,
    // Background submissions may occupy only this many slots, leaving the
    // rest for Normal and Critical requests.
    background_limit: usize,
    background_in_flight: usize,
    pending_critical: VecDeque<Pending>,
    // Normal (foreground) and Background software queues.
    pending_front: VecDeque<Pending>,
    pending_back: VecDeque<Pending>,
    critical_streak: usize,
    front_streak: usize,
    next_order: u64,
    active_flush_order: Option<u64>,
}

// The driver owns global DMA rings. Software either holds the queue lock or
// owns the empty driver during FLUSH. submit_and_wait pins all token buffers.
unsafe impl Send for Queue {}

/// Submit queued requests according to class priority. The hardware ring is a
/// FIFO, so class ordering must happen here, before `*_blocks_nb`. Critical
/// requests are preferred, capped at MAX_CRITICAL_STREAK consecutive
/// dispatches while Normal or Background work is waiting. Among non-critical
/// requests Normal gets FRONT_PER_BACK dispatches per admitted Background
/// request while a background slot is available.
fn pending_is_write(p: &Pending) -> bool {
    p.flush || matches!(p.data, DmaData::Write(_))
}

fn inflight_is_write(f: &InFlight) -> bool {
    f.flush || matches!(f.data, DmaData::Write(_))
}

/// Pop the oldest *write* accepted before `limit`.  Reads do not affect FLUSH
/// durability ordering and must not delay a foreground fsync behind unrelated
/// readahead/demand reads still waiting in the software queue.
fn pop_oldest_write_before(queue: &mut Queue, limit: u64) -> Option<Pending> {
    let mut best_order = u64::MAX;
    let mut which = 0usize;
    let mut best_index = 0usize;
    for (i, p) in queue.pending_critical.iter().enumerate() {
        if p.order < limit && pending_is_write(p) && p.order < best_order {
            best_order = p.order;
            which = 0;
            best_index = i;
        }
    }
    for (i, p) in queue.pending_front.iter().enumerate() {
        if p.order < limit && pending_is_write(p) && p.order < best_order {
            best_order = p.order;
            which = 1;
            best_index = i;
        }
    }
    for (i, p) in queue.pending_back.iter().enumerate() {
        if p.order < limit && pending_is_write(p) && p.order < best_order {
            best_order = p.order;
            which = 2;
            best_index = i;
        }
    }
    if best_order == u64::MAX {
        return None;
    }
    match which {
        0 => queue.pending_critical.remove(best_index),
        1 => queue.pending_front.remove(best_index),
        _ => queue.pending_back.remove(best_index),
    }
}

fn pop_pending_flush(queue: &mut Queue, order: u64) -> Option<Pending> {
    for (which, deque) in [
        (0usize, &mut queue.pending_critical),
        (1usize, &mut queue.pending_front),
        (2usize, &mut queue.pending_back),
    ] {
        let _ = which;
        if let Some(index) = deque
            .iter()
            .position(|p| p.flush && p.order == order)
        {
            return deque.remove(index);
        }
    }
    None
}

fn pump_locked(queue: &mut Queue) {
    if queue.flushing || queue.driver.is_none() {
        return;
    }
    loop {
        // A dispatched FLUSH owns the device ordering point: newer requests
        // wait in software until its completion clears active_flush_order.
        if queue.active_flush_order.is_some() {
            break;
        }
        let pending_flush = queue
            .pending_critical
            .iter()
            .chain(queue.pending_front.iter())
            .chain(queue.pending_back.iter())
            .filter(|p| p.flush)
            .map(|p| p.order)
            .min();
        let pending = if let Some(f_order) = pending_flush {
            // FLUSH barrier: drain every older *write* (including another
            // FLUSH) in FIFO order so prior data is durable.  Older reads do
            // not need to finish before FLUSH; leave them for after it.
            if let Some(pending) = pop_oldest_write_before(queue, f_order) {
                pending
            } else {
                let older_inflight_write = queue
                    .in_flight
                    .iter()
                    .flatten()
                    .any(|f| f.order < f_order && inflight_is_write(f));
                if older_inflight_write {
                    break;
                }
                let Some(flush) = pop_pending_flush(queue, f_order) else { break; };
                flush
            }
        } else {
            let background_limited = queue.background_in_flight >= queue.background_limit;
            if background_limited {
                if let Some(pending) = queue.pending_back.front_mut() {
                    if !pending.throttled {
                        pending.throttled = true;
                        qos::record_background_throttled();
                    }
                }
            }
            let critical_ready = !queue.pending_critical.is_empty();
            let front_ready = !queue.pending_front.is_empty();
            let back_ready = !queue.pending_back.is_empty() && !background_limited;
            if !critical_ready && !front_ready && !back_ready {
                break;
            }
            let critical_yield = critical_ready
                && queue.critical_streak >= MAX_CRITICAL_STREAK
                && (front_ready || back_ready);
            let choose_critical = critical_ready && !critical_yield;
            let choose_background = if choose_critical {
                false
            } else if front_ready && back_ready {
                queue.front_streak >= FRONT_PER_BACK
            } else {
                !front_ready
            };
            if choose_critical {
                queue.pending_critical.pop_front().unwrap()
            } else if choose_background {
                queue.pending_back.pop_front().unwrap()
            } else {
                queue.pending_front.pop_front().unwrap()
            }
        };
        let background = pending.class.is_background();
        let critical = pending.class.is_critical();
        let flush = pending.flush;
        let order = pending.order;
        let result = unsafe {
            let driver = queue.driver.as_mut().unwrap();
            let req = &mut *pending.request.req.get();
            let resp = &mut *pending.request.resp.get();
            match pending.data {
                DmaData::Read(mut buf) => {
                    driver.read_blocks_nb(pending.sector, req, buf.as_mut(), resp)
                }
                DmaData::Write(buf) => {
                    driver.write_blocks_nb(pending.sector, req, buf.as_ref(), resp)
                }
                DmaData::Flush => driver.flush_blocks_nb(req, resp),
            }
        };
        match result {
            Ok(token) => {
                crate::fs::latency::record(
                    crate::fs::latency::WaitKind::BlockSoftwareQueue,
                    crate::arch::read_ticks().saturating_sub(pending.enqueued_tick),
                );
                queue.in_flight[usize::from(token)] = Some(InFlight {
                    request: pending.request,
                    data: pending.data,
                    background,
                    dispatched_tick: crate::arch::read_ticks(),
                    order,
                    flush,
                });
                queue.pending += 1;
                if flush {
                    queue.active_flush_order = Some(order);
                } else if background {
                    queue.background_in_flight += 1;
                    queue.critical_streak = 0;
                    queue.front_streak = 0;
                    qos::record_block_request(pending.account_class);
                } else if critical {
                    queue.critical_streak = queue.critical_streak.saturating_add(1);
                    qos::record_block_request(pending.account_class);
                } else {
                    queue.critical_streak = 0;
                    queue.front_streak = queue.front_streak.saturating_add(1);
                    qos::record_block_request(pending.account_class);
                }
            }
            Err(Error::QueueFull) => {
                if flush || (!critical && !background) {
                    queue.pending_front.push_front(pending);
                } else if critical {
                    queue.pending_critical.push_front(pending);
                } else {
                    queue.pending_back.push_front(pending);
                }
                break;
            }
            Err(err) => {
                *pending.request.result.lock() = Some(Err(err));
                pending.request.waiters.wake_one(PollEvents::IN);
            }
        }
    }
}

pub struct VirtIOBlock {
    queue: IrqSpinLock<Queue>, // Level 5
    progress: AtomicUsize,
    queue_waiters: WaitQueue,
    capacity: u64,
    readonly: bool,
    supports_flush: bool,
    #[cfg(target_arch = "riscv64")]
    mmio: usize,
}

impl VirtIOBlock {
    pub fn new() -> Arc<Self> {
        #[cfg(target_arch = "riscv64")]
        let (mut transport, mmio, irq) = probe_primary_transport();
        #[cfg(target_arch = "loongarch64")]
        let mut transport = crate::drivers::pci::probe_virtio(DeviceType::Block)
            .expect("virtio PCI primary block device not found");
        let supports_flush = transport.read_device_features() & VIRTIO_BLK_F_FLUSH != 0;
        let driver = Driver::new(transport).expect("virtio primary block initialization failed");
        let capacity = driver.capacity();
        let readonly = driver.readonly();
        let queue_size = driver.virt_queue_size() as usize;
        let background_limit = (queue_size / 4).clamp(1, 8);
        let in_flight = (0..queue_size).map(|_| None).collect();
        let block = Arc::new(Self {
            queue: IrqSpinLock::new_leveled(Queue {
                driver: Some(driver),
                in_flight,
                pending: 0,
                flushing: false,
                background_limit,
                background_in_flight: 0,
                pending_critical: VecDeque::with_capacity(queue_size),
                pending_front: VecDeque::with_capacity(queue_size),
                pending_back: VecDeque::with_capacity(queue_size),
                critical_streak: 0,
                front_streak: 0,
                next_order: 0,
                active_flush_order: None,
            }, 5, "VirtIO block queue"),
            progress: AtomicUsize::new(0),
            queue_waiters: WaitQueue::new(),
            capacity,
            readonly,
            supports_flush,
            #[cfg(target_arch = "riscv64")]
            mmio,
        });
        #[cfg(target_arch = "riscv64")]
        crate::trap::register_irq(irq, block.clone());
        block
    }

    fn notify_progress(&self) {
        self.progress.fetch_add(1, Ordering::Release);
        self.queue_waiters.wake_all(PollEvents::OUT);
    }

    fn service_queue(&self, interrupt: bool) {
        let mut queue = self.queue.lock();
        if queue.driver.is_none() {
            // virtio-drivers 0.7 only offers synchronous FLUSH. Its owner has taken
            // the empty queue out of the lock, so just acknowledge its MMIO IRQ.
            #[cfg(target_arch = "riscv64")]
            if interrupt {
                // InterruptStatus and InterruptACK are independent of the ring.
                unsafe {
                    let status = ((self.mmio + 0x60) as *const u32).read_volatile();
                    if status != 0 {
                        ((self.mmio + 0x64) as *mut u32).write_volatile(status);
                    }
                }
            }
            return;
        }
        let has_used = queue.driver.as_mut().unwrap().peek_used().is_some();
        if !interrupt && !has_used {
            if !queue.flushing {
                pump_locked(&mut queue);
            }
            return;
        }
        let mut completed = 0usize;
        {
            let Queue {
                driver,
                in_flight,
                pending,
                background_in_flight,
                active_flush_order,
                ..
            } = &mut *queue;
            let driver = driver.as_mut().unwrap();
            driver.ack_interrupt();
            while let Some(token) = driver.peek_used() {
                let InFlight { request, data, background, dispatched_tick, order, flush } = in_flight[usize::from(token)]
                    .take()
                    .expect("VirtIO used an unsubmitted block token");
                // The used ring transfers ownership back to the driver. The buffers are
                // identical to submission and directly mapped, so unshare cannot copy.
                let result = unsafe {
                    let req = &*request.req.get();
                    let resp = &mut *request.resp.get();
                    match data {
                        DmaData::Read(mut buf) => {
                            driver.complete_read_blocks(token, req, buf.as_mut(), resp)
                        }
                        DmaData::Write(buf) => {
                            driver.complete_write_blocks(token, req, buf.as_ref(), resp)
                        }
                        DmaData::Flush => {
                            driver.complete_flush_blocks(token, req, resp)
                        }
                    }
                };
                crate::fs::latency::record(
                    crate::fs::latency::WaitKind::BlockDeviceService,
                    crate::arch::read_ticks().saturating_sub(dispatched_tick),
                );
                *pending -= 1;
                if background {
                    *background_in_flight = (*background_in_flight).saturating_sub(1);
                }
                if flush && *active_flush_order == Some(order) {
                    *active_flush_order = None;
                }
                *request.result.lock() = Some(result);
                request.waiters.wake_one(PollEvents::IN);
                completed += 1;
            }
        }
        pump_locked(&mut queue);
        drop(queue);
        if completed > 0 {
            self.notify_progress();
        }
    }

    fn wait_for(&self, waiters: &WaitQueue, mut ready: impl FnMut() -> bool) {
        // The RV64 scheduler dispatches external IRQs on its idle path even
        // when SIE is clear in kernel context. Before tasks exist, poll instead.
        let in_task = current_irq_depth() == 0 && crate::task::current_task().is_some();
        self.service_queue(false);
        if in_task && cfg!(target_arch = "riscv64") {
            waiters.wait_until_uninterruptible(ready);
            return;
        }
        while !ready() {
            if in_task && crate::task::has_ready_task() {
                crate::task::suspend_current_and_run_next();
            } else {
                core::hint::spin_loop();
            }
            self.service_queue(false);
        }
    }

    fn wait_for_progress(&self, generation: usize) {
        self.wait_for(&self.queue_waiters, || {
            self.progress.load(Ordering::Acquire) != generation
        });
    }

    /// Submit one request and return without waiting for completion. The
    /// caller must keep the directly mapped buffer valid until wait_request.
    unsafe fn submit_request(&self, sector: usize, data: DmaData, class: IoClass) -> Arc<Request> {
        let request = Arc::new(Request {
            req: UnsafeCell::new(BlkReq::default()),
            resp: UnsafeCell::new(BlkResp::default()),
            result: IrqSpinLock::new_leveled(None, 5, "VirtIO block request"),
            waiters: WaitQueue::new(),
        });
        let mut enqueued = false;
        loop {
            let generation = self.progress.load(Ordering::Acquire);
            {
                let mut queue = self.queue.lock();
                if !enqueued {
                    if queue.flushing {
                        drop(queue);
                        self.wait_for_progress(generation);
                        continue;
                    }
                    let effective = qos::block_sched_class(
                        class,
                        qos::block_class_enabled(),
                    );
                    let order = queue.next_order;
                    queue.next_order = queue.next_order.wrapping_add(1);
                    let pending = Pending {
                        request: Arc::clone(&request),
                        sector,
                        data,
                        class: effective,
                        account_class: class,
                        enqueued_tick: crate::arch::read_ticks(),
                        throttled: false,
                        order,
                        flush: false,
                    };
                    if effective.is_critical() {
                        queue.pending_critical.push_back(pending);
                    } else if effective.is_background() {
                        queue.pending_back.push_back(pending);
                    } else {
                        queue.pending_front.push_back(pending);
                    }
                    enqueued = true;
                }
                pump_locked(&mut queue);
            }
            if enqueued {
                return request;
            }
        }
    }

    fn wait_request(&self, request: &Arc<Request>) -> SysResult<()> {
        loop {
            let generation = self.progress.load(Ordering::Acquire);
            {
                let mut queue = self.queue.lock();
                pump_locked(&mut queue);
            }
            if request.result.lock().is_some() {
                break;
            }
            self.wait_for(&request.waiters, || request.result.lock().is_some());
            if request.result.lock().is_some() {
                break;
            }
            if generation == self.progress.load(Ordering::Acquire) {
                self.wait_for_progress(generation);
            }
        }
        let result = request.result.lock().take().unwrap();
        result.map_err(block_errno)
    }

    /// The caller must keep the directly mapped buffer valid and exclusively
    /// borrowed (for reads) until this function returns.
    unsafe fn submit_and_wait(&self, sector: usize, data: DmaData, class: IoClass) -> SysResult<()> {
        #[cfg(target_os = "none")]
        let start = crate::arch::read_ticks();
        let request = self.submit_request(sector, data, class);
        let result = self.wait_request(&request);
        #[cfg(target_os = "none")]
        crate::fs::latency::record(
            crate::fs::latency::WaitKind::BlockQueue,
            crate::arch::read_ticks().saturating_sub(start),
        );
        result
    }

    /// Submit a FLUSH as an ordered virtqueue request.  Unlike the old
    /// synchronous `driver.flush()`, this never stops normal submissions and
    /// never takes the driver out of the queue: pump_locked dispatches every
    /// request accepted before this FLUSH (order < flush order), waits for
    /// older in-flight requests to complete, then issues the FLUSH descriptor
    /// and holds newer requests in software until it completes.
    fn submit_flush(&self) -> SysResult<()> {
        if !self.supports_flush {
            return Ok(());
        }
        let request = Arc::new(Request {
            req: UnsafeCell::new(BlkReq::default()),
            resp: UnsafeCell::new(BlkResp::default()),
            result: IrqSpinLock::new_leveled(None, 5, "VirtIO block flush"),
            waiters: WaitQueue::new(),
        });
        let mut enqueued = false;
        loop {
            let generation = self.progress.load(Ordering::Acquire);
            {
                let mut queue = self.queue.lock();
                if !enqueued {
                    let order = queue.next_order;
                    queue.next_order = queue.next_order.wrapping_add(1);
                    queue.pending_front.push_back(Pending {
                        request: Arc::clone(&request),
                        sector: 0,
                        data: DmaData::Flush,
                        class: IoClass::Normal,
                        account_class: IoClass::Normal,
                        enqueued_tick: crate::arch::read_ticks(),
                        throttled: false,
                        order,
                        flush: true,
                    });
                    enqueued = true;
                }
                pump_locked(&mut queue);
            }
            if request.result.lock().is_some() {
                break;
            }
            self.wait_for(&request.waiters, || request.result.lock().is_some());
            if request.result.lock().is_some() {
                break;
            }
            // If another FLUSH owns active order, wait for progress as well.
            if generation == self.progress.load(Ordering::Acquire) {
                self.wait_for_progress(generation);
            }
        }
        let result = request.result.lock().take().unwrap();
        result.map_err(block_errno)
    }

    fn read_chunk(&self, sector: usize, buf: &mut [u8], class: IoClass) -> SysResult<()> {
        let ptr = NonNull::from(&mut *buf);
        if direct_dma_address(ptr).is_some() {
            return unsafe { self.submit_and_wait(sector, DmaData::Read(ptr), class) };
        }
        // Stage non-linear buffers in task context so IRQ completion stays bounded.
        let mut bounce = vec![0; buf.len()];
        unsafe {
            self.submit_and_wait(
                sector,
                DmaData::Read(NonNull::from(bounce.as_mut_slice())),
                class,
            )?;
        }
        buf.copy_from_slice(&bounce);
        Ok(())
    }

    fn write_chunk(&self, sector: usize, buf: &[u8], class: IoClass) -> SysResult<()> {
        let ptr = NonNull::from(buf);
        if direct_dma_address(ptr).is_some() {
            return unsafe { self.submit_and_wait(sector, DmaData::Write(ptr), class) };
        }
        let bounce = buf.to_vec();
        unsafe {
            self.submit_and_wait(
                sector,
                DmaData::Write(NonNull::from(bounce.as_slice())),
                class,
            )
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
        let class = qos::current_io_class();
        let max_bytes = qos::max_request_bytes(class);
        let mut offset = 0usize;
        while offset < buf.len() {
            let len = (buf.len() - offset).min(max_bytes);
            let sector = (start_block + (offset / SECTOR_SIZE) as u64) as usize;
            self.read_chunk(sector, &mut buf[offset..offset + len], class)?;
            offset += len;
        }
        Ok(())
    }

    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()> {
        if self.readonly {
            return Err(Errno::EROFS);
        }
        validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity)?;
        let class = qos::current_io_class();
        let max_bytes = qos::max_request_bytes(class);
        let mut offset = 0usize;
        while offset < buf.len() {
            let len = (buf.len() - offset).min(max_bytes);
            let sector = (start_block + (offset / SECTOR_SIZE) as u64) as usize;
            self.write_chunk(sector, &buf[offset..offset + len], class)?;
            offset += len;
        }
        Ok(())
    }

    fn write_blocks_batch(&self, requests: &[(u64, &[u8])]) -> SysResult<()> {
        if self.readonly {
            return Err(Errno::EROFS);
        }
        if requests.len() <= 1 {
            for &(start_block, buf) in requests {
                self.write_blocks(start_block, buf)?;
            }
            return Ok(());
        }
        let class = qos::current_io_class();
        let max_bytes = qos::max_request_bytes(class);
        let can_batch = requests.iter().all(|&(start_block, buf)| {
            buf.len() <= max_bytes
                && validate_block_range(start_block, buf.len(), SECTOR_SIZE, self.capacity).is_ok()
                && direct_dma_address(NonNull::from(buf)).is_some()
        });
        if !can_batch {
            for &(start_block, buf) in requests {
                self.write_blocks(start_block, buf)?;
            }
            return Ok(());
        }
        let mut inflight = Vec::with_capacity(requests.len());
        for &(start_block, buf) in requests {
            #[cfg(target_os = "none")]
            let start = crate::arch::read_ticks();
            let request = unsafe {
                self.submit_request(
                    start_block as usize,
                    DmaData::Write(NonNull::from(buf)),
                    class,
                )
            };
            inflight.push((request, start));
        }
        let mut first_err = None;
        for (request, start) in inflight {
            let result = self.wait_request(&request);
            #[cfg(target_os = "none")]
            crate::fs::latency::record(
                crate::fs::latency::WaitKind::BlockQueue,
                crate::arch::read_ticks().saturating_sub(start),
            );
            if let Err(err) = result {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn flush(&self) -> SysResult<()> {
        self.submit_flush()
    }
}

#[cfg(target_arch = "riscv64")]
impl hx_driver_core::IrqHandler for VirtIOBlock {
    fn handle_irq(&self, _: u32) {
        self.service_queue(true);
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
fn probe_primary_transport() -> (BlockTransport, usize, u32) {
    use crate::board::{VIRTIO_MMIO_BASE, VIRTIO_MMIO_SLOTS, VIRTIO_MMIO_SLOT_SIZE};
    use virtio_drivers::transport::mmio::VirtIOHeader;

    (0..VIRTIO_MMIO_SLOTS)
        .find_map(|slot| {
            let address = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_SLOT_SIZE;
            // Only construct a transport for a block device. Dropping a transport resets it.
            let device_id = unsafe { ((address + 0x008) as *const u32).read_volatile() };
            if device_id != DeviceType::Block as u32 {
                return None;
            }
            let header = NonNull::new(address as *mut VirtIOHeader)?;
            let transport = unsafe { MmioTransport::new(header) }.ok()?;
            Some((BlockTransport(transport), address, (1 + slot) as u32))
        })
        .expect("virtio MMIO primary block device not found")
}
