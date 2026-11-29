use alloc::sync::Arc;
use core::sync::atomic::{AtomicPtr, Ordering};
use hx_abi::SysResult;

use crate::{WaitToken, WakeCallback};

/// Static dependency-inversion vtable for local CPU ID and interrupt masking.
///
/// Provided by `hx-arch` / `os` during kernel boot; defaults to a safe early-boot
/// single-core stub in `no_std` builds and a thread-local mock under `cargo test`.
#[derive(Clone, Copy, Debug)]
pub struct ArchHooks {
    pub cpu_id: fn() -> usize,
    pub irq_enabled: fn() -> bool,
    /// Masks local CPU interrupts and returns whether interrupts were previously enabled.
    pub irq_disable: fn() -> bool,
    /// Restores local CPU interrupts if `was_enabled` is `true`.
    pub irq_restore: fn(bool),
}

/// Static dependency-inversion vtable for blocking/waking tasks in `SleepMutex` and `WaitQueue`.
#[derive(Clone, Copy, Debug)]
pub struct TaskHooks {
    /// Returns a `WakeCallback` handle that wakes the currently executing task.
    pub current_waker: fn() -> Option<Arc<dyn WakeCallback>>,
    /// Park with a registration whose lifetime belongs to the sleeping task.
    /// Only an interruptible park may return `EINTR`.
    pub park_current: fn(Option<u64>, bool, WaitToken) -> SysResult<()>,
    /// Returns `true` if the current task has a pending interruptible signal.
    pub check_interrupted: fn() -> bool,
    /// Returns monotonic time in nanoseconds.
    pub monotonic_time_ns: fn() -> u64,
}

#[cfg(not(test))]
mod default_impl {
    use super::*;

    fn default_cpu_id() -> usize {
        0
    }
    fn default_irq_enabled() -> bool {
        false
    }
    fn default_irq_disable() -> bool {
        false
    }
    fn default_irq_restore(_was_enabled: bool) {}

    fn default_current_waker() -> Option<Arc<dyn WakeCallback>> {
        None
    }
    fn default_park_current(
        _timeout_ns: Option<u64>,
        _interruptible: bool,
        _token: WaitToken,
    ) -> SysResult<()> {
        core::hint::spin_loop();
        Ok(())
    }
    fn default_check_interrupted() -> bool {
        false
    }
    fn default_monotonic_time_ns() -> u64 {
        0
    }

    pub static DEFAULT_ARCH_HOOKS: ArchHooks = ArchHooks {
        cpu_id: default_cpu_id,
        irq_enabled: default_irq_enabled,
        irq_disable: default_irq_disable,
        irq_restore: default_irq_restore,
    };

    pub static DEFAULT_TASK_HOOKS: TaskHooks = TaskHooks {
        current_waker: default_current_waker,
        park_current: default_park_current,
        check_interrupted: default_check_interrupted,
        monotonic_time_ns: default_monotonic_time_ns,
    };
}

#[cfg(test)]
pub(crate) mod test_mock {
    use super::*;
    use crate::PollEvents;
    use core::cell::Cell;
    use core::sync::atomic::{AtomicBool, AtomicUsize};
    use hx_abi::Errno;
    use std::sync::{Mutex, MutexGuard};
    use std::thread::{self, Thread};
    use std::time::{Duration, Instant};

    static MOCK_MACHINE_LOCK: Mutex<()> = Mutex::new(());
    static NEXT_MOCK_CPU: AtomicUsize = AtomicUsize::new(0);

    /// Acquires exclusive ownership of the 8 simulated hardware CPUs (`0..MAX_CPUS`)
    /// so parallel `cargo test` worker threads from unrelated tests never share the same
    /// simulated `cpu_id` simultaneously.
    pub fn acquire_mock_machine() -> MutexGuard<'static, ()> {
        match MOCK_MACHINE_LOCK.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    std::thread_local! {
        static MOCK_CPU_ID: Cell<usize> = Cell::new(NEXT_MOCK_CPU.fetch_add(1, Ordering::Relaxed) % crate::MAX_CPUS);
        static MOCK_IRQ_ENABLED: Cell<bool> = Cell::new(true);
        static MOCK_IRQ_DISABLE_CALLS: Cell<usize> = Cell::new(0);
        static MOCK_IRQ_ENABLE_RESTORES: Cell<usize> = Cell::new(0);
        static MOCK_INTERRUPTED: Cell<bool> = Cell::new(false);
    }

