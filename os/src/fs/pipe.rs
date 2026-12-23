use super::overlay::{self, FifoNode};
use crate::sync::{park_registered, register_event, HxWaitQueue, PollEvents};
use crate::sync::IrqSpinLock;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use hx_abi::{Errno, OpenFlags, SysResult};
use hx_vfs_core::{Dentry, FileType, Inode, InodeMeta, IoBuffering, OpenFile};

const O_NONBLOCK: u32 = 0o4000;
const O_DIRECT: u32 = 0o40000;
const PIPE_BUF: usize = 4096;
const DEFAULT_PIPE_SZ: usize = 16384;
const MAX_PIPE_SZ: usize = 1_048_576;
static NEXT_PIPE_INODE: AtomicU64 = AtomicU64::new(1);

lazy_static::lazy_static! {
    static ref PIPE_DEVICE: u64 = super::page_cache::new_fs_id() as u64;
}

pub struct Pipe {
    ino: u64,
    readable: bool,
    writable: bool,
    flags: AtomicU32,
    buffer: Arc<IrqSpinLock<PipeRingBuffer>>,
}

impl Pipe {
    fn open_fifo(
        buffer: Arc<IrqSpinLock<PipeRingBuffer>>,
        readable: bool,
        writable: bool,
        status_flags: u32,
    ) -> SysResult<Arc<Self>> {
        let nonblock = status_flags & O_NONBLOCK != 0;
        {
            let mut ring = buffer.lock();
            if writable && !readable && nonblock && ring.readers_open == 0 {
                return Err(Errno::ENXIO);
            }
            if readable {
                ring.readers_open += 1;
                ring.write_gen = ring.write_gen.wrapping_add(1);
                ring.writers.wake_all(PollEvents::all());
            }
            if writable {
                ring.writers_open += 1;
                ring.had_writer = true;
                ring.read_gen = ring.read_gen.wrapping_add(1);
                ring.readers.wake_all(PollEvents::all());
            }
        }
        crate::task::wake_poll_waiters();
        if !nonblock && !(readable && writable) {
            loop {
                let ring = buffer.lock();
                let peer_ready = if readable {
                    ring.writers_open > 0 || ring.had_writer
                } else {
                    ring.readers_open > 0
                };
                if peer_ready {
                    break;
                }
                let queue = if readable {
                    &ring.readers
                } else {
                    &ring.writers
                };
                let token = register_event(queue);
                drop(ring);
                if let Err(error) = park_registered(alloc::vec![token], None) {
                    let mut ring = buffer.lock();
                    if readable {
                        ring.readers_open -= 1;
                    }
                    if writable {
                        ring.writers_open -= 1;
                    }
                    return Err(error);
                }
            }
        }
        let mask = pipe_status_mask(writable) | OpenFlags::NOATIME.bits();
        Ok(Arc::new(Self {
            ino: 0, // NamedFifoFile reports the filesystem inode.
            readable,
            writable,
            flags: AtomicU32::new(status_flags & mask),
            buffer,
        }))
    }

    pub fn pipe_size(&self) -> usize {
        self.buffer.lock().arr.len()
    }

    pub fn available_read_bytes(&self) -> usize {
        self.buffer.lock().available_read()
    }

    pub fn set_pipe_size(&self, requested: usize, privileged: bool) -> SysResult {
        if requested > i32::MAX as usize {
            return Err(Errno::EINVAL);
        }
        let rounded = requested.max(PIPE_BUF).next_power_of_two();
        if !privileged && rounded > MAX_PIPE_SZ {
            return Err(Errno::EPERM); // EPERM
        }
        if rounded > 4 * 1024 * 1024 {
            return Err(Errno::ENOMEM); // ENOMEM cap to protect kernel heap
        }
        let mut ring = self.buffer.lock();
        let avail = ring.available_read();
        if rounded < avail {
            return Err(Errno::EBUSY); // EBUSY
        }
        if rounded != ring.arr.len() {
            let mut next = alloc::vec![0u8; rounded].into_boxed_slice();
            if avail > 0 {
                let cap = ring.arr.len();
                let first = avail.min(cap - ring.head);
                next[..first].copy_from_slice(&ring.arr[ring.head..ring.head + first]);
                if avail > first {
                    next[first..avail].copy_from_slice(&ring.arr[..avail - first]);
                }
            }
            ring.arr = next;
            ring.head = 0;
            ring.tail = avail % rounded;
            ring.status = if avail == 0 {
                RingBufferStatus::Empty
            } else if avail == rounded {
                RingBufferStatus::Full
            } else {
                RingBufferStatus::Normal
            };
            ring.writers.wake_all(PollEvents::all());
        }
        Ok(rounded)
    }

