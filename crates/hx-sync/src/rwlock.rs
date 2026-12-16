#[cfg(feature = "lockdep")]
use crate::lockdep::{self, Class, Kind};

use core::cell::UnsafeCell;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::IrqGuard;

const WRITER_BIT: usize = 1 << (usize::BITS - 1);

/// Writer-preferring, interrupt-masking reader-writer spinlock (`docs/ARCHITECTURE.md` §3.2).
///
/// Suitable for read-heavy structures such as `AddressSpace` VMA lookup, mount tables,
/// and `Cred` inspection while masking local interrupts for the duration of the guard.
pub struct RwSpinLock<T: ?Sized> {
    state: AtomicUsize,
    writers_waiting: AtomicUsize,
    #[cfg(feature = "lockdep")]
    class: Class,
    data: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for RwSpinLock<T> {}
unsafe impl<T: ?Sized + Send + Sync> Sync for RwSpinLock<T> {}

pub struct RwSpinReadGuard<'a, T: ?Sized> {
    lock: &'a RwSpinLock<T>,
    #[cfg(feature = "lockdep")]
    tracked: bool,
    _irq: IrqGuard,
}

unsafe impl<T: ?Sized + Sync> Sync for RwSpinReadGuard<'_, T> {}

pub struct RwSpinWriteGuard<'a, T: ?Sized> {
    lock: &'a RwSpinLock<T>,
    #[cfg(feature = "lockdep")]
    tracked: bool,
    _irq: IrqGuard,
}

unsafe impl<T: ?Sized + Sync> Sync for RwSpinWriteGuard<'_, T> {}

struct WaitingWriterGuard<'a>(&'a AtomicUsize);

impl Drop for WaitingWriterGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl<T> RwSpinLock<T> {
    #[inline]
    pub const fn new(val: T) -> Self {
        Self {
            state: AtomicUsize::new(0),
            writers_waiting: AtomicUsize::new(0),
            #[cfg(feature = "lockdep")]
            class: Class::unlevelled("RwSpinLock"),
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

    #[inline]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> RwSpinLock<T> {
    #[cfg(feature = "lockdep")]
    fn lock_id(&self) -> usize {
        self as *const Self as *const () as usize
    }

    /// Acquires a shared read guard, yielding priority to any waiting writer.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn read(&self) -> RwSpinReadGuard<'_, T> {
        loop {
            if let Some(guard) = self.read_once(true) {
                return guard;
            }
            while (self.state.load(Ordering::Relaxed) & WRITER_BIT) != 0
                || self.writers_waiting.load(Ordering::Relaxed) != 0
            {
                core::hint::spin_loop();
            }
        }
    }

    /// Attempts to acquire a shared read guard without spinning.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn try_read(&self) -> Option<RwSpinReadGuard<'_, T>> {
        self.read_once(false)
    }

    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    fn read_once(&self, blocking: bool) -> Option<RwSpinReadGuard<'_, T>> {
        let irq = IrqGuard::new();
        #[cfg(feature = "lockdep")]
        if blocking {
            lockdep::check(self.lock_id(), self.class, Kind::RwSpin, true);
        }
        #[cfg(not(feature = "lockdep"))]
        let _ = blocking;
        let mut cur = self.state.load(Ordering::Relaxed);
        loop {
            if (cur & WRITER_BIT) != 0 || self.writers_waiting.load(Ordering::Acquire) != 0 {
                return None;
            }
            debug_assert!(cur < WRITER_BIT - 1, "RwSpinLock reader count overflow");
            match self.state.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    #[allow(unused_mut)]
                    let mut guard = RwSpinReadGuard {
                        #[cfg(feature = "lockdep")]
                        tracked: false,
                        lock: self,
                        _irq: irq,
                    };
                    #[cfg(feature = "lockdep")]
                    {
                        if !blocking {
                            lockdep::check(self.lock_id(), self.class, Kind::RwSpin, false);
                        }
                        lockdep::acquired(self.lock_id(), self.class, Kind::RwSpin);
                        guard.tracked = true;
                    }
                    return Some(guard);
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// Acquires an exclusive write guard.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn write(&self) -> RwSpinWriteGuard<'_, T> {
        self.writers_waiting.fetch_add(1, Ordering::Release);
        let _wait_guard = WaitingWriterGuard(&self.writers_waiting);
        loop {
            let irq = IrqGuard::new();
            #[cfg(feature = "lockdep")]
            lockdep::check(self.lock_id(), self.class, Kind::RwSpin, true);
            if self
                .state
                .compare_exchange_weak(0, WRITER_BIT, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                #[cfg(feature = "lockdep")]
                lockdep::acquired(self.lock_id(), self.class, Kind::RwSpin);
                return RwSpinWriteGuard {
                    #[cfg(feature = "lockdep")]
                    tracked: true,
                    lock: self,
                    _irq: irq,
                };
            }
            drop(irq);
            while self.state.load(Ordering::Relaxed) != 0 {
                core::hint::spin_loop();
            }
        }
    }

