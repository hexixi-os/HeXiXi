#[cfg(feature = "lockdep")]
use crate::lockdep::{self, Class, Kind};

use core::cell::UnsafeCell;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::SysResult;

#[cfg(not(feature = "lockdep"))]
use crate::current_irq_depth;
#[cfg(feature = "lockdep")]
use crate::IrqGuard;
use crate::{PollEvents, WaitQueue};

/// Sleeping mutex (`docs/ARCHITECTURE.md` §3.2 & §4 Levels 0~3).
///
/// Unlike `IrqSpinLock`, a thread contending on `SleepMutex` yields the CPU via
/// [`WaitQueue`] instead of busy-spinning with interrupts disabled, making it safe to
/// hold across multi-sector block I/O, VFS directory operations, and `PageCache` loads.
///
/// Blocking acquisition is a FIFO ticket lock: an arriving locker may not barge
/// ahead of an already-queued waiter. This matters for the Ext4 transaction
/// lock, where a background writeback loop would otherwise re-acquire the lock
/// immediately after releasing it and starve a woken foreground fsync.
pub struct SleepMutex<T: ?Sized> {
    /// Next ticket to issue. The owner holds `serving`; `next != serving` means
    /// the mutex is held or has waiters ahead.
    next_ticket: AtomicUsize,
    /// Ticket currently allowed to enter the critical section.
    serving: AtomicUsize,
    waiters: WaitQueue,
    #[cfg(feature = "lockdep")]
    class: Class,
    data: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for SleepMutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for SleepMutex<T> {}

pub struct SleepMutexGuard<'a, T: ?Sized> {
    mutex: &'a SleepMutex<T>,
}

impl<T> SleepMutex<T> {
    pub fn new(val: T) -> Self {
        Self {
            next_ticket: AtomicUsize::new(0),
            serving: AtomicUsize::new(0),
            waiters: WaitQueue::new(),
            #[cfg(feature = "lockdep")]
            class: Class::unlevelled("SleepMutex"),
            data: UnsafeCell::new(val),
        }
    }

    /// Creates a lock annotated with its architectural level and diagnostic name.
    #[inline]
    pub fn new_leveled(val: T, level: u8, name: &'static str) -> Self {
        #[cfg(feature = "lockdep")]
        {
            let mut lock = Self::new(val);
            lock.class = Class::new(level, name);
            lock
        }
        #[cfg(not(feature = "lockdep"))]
        {
            let _ = (level, name);
            Self::new(val)
        }
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> SleepMutex<T> {
    #[cfg(feature = "lockdep")]
    fn lock_id(&self) -> usize {
        self as *const Self as *const () as usize
    }

    /// Acquires the mutex, sleeping uninterruptibly while contended.
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn lock(&self) -> SleepMutexGuard<'_, T> {
        #[cfg(not(feature = "lockdep"))]
        debug_assert_eq!(
            current_irq_depth(),
            0,
            "ARCHITECTURE.md Redline 1 violation: cannot acquire SleepMutex while holding a spinlock"
        );
        #[cfg(feature = "lockdep")]
        {
            let _irq = IrqGuard::new();
            lockdep::check(self.lock_id(), self.class, Kind::Sleep, true);
        }
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        loop {
            if self.serving.load(Ordering::Acquire) == ticket {
                break;
            }
            self.waiters.wait_until_uninterruptible(|| {
                self.serving.load(Ordering::Acquire) == ticket
            });
        }
        #[cfg(feature = "lockdep")]
        {
            let _irq = IrqGuard::new();
            lockdep::acquired(self.lock_id(), self.class, Kind::Sleep);
        }
        SleepMutexGuard { mutex: self }
    }

    /// Acquires the mutex, returning `Err(Errno::EINTR)` if interrupted by a signal while waiting.
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn lock_interruptible(&self) -> SysResult<SleepMutexGuard<'_, T>> {
        #[cfg(not(feature = "lockdep"))]
        debug_assert_eq!(
            current_irq_depth(),
            0,
            "ARCHITECTURE.md Redline 1 violation: cannot acquire SleepMutex while holding a spinlock"
        );
        #[cfg(feature = "lockdep")]
        {
            let _irq = IrqGuard::new();
            lockdep::check(self.lock_id(), self.class, Kind::Sleep, true);
        }
        // Tickets cannot be abandoned without leaving a gap in the FIFO order.
        // If interrupted, remember it, wait until our turn, release the lock
        // and then report EINTR to the caller.
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let mut interrupted = false;
        while self.serving.load(Ordering::Acquire) != ticket {
            if !interrupted {
                match self
                    .waiters
                    .wait_until(None, || self.serving.load(Ordering::Acquire) == ticket)
                {
                    Ok(()) => {}
                    Err(_) => interrupted = true,
                }
            } else {
                self.waiters.wait_until_uninterruptible(|| {
                    self.serving.load(Ordering::Acquire) == ticket
                });
            }
        }
        #[cfg(feature = "lockdep")]
        {
            let _irq = IrqGuard::new();
            lockdep::acquired(self.lock_id(), self.class, Kind::Sleep);
        }
        let guard = SleepMutexGuard { mutex: self };
        if interrupted {
            drop(guard);
            return Err(hx_abi::Errno::EINTR);
        }
        Ok(guard)
    }