    /// Move bytes under both pipe borrows. Release them before waiting.
    pub fn splice_to(&self, output: &Pipe, scratch: &mut [u8], force_nonblock: bool) -> isize {
        let nonblock = force_nonblock
            || (self.flags.load(Ordering::Relaxed) | output.flags.load(Ordering::Relaxed))
                & O_NONBLOCK != 0;
        loop {
            let (mut input_ring, mut output_ring) =
                if Arc::as_ptr(&self.buffer) < Arc::as_ptr(&output.buffer) {
                    let input = self.buffer.lock();
                    let output = output.buffer.lock();
                    (input, output)
                } else {
                    let output = output.buffer.lock();
                    let input = self.buffer.lock();
                    (input, output)
                };
            let available = input_ring.available_read();
            let waiters = if available == 0 {
                if input_ring.all_write_ends_closed() {
                    return 0;
                }
                &input_ring.readers
            } else if output_ring.all_read_ends_closed() {
                drop(output_ring);
                drop(input_ring);
                crate::syscall::signal::queue_current(13);
                return Errno::EPIPE.as_neg_isize();
            } else {
                let count = available.min(output_ring.available_write()).min(scratch.len());
                if count > 0 {
                    input_ring.copy_head(&mut scratch[..count]);
                    output_ring.append_bytes(&scratch[..count]);
                    input_ring.consume_head(count);
                    drop(output_ring);
                    drop(input_ring);
                    crate::task::wake_poll_waiters();
                    return count as isize;
                }
                &output_ring.writers
            };
            if nonblock {
                return Errno::EAGAIN.as_neg_isize();
            }
            let token = register_event(waiters);
            drop(output_ring);
            drop(input_ring);
            if let Err(error) = park_registered(alloc::vec![token], None) {
                return error.as_neg_isize();
            }
        }
    }

    /// Complete a peek followed by a synchronous write to a regular file.
    pub fn consume_kernel(&self, count: usize) {
        self.buffer.lock().consume_head(count);
        crate::task::wake_poll_waiters();
    }

    /// Read from a synchronous file only after the pipe can accept the bytes.
    pub fn splice_from_file(
        &self,
        scratch: &mut [u8],
        force_nonblock: bool,
        read: impl FnOnce(&mut [u8]) -> isize,
    ) -> isize {
        let nonblock = force_nonblock || self.flags.load(Ordering::Relaxed) & O_NONBLOCK != 0;
        loop {
            let ring = self.buffer.lock();
            if ring.all_read_ends_closed() {
                drop(ring);
                crate::syscall::signal::queue_current(13);
                return Errno::EPIPE.as_neg_isize();
            }
            let count = ring.available_write().min(scratch.len());
            if count > 0 {
                drop(ring);
                // Synchronous file I/O retains the kernel lock, so the pipe still has room.
                let copied = read(&mut scratch[..count]);
                if copied > 0 {
                    self.buffer.lock().append_bytes(&scratch[..copied as usize]);
                    crate::task::wake_poll_waiters();
                }
                return copied;
            }
            if nonblock {
                return Errno::EAGAIN.as_neg_isize();
            }
            let token = register_event(&ring.writers);
            drop(ring);
            if let Err(error) = park_registered(alloc::vec![token], None) {
                return error.as_neg_isize();
            }
        }
    }

