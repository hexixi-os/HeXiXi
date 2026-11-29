//! Synchronization objects for the rCore teaching syscall ABI.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use hx_sync::{PollEvents, WaitQueue};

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

    pub fn lock(&self) {
        let acquire = || {
            self.locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        };
        if let Some(waiters) = &self.waiters {
            waiters.wait_until_uninterruptible(acquire);
        } else {
            while !acquire() {
                crate::task::suspend_current_and_run_next();
            }
        }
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

    pub fn wait(&self, mutex: &Mutex) {
        let sequence = self.sequence.load(Ordering::Acquire);
        mutex.unlock();
        self.waiters.wait_until_uninterruptible(|| {
            self.sequence.load(Ordering::Acquire) != sequence
        });
        mutex.lock();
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

    pub fn down(&self) {
        self.waiters.wait_until_uninterruptible(|| {
            self.available
                .fetch_update(Ordering::Acquire, Ordering::Relaxed, |count| count.checked_sub(1))
                .is_ok()
        });
    }
}
