#[cfg(feature = "lockdep")]
use crate::lockdep::{self, Class, Kind};

use core::cell::UnsafeCell;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::IrqGuard;

/// Interrupt-masking spinlock (`docs/ARCHITECTURE.md` §3.2).
///
/// Masks local CPU interrupts on acquisition (tracking per-CPU nesting depth via [`IrqGuard`])
/// and restores the outer interrupt state only after the lock is released and the outermost
/// guard on the current CPU drops.
pub struct IrqSpinLock<T: ?Sized> {
    locked: AtomicBool,
    #[cfg(feature = "lockdep")]
    class: Class,
    data: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for IrqSpinLock<T> {}
unsafe impl<T: ?Sized + Send> Sync for IrqSpinLock<T> {}

/// RAII guard returned by [`IrqSpinLock::lock`] and [`IrqSpinLock::try_lock`].
///
/// `!Send` because holding a local-IRQ-disabling spinlock across CPU migration is illegal.
pub struct IrqSpinGuard<'a, T: ?Sized> {
    lock: &'a IrqSpinLock<T>,
    #[cfg(feature = "lockdep")]
    tracked: bool,
    _irq: IrqGuard,
}

unsafe impl<T: ?Sized + Sync> Sync for IrqSpinGuard<'_, T> {}

impl<T> IrqSpinLock<T> {
    /// Creates a new unlocked `IrqSpinLock` wrapping `val`.
    #[inline]
    pub const fn new(val: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            #[cfg(feature = "lockdep")]
            class: Class::unlevelled("IrqSpinLock"),
            data: UnsafeCell::new(val),
        }
    }

    /// Creates a lock annotated with its architectural level and diagnostic name.
    #[inline]
    pub const fn new_leveled(val: T, level: u8, name: &'static str) -> Self {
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

    /// Consumes the lock and returns the underlying value.
    #[inline]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> IrqSpinLock<T> {
    #[cfg(feature = "lockdep")]
    fn lock_id(&self) -> usize {
        self as *const Self as *const () as usize
    }

    /// Masks local interrupts and spins until the lock is acquired.
    ///
    /// When contended, temporarily drops `IrqGuard` during the read-only backoff spin
    /// so pending IPIs / timer interrupts can be serviced if interrupts were enabled
    /// prior to this call, preventing cross-CPU shootdown livelock.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn lock(&self) -> IrqSpinGuard<'_, T> {
        loop {
            let irq = IrqGuard::new();
            #[cfg(feature = "lockdep")]
            lockdep::check(self.lock_id(), self.class, Kind::IrqSpin, true);
            if self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                #[cfg(feature = "lockdep")]
                lockdep::acquired(self.lock_id(), self.class, Kind::IrqSpin);
                return IrqSpinGuard {
                    #[cfg(feature = "lockdep")]
                    tracked: true,
                    lock: self,
                    _irq: irq,
                };
            }
            drop(irq);
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    /// Attempts to acquire the lock without spinning.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn try_lock(&self) -> Option<IrqSpinGuard<'_, T>> {
        let irq = IrqGuard::new();
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            #[allow(unused_mut)]
            let mut guard = IrqSpinGuard {
                #[cfg(feature = "lockdep")]
                tracked: false,
                lock: self,
                _irq: irq,
            };
            #[cfg(feature = "lockdep")]
            {
                lockdep::check(self.lock_id(), self.class, Kind::IrqSpin, false);
                lockdep::acquired(self.lock_id(), self.class, Kind::IrqSpin);
                guard.tracked = true;
            }
            Some(guard)
        } else {
            None
        }
    }

    /// Returns `true` if the lock is currently held.
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }

    /// Zero-overhead mutable access when holding `&mut self`.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: Default> Default for IrqSpinLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for IrqSpinLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("IrqSpinLock");
        match self.try_lock() {
            Some(guard) => d.field("data", &&*guard),
            None => d.field("data", &format_args!("<locked>")),
        };
        d.finish()
    }
}

impl<T: ?Sized> Deref for IrqSpinGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T: ?Sized> DerefMut for IrqSpinGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T: ?Sized> Drop for IrqSpinGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "lockdep")]
        if self.tracked {
            lockdep::released(self.lock.lock_id());
        }
        // Unlock BEFORE `_irq` field drops so the lock is released prior to re-enabling IRQs.
        self.lock.locked.store(false, Ordering::Release);
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for IrqSpinGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_mock::{mock_irq_enabled, reset_mock_irq_stats, set_mock_cpu_id};
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use std::thread;

    #[test]
    fn nested_spinlocks_manage_irq_correctly() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        set_mock_cpu_id(0);
        reset_mock_irq_stats(true);

        let l1 = IrqSpinLock::new(10usize);
        let l2 = IrqSpinLock::new(20usize);

        let mut g1 = l1.lock();
        assert!(!mock_irq_enabled());
        assert!(l1.try_lock().is_none());

        let mut g2 = l2.lock();
        assert!(!mock_irq_enabled());
        *g1 += *g2;
        *g2 = 5;
        drop(g2);
        assert!(!mock_irq_enabled());

        drop(g1);
        assert!(mock_irq_enabled());
        assert_eq!(*l1.lock(), 30);
        assert_eq!(*l2.lock(), 5);
    }

    #[test]
    fn multithreaded_contention_preserves_invariants() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        let shared = Arc::new(IrqSpinLock::new(0usize));
        let mut handles = Vec::new();
        for tid in 0..6 {
            let lock = Arc::clone(&shared);
            handles.push(thread::spawn(move || {
                set_mock_cpu_id(tid);
                reset_mock_irq_stats(true);
                for _ in 0..4_000 {
                    let mut guard = lock.lock();
                    *guard += 1;
                }
                assert!(mock_irq_enabled());
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(*shared.lock(), 24_000);
    }
}