    pub fn set_mock_cpu_id(cpu: usize) {
        MOCK_CPU_ID.with(|c| c.set(cpu % crate::MAX_CPUS));
    }

    pub fn mock_irq_enabled() -> bool {
        MOCK_IRQ_ENABLED.with(|f| f.get())
    }

    pub fn reset_mock_irq_stats(initial_enabled: bool) {
        MOCK_IRQ_ENABLED.with(|f| f.set(initial_enabled));
        MOCK_IRQ_DISABLE_CALLS.with(|c| c.set(0));
        MOCK_IRQ_ENABLE_RESTORES.with(|c| c.set(0));
    }

    pub fn mock_irq_stats() -> (usize, usize) {
        let dis = MOCK_IRQ_DISABLE_CALLS.with(|c| c.get());
        let res = MOCK_IRQ_ENABLE_RESTORES.with(|c| c.get());
        (dis, res)
    }

    pub fn set_mock_interrupted(interrupted: bool) {
        MOCK_INTERRUPTED.with(|f| f.set(interrupted));
    }

    fn host_cpu_id() -> usize {
        MOCK_CPU_ID.with(|c| c.get())
    }

    fn host_irq_disable() -> bool {
        MOCK_IRQ_DISABLE_CALLS.with(|c| c.set(c.get() + 1));
        MOCK_IRQ_ENABLED.with(|f| f.replace(false))
    }

    fn host_irq_restore(was_enabled: bool) {
        if was_enabled {
            MOCK_IRQ_ENABLE_RESTORES.with(|c| c.set(c.get() + 1));
            MOCK_IRQ_ENABLED.with(|f| f.set(true));
        }
    }

    struct HostThreadWaker {
        thread: Thread,
        notified: AtomicBool,
    }

    impl WakeCallback for HostThreadWaker {
        fn wake(&self, _events: PollEvents) {
            self.notified.store(true, Ordering::Release);
            self.thread.unpark();
        }
    }

    std::thread_local! {
        static HOST_WAKER: Arc<HostThreadWaker> = Arc::new(HostThreadWaker {
            thread: thread::current(),
            notified: AtomicBool::new(false),
        });
    }

    fn host_current_waker() -> Option<Arc<dyn WakeCallback>> {
        HOST_WAKER.with(|w| {
            w.notified.store(false, Ordering::Release);
            let arc: Arc<dyn WakeCallback> = Arc::clone(w) as Arc<dyn WakeCallback>;
            Some(arc)
        })
    }

    fn host_park_current(
        timeout_ns: Option<u64>,
        interruptible: bool,
        _token: WaitToken,
    ) -> SysResult<()> {
        if interruptible && host_check_interrupted() {
            return Err(Errno::EINTR);
        }
        match timeout_ns {
            None => {
                thread::park();
                if interruptible && host_check_interrupted() {
                    Err(Errno::EINTR)
                } else {
                    Ok(())
                }
            }
            Some(ns) => {
                let dur = Duration::from_nanos(ns);
                let start = Instant::now();
                thread::park_timeout(dur);
                if interruptible && host_check_interrupted() {
                    return Err(Errno::EINTR);
                }
                let notified = HOST_WAKER.with(|w| w.notified.swap(false, Ordering::Acquire));
                if !notified && start.elapsed() >= dur {
                    Err(Errno::ETIMEDOUT)
                } else {
                    Ok(())
                }
            }
        }
    }

    fn host_check_interrupted() -> bool {
        MOCK_INTERRUPTED.with(|f| f.get())
    }

    #[test]
    fn pending_signal_only_interrupts_interruptible_park() {
        let _machine = acquire_mock_machine();
        set_mock_interrupted(true);
        let queue = crate::WaitQueue::new();
        let registration =
            || queue.register_oneshot(PollEvents::all(), host_current_waker().unwrap());
        assert_eq!(
            host_park_current(Some(0), true, registration()),
            Err(Errno::EINTR)
        );
        assert_eq!(
            host_park_current(Some(0), false, registration()),
            Err(Errno::ETIMEDOUT)
        );
        assert!(queue.is_empty());
        set_mock_interrupted(false);
    }

