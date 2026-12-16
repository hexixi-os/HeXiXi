//! Allocation-free checks for the architectural lock levels.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::{per_cpu_const, IrqGuard, PerCpu};

const MAX_HELD: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    IrqSpin,
    RwSpin,
    Sleep,
}

#[derive(Clone, Copy)]
pub(crate) struct Class {
    level: Option<u8>,
    name: &'static str,
}

impl Class {
    pub(crate) const fn unlevelled(name: &'static str) -> Self {
        Self { level: None, name }
    }

    pub(crate) const fn new(level: u8, name: &'static str) -> Self {
        assert!(level <= 7, "lockdep: lock level outside 0..=7");
        Self {
            level: Some(level),
            name,
        }
    }
}

#[derive(Clone, Copy)]
struct Held {
    id: usize,
    class: Class,
    kind: Kind,
}

/// A suspended task's locks. Lives on its kernel stack until the task resumes.
#[must_use]
pub struct SavedLocks {
    entries: [Held; MAX_HELD],
    len: usize,
}

impl SavedLocks {
    const fn new() -> Self {
        Self {
            entries: [Held {
                id: 0,
                class: Class::unlevelled(""),
                kind: Kind::Sleep,
            }; MAX_HELD],
            len: 0,
        }
    }

    fn held(&self) -> &[Held] {
        &self.entries[..self.len]
    }
}

struct CpuState {
    held: SavedLocks,
    irq_depth: usize,
}

struct Local {
    busy: AtomicBool,
    state: UnsafeCell<CpuState>,
}

// The raw flag serializes access even when host CPU hooks share an ID.
// Kernel callers also mask local IRQs to prevent reentry on the same CPU.
unsafe impl Sync for Local {}

static STATE: PerCpu<Local> = per_cpu_const!(Local {
    busy: AtomicBool::new(false),
    state: UnsafeCell::new(CpuState {
        held: SavedLocks::new(),
        irq_depth: 0,
    }),
});

struct StateGuard<'a>(&'a AtomicBool);

impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn with_state<R>(f: impl FnOnce(&mut CpuState, usize) -> R) -> R {
    let irq = IrqGuard::new();
    let cpu = irq.cpu_id();
    let local = STATE.get(cpu);
    while local.busy.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let _guard = StateGuard(&local.busy);
    // SAFETY: _guard owns this slot's raw flag until the mutable borrow ends.
    f(unsafe { &mut *local.state.get() }, cpu)
}

#[track_caller]
pub(crate) fn check(id: usize, class: Class, kind: Kind, blocking: bool) {
    let caller = core::panic::Location::caller();
    with_state(|state, cpu| {
        if state.irq_depth != 0 && (kind != Kind::IrqSpin || !matches!(class.level, Some(5..=7))) {
            panic!(
                "lockdep: IRQ context cannot acquire {} ({:?}), cpu {}, irq_depth {}, requested at {}",
                class.name, class.level, cpu, state.irq_depth, caller
            );
        }
        let held = state.held.held();
        if held.iter().any(|entry| entry.id == id) {
            panic!(
                "lockdep: recursive acquisition of {} ({:#x}), cpu {}, requested at {}",
                class.name, id, cpu, caller
            );
        }
        if let Some(level) = class.level {
            if let Some(top) = held.iter().rev().find(|entry| entry.class.level.is_some()) {
                let top_level = top.class.level.unwrap();
                if level < top_level {
                    panic!(
                        "lockdep: lock order inversion: {} L{} ({:#x}) after {} L{} ({:#x}), cpu {}, requested at {}",
                        class.name, level, id, top.class.name, top_level, top.id, cpu, caller
                    );
                }
            }
        }
        if blocking && kind == Kind::Sleep {
            assert_can_block_in(state, cpu, "SleepMutex::lock");
        }
        assert!(
            held.len() < MAX_HELD,
            "lockdep: held-lock stack full acquiring {}, cpu {}",
            class.name,
            cpu
        );
    });
}

pub(crate) fn acquired(id: usize, class: Class, kind: Kind) {
    with_state(|state, _| {
        state.held.entries[state.held.len] = Held { id, class, kind };
        state.held.len += 1;
    });
}

pub(crate) fn released(id: usize) {
    with_state(|state, _| {
        let index = state
            .held
            .held()
            .iter()
            .rposition(|entry| entry.id == id)
            .expect("lockdep: releasing an untracked lock");
        // Keep acquisition order when an outer guard is dropped before an inner guard.
        state
            .held
            .entries
            .copy_within(index + 1..state.held.len, index);
        state.held.len -= 1;
    });
}

fn assert_can_block_in(state: &CpuState, cpu: usize, site: &str) {
    if let Some(lock) = state
        .held
        .held()
        .iter()
        .rev()
        .find(|entry| entry.kind != Kind::Sleep)
    {
        panic!(
            "lockdep: {} while holding a spinlock: {} ({:#x}), cpu {}",
            site, lock.class.name, lock.id, cpu
        );
    }
    assert_eq!(
        state.irq_depth, 0,
        "lockdep: {} in IRQ context, cpu {}",
        site, cpu
    );
}

