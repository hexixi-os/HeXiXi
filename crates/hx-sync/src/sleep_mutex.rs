use core::cell::UnsafeCell;
use core::fmt;
use core::ops::{Deref, DerefMut};
use hx_abi::SysResult;

use crate::{current_irq_depth, IrqSpinLock, PollEvents, WaitQueue};

/// Sleeping mutex (`docs/ARCHITECTURE.md` §3.2 & §4 Levels 0~3).
///
/// Unlike [`IrqSpinLock`], a thread contending on `SleepMutex` yields the CPU via
/// [`WaitQueue`] instead of busy-spinning with interrupts disabled, making it safe to
/// hold across multi-sector block I/O, VFS directory operations, and `PageCache` loads.
pub struct SleepMutex<T: ?Sized> {
    locked: IrqSpinLock<bool>,
    waiters: WaitQueue,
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
            locked: IrqSpinLock::new(false),
            waiters: WaitQueue::new(),
            data: UnsafeCell::new(val),
        }
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> SleepMutex<T> {
    #[inline]
    fn try_acquire_flag(&self) -> bool {
        let mut locked = self.locked.lock();
        if !*locked {
            *locked = true;
            true
        } else {
            false
        }
    }

    /// Acquires the mutex, sleeping uninterruptibly while contended.
    pub fn lock(&self) -> SleepMutexGuard<'_, T> {
        debug_assert_eq!(
            current_irq_depth(),
            0,
            "ARCHITECTURE.md Redline 1 violation: cannot acquire SleepMutex while holding a spinlock"
        );
        if !self.try_acquire_flag() {
            self.waiters
                .wait_until_uninterruptible(|| self.try_acquire_flag());
        }
        SleepMutexGuard { mutex: self }
    }

    /// Acquires the mutex, returning `Err(Errno::EINTR)` if interrupted by a signal while waiting.
    pub fn lock_interruptible(&self) -> SysResult<SleepMutexGuard<'_, T>> {
        debug_assert_eq!(
            current_irq_depth(),
            0,
            "ARCHITECTURE.md Redline 1 violation: cannot acquire SleepMutex while holding a spinlock"
        );
        if self.try_acquire_flag() {
            return Ok(SleepMutexGuard { mutex: self });
        }
        match self.waiters.wait_until(None, || self.try_acquire_flag()) {
            Ok(()) => Ok(SleepMutexGuard { mutex: self }),
            Err(err) => {
                // If we were woken via `wake_one` right as a signal arrived, pass the baton
                // so another queued waiter does not stall.
                if !self.is_locked() {
                    self.waiters.wake_one(PollEvents::IN | PollEvents::OUT);
                }
                Err(err)
            }
        }
    }

    /// Attempts to acquire the mutex without sleeping.
    #[inline]
    pub fn try_lock(&self) -> Option<SleepMutexGuard<'_, T>> {
        if self.try_acquire_flag() {
            Some(SleepMutexGuard { mutex: self })
        } else {
            None
        }
    }

    #[inline]
    pub fn is_locked(&self) -> bool {
        *self.locked.lock()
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
        *self.mutex.locked.lock() = false;
        self.mutex
            .waiters
            .wake_one(PollEvents::IN | PollEvents::OUT);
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