    fn host_monotonic_time_ns() -> u64 {
        lazy_epoch().elapsed().as_nanos() as u64
    }

    fn lazy_epoch() -> Instant {
        use std::sync::Once;
        static INIT: Once = Once::new();
        static mut EPOCH: Option<Instant> = None;
        unsafe {
            INIT.call_once(|| {
                EPOCH = Some(Instant::now());
            });
            EPOCH.unwrap()
        }
    }

    pub static DEFAULT_ARCH_HOOKS: ArchHooks = ArchHooks {
        cpu_id: host_cpu_id,
        irq_enabled: mock_irq_enabled,
        irq_disable: host_irq_disable,
        irq_restore: host_irq_restore,
    };

    pub static DEFAULT_TASK_HOOKS: TaskHooks = TaskHooks {
        current_waker: host_current_waker,
        park_current: host_park_current,
        check_interrupted: host_check_interrupted,
        monotonic_time_ns: host_monotonic_time_ns,
    };
}

#[cfg(not(test))]
use default_impl::{DEFAULT_ARCH_HOOKS, DEFAULT_TASK_HOOKS};
#[cfg(test)]
use test_mock::{DEFAULT_ARCH_HOOKS, DEFAULT_TASK_HOOKS};

static ARCH_HOOKS: AtomicPtr<ArchHooks> =
    AtomicPtr::new(&DEFAULT_ARCH_HOOKS as *const ArchHooks as *mut ArchHooks);
static TASK_HOOKS: AtomicPtr<TaskHooks> =
    AtomicPtr::new(&DEFAULT_TASK_HOOKS as *const TaskHooks as *mut TaskHooks);

/// Registers the kernel's CPU ID & local interrupt control hooks.
pub fn register_arch_hooks(hooks: &'static ArchHooks) {
    ARCH_HOOKS.store(
        hooks as *const ArchHooks as *mut ArchHooks,
        Ordering::Release,
    );
}

/// Registers the kernel's task sleep/wake/signal/clock hooks.
pub fn register_task_hooks(hooks: &'static TaskHooks) {
    TASK_HOOKS.store(
        hooks as *const TaskHooks as *mut TaskHooks,
        Ordering::Release,
    );
}

#[inline]
pub(crate) fn cpu_id() -> usize {
    let hooks = unsafe { &*ARCH_HOOKS.load(Ordering::Acquire) };
    (hooks.cpu_id)()
}

#[inline]
#[allow(dead_code)]
pub(crate) fn irq_enabled() -> bool {
    let hooks = unsafe { &*ARCH_HOOKS.load(Ordering::Acquire) };
    (hooks.irq_enabled)()
}

#[inline]
pub(crate) fn irq_disable() -> bool {
    let hooks = unsafe { &*ARCH_HOOKS.load(Ordering::Acquire) };
    (hooks.irq_disable)()
}

#[inline]
pub(crate) fn irq_restore(was_enabled: bool) {
    let hooks = unsafe { &*ARCH_HOOKS.load(Ordering::Acquire) };
    (hooks.irq_restore)(was_enabled)
}

#[inline]
pub(crate) fn current_waker() -> Option<Arc<dyn WakeCallback>> {
    let hooks = unsafe { &*TASK_HOOKS.load(Ordering::Acquire) };
    (hooks.current_waker)()
}

#[inline]
pub(crate) fn park_current(
    timeout_ns: Option<u64>,
    interruptible: bool,
    token: WaitToken,
) -> SysResult<()> {
    let hooks = unsafe { &*TASK_HOOKS.load(Ordering::Acquire) };
    (hooks.park_current)(timeout_ns, interruptible, token)
}

#[inline]
pub(crate) fn check_interrupted() -> bool {
    let hooks = unsafe { &*TASK_HOOKS.load(Ordering::Acquire) };
    (hooks.check_interrupted)()
}

#[inline]
pub(crate) fn monotonic_time_ns() -> u64 {
    let hooks = unsafe { &*TASK_HOOKS.load(Ordering::Acquire) };
    (hooks.monotonic_time_ns)()
}
