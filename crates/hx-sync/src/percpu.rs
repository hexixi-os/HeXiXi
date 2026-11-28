use core::fmt;
use core::ops::{Deref, DerefMut};

use crate::hooks;
use crate::IrqGuard;

/// Maximum number of logical CPUs (harts) supported by static per-CPU arrays.
pub const MAX_CPUS: usize = 8;

/// Cacheline-aligned wrapper (`64 B`) that eliminates false sharing across harts.
#[repr(align(64))]
#[derive(Clone, Copy, Default)]
pub struct CachePadded<T> {
    value: T,
}

impl<T> CachePadded<T> {
    #[inline]
    pub const fn new(value: T) -> Self {
        Self { value }
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.value
    }
}

impl<T> Deref for CachePadded<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T> DerefMut for CachePadded<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for CachePadded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

/// Per-CPU storage indexed by `cpu_id()` with 64-byte cacheline alignment per slot.
#[repr(align(64))]
pub struct PerCpu<T> {
    slots: [CachePadded<T>; MAX_CPUS],
}

impl<T> PerCpu<T> {
    /// Constructs a `PerCpu<T>` from an explicit array of `MAX_CPUS` cache-padded slots.
    #[inline]
    pub const fn from_slots(slots: [CachePadded<T>; MAX_CPUS]) -> Self {
        Self { slots }
    }

    /// Constructs a `PerCpu<T>` by invoking `init(cpu_id)` for each CPU `0..MAX_CPUS`.
    pub fn new_with<F>(mut init: F) -> Self
    where
        F: FnMut(usize) -> T,
    {
        Self {
            slots: [
                CachePadded::new(init(0)),
                CachePadded::new(init(1)),
                CachePadded::new(init(2)),
                CachePadded::new(init(3)),
                CachePadded::new(init(4)),
                CachePadded::new(init(5)),
                CachePadded::new(init(6)),
                CachePadded::new(init(7)),
            ],
        }
    }

    /// Constructs a `PerCpu<T>` initialized with `T::default()` on every CPU.
    pub fn new_default() -> Self
    where
        T: Default,
    {
        Self::new_with(|_| T::default())
    }

    /// Returns a shared reference to the slot of `cpu_id`.
    ///
    /// # Panics
    /// Panics if `cpu_id >= MAX_CPUS`.
    #[inline]
    pub fn get(&self, cpu_id: usize) -> &T {
        &self.slots[cpu_id].value
    }

    /// Checked variant of [`PerCpu::get`].
    #[inline]
    pub fn try_get(&self, cpu_id: usize) -> Option<&T> {
        self.slots.get(cpu_id).map(|slot| &slot.value)
    }

    /// Returns a reference to the current CPU's slot.
    ///
    /// Callers in preemptible contexts should prefer [`PerCpu::with_current`] so local
    /// interrupts stay masked while accessing the per-CPU slot.
    #[inline]
    pub fn current(&self) -> &T {
        self.get(hooks::cpu_id())
    }

    /// Masks local CPU interrupts for the duration of `f` and passes the current CPU's slot.
    #[inline]
    pub fn with_current<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let _irq = IrqGuard::new();
        f(self.current())
    }
}

impl<T: Default> Default for PerCpu<T> {
    fn default() -> Self {
        Self::new_default()
    }
}

impl<T: fmt::Debug> fmt::Debug for PerCpu<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PerCpu")
            .field("slots", &self.slots)
            .finish()
    }
}

/// Const-initializes a `PerCpu<T>` in static memory by repeating `$init` across all 8 CPU slots.
#[macro_export]
macro_rules! per_cpu_const {
    ($init:expr) => {
        $crate::PerCpu::from_slots([
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
            $crate::CachePadded::new($init),
        ])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_mock::set_mock_cpu_id;
    use core::mem::{align_of, size_of};
    use core::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTERS: PerCpu<AtomicUsize> = per_cpu_const!(AtomicUsize::new(0));

    #[test]
    fn per_cpu_alignment_and_slot_separation() {
        assert_eq!(align_of::<CachePadded<u8>>(), 64);
        assert_eq!(size_of::<CachePadded<u8>>(), 64);
        assert_eq!(align_of::<PerCpu<u64>>(), 64);

        let per_cpu: PerCpu<u64> = PerCpu::new_with(|cpu| cpu as u64 * 10);
        for cpu in 0..MAX_CPUS {
            assert_eq!(*per_cpu.get(cpu), cpu as u64 * 10);
            if cpu + 1 < MAX_CPUS {
                let addr_a = per_cpu.get(cpu) as *const u64 as usize;
                let addr_b = per_cpu.get(cpu + 1) as *const u64 as usize;
                assert!(
                    addr_b - addr_a >= 64,
                    "adjacent per-CPU slots must be >= 64B apart"
                );
            }
        }
        assert!(per_cpu.try_get(MAX_CPUS).is_none());
    }

    #[test]
    fn per_cpu_current_indexes_active_cpu() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        set_mock_cpu_id(3);
        TEST_COUNTERS.with_current(|slot| {
            slot.store(42, Ordering::SeqCst);
        });
        assert_eq!(TEST_COUNTERS.get(3).load(Ordering::SeqCst), 42);
        assert_eq!(TEST_COUNTERS.get(0).load(Ordering::SeqCst), 0);
    }
}