    pub fn peek_kernel(&self, dst: &mut [u8], force_nonblock: bool) -> isize {
        if !self.readable {
            return Errno::EBADF.as_neg_isize();
        }
        if dst.is_empty() {
            return 0;
        }
        let nonblock = force_nonblock || self.flags.load(Ordering::Relaxed) & O_NONBLOCK != 0;
        loop {
            let ring = self.buffer.lock();
            let avail = ring.available_read();
            if avail > 0 {
                let n = avail.min(dst.len());
                ring.copy_head(&mut dst[..n]);
                return n as isize;
            }
            if ring.all_write_ends_closed() {
                return 0;
            }
            if nonblock {
                return Errno::EAGAIN.as_neg_isize();
            }
            let token = register_event(&ring.readers);
            drop(ring);
            if let Err(error) = park_registered(alloc::vec![token], None) {
                return error.as_neg_isize();
            }
        }
    }

    pub fn write_kernel(&self, src: &[u8], force_nonblock: bool) -> isize {
        self.write_bytes(src, force_nonblock)
            .map_or_else(Errno::as_neg_isize, |count| count as isize)
    }

    fn write_bytes(&self, src: &[u8], force_nonblock: bool) -> SysResult<usize> {
        if !self.writable {
            return Err(Errno::EBADF);
        }
        if src.is_empty() {
            let ring = self.buffer.lock();
            if ring.all_read_ends_closed() {
                drop(ring);
                crate::syscall::signal::queue_current(13);
                return Err(Errno::EPIPE);
            }
            return Ok(0);
        }
        let nonblock = force_nonblock || self.flags.load(Ordering::Relaxed) & O_NONBLOCK != 0;
        let atomic = src.len() <= PIPE_BUF;
        let mut written = 0usize;
        while written < src.len() {
            let mut ring = self.buffer.lock();
            if ring.all_read_ends_closed() {
                drop(ring);
                crate::syscall::signal::queue_current(13);
                return if written == 0 { Err(Errno::EPIPE) } else { Ok(written) };
            }
            let avail = ring.available_write();
            let rem = src.len() - written;
            if avail == 0 || (atomic && avail < rem) {
                if nonblock {
                    return if written == 0 { Err(Errno::EAGAIN) } else { Ok(written) };
                }
                let token = register_event(&ring.writers);
                drop(ring);
                if let Err(error) = park_registered(alloc::vec![token], None) {
                    return if written == 0 { Err(error) } else { Ok(written) };
                }
                continue;
            }
            let n = avail.min(rem);
            ring.append_bytes(&src[written..written + n]);
            written += n;
            drop(ring);
            crate::task::wake_poll_waiters();
        }
        Ok(written)
    }

    pub fn same_buffer(&self, other: &Pipe) -> bool {
        Arc::ptr_eq(&self.buffer, &other.buffer)
    }
}

fn pipe_status_mask(writable: bool) -> u32 {
    O_NONBLOCK | if writable { O_DIRECT } else { 0 }
}

/// 默认环形缓冲大小 16KB（>= PIPE_BUF 4KB，且在 pipe06 打开 512 对管道时仅占 8MB 内核堆）。
const RING_BUFFER_SIZE: usize = DEFAULT_PIPE_SZ;

#[derive(Copy, Clone, PartialEq)]
enum RingBufferStatus {
    Full,
    Empty,
    Normal,
}

pub struct PipeRingBuffer {
    arr: alloc::boxed::Box<[u8]>,
    head: usize,
    tail: usize,
    status: RingBufferStatus,
    readers_open: usize,
    writers_open: usize,
    had_writer: bool,
    readers: HxWaitQueue,
    writers: HxWaitQueue,
    read_gen: u64,
    write_gen: u64,
}

impl PipeRingBuffer {
    pub fn new() -> Self {
        Self::with_counts(1, 1, true)
    }

    pub fn new_fifo() -> Self {
        Self::with_counts(0, 0, false)
    }

    fn with_counts(readers_open: usize, writers_open: usize, had_writer: bool) -> Self {
        Self {
            arr: alloc::vec![0u8; RING_BUFFER_SIZE].into_boxed_slice(),
            head: 0,
            tail: 0,
            status: RingBufferStatus::Empty,
            readers_open,
            writers_open,
            had_writer,
            readers: HxWaitQueue::new(),
            writers: HxWaitQueue::new(),
            read_gen: 0,
            write_gen: u64::from(readers_open > 0),
        }
    }

