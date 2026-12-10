//! Synchronization objects for the rCore teaching syscall ABI.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use crate::sync::{park_until_termination, register_event, HxWaitQueue as WaitQueue, PollEvents};
use hx_abi::{Errno, SysResult};

// Only user-owned teaching objects are cancellable. A real kernel mutex or
// device wait must finish its operation rather than discard a live guard.
fn wait_until(queue: &WaitQueue, mut ready: impl FnMut() -> bool) -> SysResult<()> {
    loop {
        let token = register_event(queue);
        if ready() {
            return Ok(());
        }
        park_until_termination(token)?;
    }
}

pub struct Mutex {
    locked: AtomicBool,
    waiters: Option<WaitQueue>,
}

impl Mutex {
    pub fn new(blocking: bool) -> Self {
        Self {
            locked: AtomicBool::new(false),
            waiters: blocking.then(WaitQueue::new),
        }
    }

    pub fn lock(&self) -> SysResult<()> {
        let acquire = || {
            self.locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        };
        if let Some(waiters) = &self.waiters {
            wait_until(waiters, acquire)?;
        } else {
            while !acquire() {
                if crate::syscall::signal::current_termination_pending() {
                    return Err(Errno::EINTR);
                }
                crate::task::suspend_current_and_run_next();
            }
        }
        Ok(())
    }

    pub fn unlock(&self) {
        let was_locked = self.locked.swap(false, Ordering::Release);
        if let Some(waiters) = &self.waiters {
            assert!(was_locked);
            waiters.wake_one(PollEvents::OUT);
        }
    }
}

pub struct Condvar {
    sequence: AtomicU64,
    waiters: WaitQueue,
}

impl Condvar {
    pub fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            waiters: WaitQueue::new(),
        }
    }

    pub fn signal(&self) {
        self.sequence.fetch_add(1, Ordering::Release);
        self.waiters.wake_one(PollEvents::IN);
    }

    pub fn wait(&self, mutex: &Mutex) -> SysResult<()> {
        let sequence = self.sequence.load(Ordering::Acquire);
        mutex.unlock();
        wait_until(&self.waiters, || self.sequence.load(Ordering::Acquire) != sequence)?;
        mutex.lock()
    }
}

pub struct Semaphore {
    available: AtomicUsize,
    waiters: WaitQueue,
}

impl Semaphore {
    pub fn new(count: usize) -> Self {
        Self {
            available: AtomicUsize::new(count),
            waiters: WaitQueue::new(),
        }
    }

    pub fn up(&self) {
        self.available.fetch_add(1, Ordering::Release);
        self.waiters.wake_one(PollEvents::IN);
    }

    pub fn down(&self) -> SysResult<()> {
        wait_until(&self.waiters, || {
            self.available
                .fetch_update(Ordering::Acquire, Ordering::Relaxed, |count| count.checked_sub(1))
                .is_ok()
        })
    }
}