/// Checks a blocking entry point before it does any work.
pub fn assert_can_block(site: &str) {
    with_state(|state, cpu| assert_can_block_in(state, cpu, site));
}

/// Detaches a task's held sleeping locks before it switches to the idle stack.
pub fn suspend() -> SavedLocks {
    with_state(|state, cpu| {
        assert_can_block_in(state, cpu, "schedule");
        core::mem::replace(&mut state.held, SavedLocks::new())
    })
}

/// Reattaches the lock stack after a task resumes, possibly on a different CPU.
pub fn resume(saved: SavedLocks) {
    with_state(|state, cpu| {
        assert_eq!(
            state.held.len, 0,
            "lockdep: resuming with locks already held, cpu {}",
            cpu
        );
        state.held = saved;
    });
}

/// Marks hard-interrupt work independently of the interrupt mask.
#[must_use]
pub struct InterruptGuard(PhantomData<*mut ()>);

pub fn enter_interrupt() -> InterruptGuard {
    with_state(|state, _| state.irq_depth += 1);
    InterruptGuard(PhantomData)
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        with_state(|state, _| state.irq_depth -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_mock::{acquire_mock_machine, reset_mock_irq_stats, set_mock_cpu_id};
    use crate::{IrqSpinLock, RwSpinLock, SleepMutex, WaitQueue};

    #[test]
    #[should_panic(expected = "lockdep: lock order inversion")]
    fn rejects_inverted_order() {
        let _machine = acquire_mock_machine();
        let high = IrqSpinLock::new_leveled((), 5, "high");
        let low = RwSpinLock::new_leveled((), 2, "low");
        let _high = high.lock();
        let _low = low.read();
    }

    #[test]
    #[should_panic(expected = "lockdep: recursive acquisition")]
    fn rejects_recursive_rw_read() {
        let _machine = acquire_mock_machine();
        let lock = RwSpinLock::new_leveled((), 2, "address space");
        let _first = lock.read();
        let _second = lock.read();
    }

    #[test]
    #[should_panic(expected = "lockdep: schedule while holding a spinlock")]
    fn rejects_scheduling_with_spinlock() {
        let _machine = acquire_mock_machine();
        let lock = IrqSpinLock::new(());
        let _guard = lock.lock();
        let _saved = suspend();
    }

    #[test]
    #[should_panic(expected = "lockdep: WaitQueue::wait_until while holding a spinlock")]
    fn rejects_wait_with_spinlock_even_when_ready() {
        let _machine = acquire_mock_machine();
        let queue = WaitQueue::new();
        let lock = RwSpinLock::new(());
        let _guard = lock.write();
        let _ = queue.wait_until(None, || true);
    }

    #[test]
    #[should_panic(expected = "lockdep: IRQ context cannot acquire")]
    fn rejects_low_spin_level_in_irq() {
        let _machine = acquire_mock_machine();
        let lock = IrqSpinLock::new_leveled((), 4, "fd table");
        let _irq = enter_interrupt();
        let _guard = lock.lock();
    }

    #[test]
    #[should_panic(expected = "lockdep: IRQ context cannot acquire")]
    fn rejects_sleep_mutex_in_irq() {
        let _machine = acquire_mock_machine();
        let lock = SleepMutex::new(());
        let _irq = enter_interrupt();
        let _guard = lock.try_lock();
    }

    #[test]
    #[should_panic(expected = "lockdep: IRQ context cannot acquire")]
    fn rejects_rwspin_even_at_an_irq_safe_level() {
        let _machine = acquire_mock_machine();
        let lock = RwSpinLock::new_leveled((), 5, "rw spin");
        let _irq = enter_interrupt();
        let _guard = lock.read();
    }

    #[test]
    fn restores_sleep_lock_stack_after_migration() {
        let _machine = acquire_mock_machine();
        set_mock_cpu_id(0);
        reset_mock_irq_stats(true);
        let first = SleepMutex::new_leveled((), 1, "inode");
        let second = SleepMutex::new_leveled((), 3, "page");
        let first_guard = first.lock();
        let second_guard = second.lock();
        let state = suspend();
        set_mock_cpu_id(1);
        resume(state);
        drop(first_guard);
        drop(second_guard);
        assert!(first.try_lock().is_some());
        assert!(second.try_lock().is_some());
    }

    #[test]
    fn failed_try_lock_leaves_no_entry() {
        let _machine = acquire_mock_machine();
        let lock = IrqSpinLock::new_leveled((), 7, "leaf");
        let first = lock.lock();
        assert!(lock.try_lock().is_none());
        drop(first);
        assert!(lock.try_lock().is_some());
    }

    #[test]
    #[should_panic(expected = "lockdep: held-lock stack full")]
    fn irq_can_take_sixteen_leveled_spinlocks() {
        let _machine = acquire_mock_machine();
        let locks: [IrqSpinLock<()>; MAX_HELD + 1] =
            core::array::from_fn(|_| IrqSpinLock::new_leveled((), 5, "irq-safe lock"));
        let _irq = enter_interrupt();
        let _guards: [_; MAX_HELD + 1] = core::array::from_fn(|i| locks[i].lock());
    }
}