    fn copy_head(&self, dst: &mut [u8]) {
        let first = dst.len().min(self.arr.len() - self.head);
        let (head, rest) = dst.split_at_mut(first);
        head.copy_from_slice(&self.arr[self.head..self.head + first]);
        rest.copy_from_slice(&self.arr[..rest.len()]);
    }

    fn consume_head(&mut self, count: usize) {
        debug_assert!(count <= self.available_read());
        self.head = (self.head + count) % self.arr.len();
        self.status = if self.head == self.tail {
            RingBufferStatus::Empty
        } else {
            RingBufferStatus::Normal
        };
        self.write_gen = self.write_gen.wrapping_add(1);
        self.writers.wake_all(PollEvents::all());
    }

    fn append_bytes(&mut self, src: &[u8]) {
        let cap = self.arr.len();
        let first = src.len().min(cap - self.tail);
        self.arr[self.tail..self.tail + first].copy_from_slice(&src[..first]);
        self.arr[..src.len() - first].copy_from_slice(&src[first..]);
        self.tail = (self.tail + src.len()) % cap;
        self.status = if self.tail == self.head {
            RingBufferStatus::Full
        } else {
            RingBufferStatus::Normal
        };
        self.read_gen = self.read_gen.wrapping_add(1);
        self.readers.wake_all(PollEvents::all());
    }

    pub fn available_read(&self) -> usize {
        if self.status == RingBufferStatus::Empty {
            0
        } else if self.tail > self.head {
            self.tail - self.head
        } else {
            self.tail + self.arr.len() - self.head
        }
    }
    pub fn available_write(&self) -> usize {
        if self.status == RingBufferStatus::Full {
            0
        } else {
            self.arr.len() - self.available_read()
        }
    }
    pub fn all_write_ends_closed(&self) -> bool {
        self.had_writer && self.writers_open == 0
    }
    fn all_read_ends_closed(&self) -> bool {
        self.readers_open == 0
    }
}

/// Return (read_end, write_end)
pub fn make_pipe_with_flags(flags: u32) -> (Arc<Pipe>, Arc<Pipe>) {
    let buffer = Arc::new(IrqSpinLock::new_leveled(PipeRingBuffer::new(), 5, "Pipe"));
    let ino = NEXT_PIPE_INODE.fetch_add(1, Ordering::Relaxed);
    let read_end = Arc::new(Pipe {
        ino,
        readable: true,
        writable: false,
        flags: AtomicU32::new(flags & O_NONBLOCK),
        buffer: buffer.clone(),
    });
    let write_end = Arc::new(Pipe {
        ino,
        readable: false,
        writable: true,
        flags: AtomicU32::new(flags & (O_NONBLOCK | O_DIRECT)),
        buffer,
    });
    (read_end, write_end)
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let mut ring = self.buffer.lock();
        if self.readable {
            ring.readers_open = ring.readers_open.saturating_sub(1);
            ring.write_gen = ring.write_gen.wrapping_add(1);
            ring.writers.wake_all(PollEvents::all());
        }
        if self.writable {
            ring.writers_open = ring.writers_open.saturating_sub(1);
            ring.read_gen = ring.read_gen.wrapping_add(1);
            ring.readers.wake_all(PollEvents::all());
        }
        drop(ring);
        crate::task::wake_poll_waiters();
    }
}

impl hx_sync::Pollable for Pipe {
    fn poll(
        &self,
        events: hx_sync::PollEvents,
        waiter: Option<(
            &Arc<dyn hx_sync::WakeCallback>,
            &mut alloc::vec::Vec<hx_sync::WaitToken>,
        )>,
    ) -> hx_sync::PollEvents {
        let ring = self.buffer.lock();
        if let Some((callback, tokens)) = waiter {
            if self.readable {
                tokens.push(ring.readers.register_callback(events, Arc::clone(callback)));
            }
            if self.writable {
                tokens.push(ring.writers.register_callback(events, Arc::clone(callback)));
            }
        }
        let mut ev = hx_sync::PollEvents::empty();
        if self.readable {
            if ring.available_read() != 0 {
                ev |= hx_sync::PollEvents::IN;
            }
            if ring.all_write_ends_closed() {
                ev |= hx_sync::PollEvents::HUP;
            }
        }
        if self.writable {
            if ring.available_write() != 0 {
                ev |= hx_sync::PollEvents::OUT;
            }
            if ring.all_read_ends_closed() {
                ev |= hx_sync::PollEvents::ERR;
            }
        }
        let mask = events
            | hx_sync::PollEvents::ERR
            | hx_sync::PollEvents::HUP
            | hx_sync::PollEvents::NVAL;
        ev & mask
    }