    /// Attempts to acquire the mutex without sleeping.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn try_lock(&self) -> Option<SleepMutexGuard<'_, T>> {
        #[cfg(feature = "lockdep")]
        let _irq = IrqGuard::new();
        #[cfg(feature = "lockdep")]
        lockdep::check(self.lock_id(), self.class, Kind::Sleep, false);
        let current = self.serving.load(Ordering::Acquire);
        if self.next_ticket.load(Ordering::Acquire) != current {
            return None;
        }
        self.next_ticket
            .compare_exchange(
                current,
                current.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()?;
        #[cfg(feature = "lockdep")]
        lockdep::acquired(self.lock_id(), self.class, Kind::Sleep);
        Some(SleepMutexGuard { mutex: self })
    }

    #[inline]
    pub fn is_locked(&self) -> bool {
        self.serving.load(Ordering::Acquire) != self.next_ticket.load(Ordering::Acquire)
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: Default> Default for SleepMutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for SleepMutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("SleepMutex");
        match self.try_lock() {
            Some(guard) => d.field("data", &&*guard),
            None => d.field("data", &format_args!("<locked>")),
        };
        d.finish()
    }
}

impl<T: ?Sized> Deref for SleepMutexGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T: ?Sized> DerefMut for SleepMutexGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T: ?Sized> Drop for SleepMutexGuard<'_, T> {
    fn drop(&mut self) {
        #[cfg(feature = "lockdep")]
        lockdep::released(self.mutex.lock_id());
        self.mutex.serving.fetch_add(1, Ordering::Release);
        // Waking every waiter is required: WaitQueue registration order is
        // not necessarily ticket order, and only the owner of the new
        // `serving` ticket may enter. Non-front waiters re-register on loop.
        self.mutex.waiters.wake_all(PollEvents::IN | PollEvents::OUT);
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for SleepMutexGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::current_irq_depth;
    use crate::hooks::test_mock::{reset_mock_irq_stats, set_mock_cpu_id, set_mock_interrupted};
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use std::thread;

    #[test]
    fn sleep_mutex_serializes_threads_without_disabling_irqs() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        let mtx = Arc::new(SleepMutex::new(0usize));
        let mut handles = Vec::new();

        for tid in 0..5 {
            let m = Arc::clone(&mtx);
            handles.push(thread::spawn(move || {
                set_mock_cpu_id(tid);
                reset_mock_irq_stats(true);
                set_mock_interrupted(false);
                for _ in 0..500 {
                    let mut guard = m.lock();
                    // Holding SleepMutex must NOT disable local CPU interrupts!
                    assert_eq!(current_irq_depth(), 0);
                    *guard += 1;
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(*mtx.lock(), 2_500);
    }
}