    /// Attempts to acquire an exclusive write guard without spinning.
    #[inline]
    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn try_write(&self) -> Option<RwSpinWriteGuard<'_, T>> {
        let irq = IrqGuard::new();
        if self
            .state
            .compare_exchange(0, WRITER_BIT, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            #[allow(unused_mut)]
            let mut guard = RwSpinWriteGuard {
                #[cfg(feature = "lockdep")]
                tracked: false,
                lock: self,
                _irq: irq,
            };
            #[cfg(feature = "lockdep")]
            {
                lockdep::check(self.lock_id(), self.class, Kind::RwSpin, false);
                lockdep::acquired(self.lock_id(), self.class, Kind::RwSpin);
                guard.tracked = true;
            }
            Some(guard)
        } else {
            None
        }
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: Default> Default for RwSpinLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwSpinLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("RwSpinLock");
        match self.try_read() {
            Some(guard) => d.field("data", &&*guard),
            None => d.field("data", &format_args!("<write-locked>")),
        };
        d.finish()
    }
}

impl<T: ?Sized> Deref for RwSpinReadGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T: ?Sized> Drop for RwSpinReadGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "lockdep")]
        if self.tracked {
            lockdep::released(self.lock.lock_id());
        }
        self.lock.state.fetch_sub(1, Ordering::Release);
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwSpinReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized> Deref for RwSpinWriteGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T: ?Sized> DerefMut for RwSpinWriteGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T: ?Sized> Drop for RwSpinWriteGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "lockdep")]
        if self.tracked {
            lockdep::released(self.lock.lock_id());
        }
        self.lock.state.store(0, Ordering::Release);
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwSpinWriteGuard<'_, T> {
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
    fn multiple_readers_and_exclusive_writer() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        set_mock_cpu_id(2);
        reset_mock_irq_stats(true);
        let rw = RwSpinLock::new(vec![1, 2, 3]);

        let r1 = rw.read();
        #[cfg(feature = "lockdep")]
        let other = RwSpinLock::new(vec![1, 2, 3]);
        #[cfg(feature = "lockdep")]
        let r2 = other.read();
        #[cfg(not(feature = "lockdep"))]
        let r2 = rw.read();
        assert_eq!(r1.len(), 3);
        assert_eq!(r2[1], 2);
        assert!(rw.try_write().is_none());
        assert!(!mock_irq_enabled());
        drop(r1);
        assert!(!mock_irq_enabled());
        drop(r2);
        assert!(mock_irq_enabled());

        let mut w = rw.write();
        assert!(rw.try_read().is_none());
        assert!(rw.try_write().is_none());
        w.push(4);
        drop(w);
        assert!(mock_irq_enabled());
        assert_eq!(rw.read().as_slice(), &[1, 2, 3, 4]);
    }

    #[test]
    fn concurrent_readers_and_writers_preserve_consistency() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        let rw = Arc::new(RwSpinLock::new((0usize, 0usize)));
        let mut handles = Vec::new();

        for tid in 0..4 {
            let lock = Arc::clone(&rw);
            handles.push(thread::spawn(move || {
                set_mock_cpu_id(tid);
                reset_mock_irq_stats(true);
                for _ in 0..2_000 {
                    let mut g = lock.write();
                    g.0 += 1;
                    g.1 = g.0 * 2;
                }
            }));
        }
        for tid in 4..8 {
            let lock = Arc::clone(&rw);
            handles.push(thread::spawn(move || {
                set_mock_cpu_id(tid);
                reset_mock_irq_stats(true);
                for _ in 0..4_000 {
                    let g = lock.read();
                    assert_eq!(g.1, g.0 * 2);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let final_val = *rw.read();
        assert_eq!(final_val, (8_000, 16_000));
    }
}