    fn poll_generations(&self) -> (u64, u64) {
        let ring = self.buffer.lock();
        (ring.read_gen, ring.write_gen)
    }
}

impl OpenFile for Pipe {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn pollable(&self) -> Option<&dyn hx_sync::Pollable> {
        Some(self)
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(InodeMeta::new(self.ino, *PIPE_DEVICE, FileType::Fifo, 0o600))
    }

    fn io_buffering(&self) -> IoBuffering {
        IoBuffering::Buffered
    }

    fn flags(&self) -> OpenFlags {
        let access = match (self.readable, self.writable) {
            (true, true) => OpenFlags::RDWR,
            (false, true) => OpenFlags::WRONLY,
            _ => OpenFlags::RDONLY,
        };
        access | OpenFlags::from_bits_retain(self.flags.load(Ordering::Relaxed))
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        let mutable = pipe_status_mask(self.writable);
        let _ = self.flags.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
            Some((old & !mutable) | (flags.bits() & mutable))
        });
        Ok(())
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        if !self.readable {
            return Err(Errno::EBADF);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let nonblock = self.flags().contains(OpenFlags::NONBLOCK);
        loop {
            let mut ring = self.buffer.lock();
            let count = ring.available_read().min(buf.len());
            if count > 0 {
                ring.copy_head(&mut buf[..count]);
                ring.consume_head(count);
                drop(ring);
                crate::task::wake_poll_waiters();
                return Ok(count);
            }
            if ring.all_write_ends_closed() {
                return Ok(0);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            let token = register_event(&ring.readers);
            drop(ring);
            park_registered(alloc::vec![token], None)?;
        }
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        self.write_bytes(buf, false)
    }
}

struct NamedFifoFile {
    pipe: Arc<Pipe>,
    node: Arc<FifoNode>,
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
}

pub(super) fn open_named_fifo(
    fifo: Arc<FifoNode>,
    inode: Arc<dyn Inode>,
    dentry: Option<Arc<Dentry>>,
    flags: OpenFlags,
) -> SysResult<Arc<dyn OpenFile>> {
    let (readable, writable) = flags.read_write()?;
    let pipe = Pipe::open_fifo(fifo.buffer.clone(), readable, writable, flags.bits())?;
    Ok(Arc::new(NamedFifoFile { pipe, node: fifo, inode, dentry }))
}

impl OpenFile for NamedFifoFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }

    fn pollable(&self) -> Option<&dyn hx_sync::Pollable> {
        self.pipe.pollable()
    }

    fn io_buffering(&self) -> IoBuffering {
        self.pipe.io_buffering()
    }

    fn flags(&self) -> OpenFlags {
        self.pipe.flags()
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        self.pipe.set_flags(flags)
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        if !self.flags().contains(OpenFlags::NOATIME) {
            self.node.times.lock().0 = overlay::now_ts();
        }
        self.pipe.read(buf)
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        let count = self.pipe.write(buf)?;
        if count > 0 {
            let timestamp = overlay::now_ts();
            let mut times = self.node.times.lock();
            times.1 = timestamp;
            times.2 = timestamp;
        }
        Ok(count)
    }
}

/// Returns the underlying pipe for anonymous pipes and named FIFO descriptors.
pub fn as_pipe(file: &dyn OpenFile) -> Option<&Pipe> {
    file.as_any().downcast_ref::<Pipe>().or_else(|| {
        file.as_any().downcast_ref::<NamedFifoFile>().map(|fifo| fifo.pipe.as_ref())
    })
}
