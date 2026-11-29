mod condvar;
#[cfg(feature = "smp")]
mod kernel_lock;
mod mutex;
mod semaphore;
mod up;

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use hx_abi::{Errno, SysResult};
use hx_sync::{ArchHooks, TaskHooks};

pub use condvar::Condvar;
#[allow(unused_imports)]
pub use hx_sync::{
    current_irq_depth, CachePadded, IrqGuard, IrqSpinGuard, IrqSpinLock, PerCpu, PollEvents,
    Pollable, RwSpinLock, RwSpinReadGuard, RwSpinWriteGuard, SleepMutex, SleepMutexGuard,
    WaitQueue as HxWaitQueue, WaitToken, WakeCallback, MAX_CPUS,
};
pub use mutex::{Mutex, MutexBlocking, MutexSpin};
pub use semaphore::Semaphore;
pub use up::UPSafeCell;

#[cfg(feature = "smp")]
pub(crate) use kernel_lock::{enter_kernel, leave_kernel};

#[cfg(not(feature = "smp"))]
pub(crate) fn enter_kernel() {}

#[cfg(not(feature = "smp"))]
pub(crate) fn leave_kernel() {}

struct KernelTaskWaker {
    task: Weak<crate::task::TaskControlBlock>,
}

impl WakeCallback for KernelTaskWaker {
    fn wake(&self, _events: PollEvents) {
        if let Some(task) = self.task.upgrade() {
            task.wake_permit.store(true, Ordering::SeqCst);
            crate::task::wake_blocked_task(task);
        }
    }
}

pub(crate) fn kernel_current_waker() -> Option<Arc<dyn WakeCallback>> {
    let task = crate::task::current_task()?;
    task.wake_permit.store(false, Ordering::SeqCst);
    Some(Arc::new(KernelTaskWaker {
        task: Arc::downgrade(&task),
    }))
}

/// Wait for a readiness change. The caller drops its condition guard first.
pub(crate) fn wait_for_event(queue: HxWaitQueue, deadline_ns: Option<usize>) -> SysResult<()> {
    let waker = kernel_current_waker().expect("event wait outside a task");
    let token = queue.register_oneshot(PollEvents::all(), waker);
    drop(queue);
    park_registered(alloc::vec![token], deadline_ns)
}

pub(crate) fn park_registered(tokens: Vec<WaitToken>, deadline_ns: Option<usize>) -> SysResult<()> {
    if deadline_ns.map_or(false, |end| crate::timer::get_time_ns() >= end) {
        return if kernel_check_interrupted() {
            Err(Errno::EINTR)
        } else {
            Err(Errno::ETIMEDOUT)
        };
    }
    park_with_tokens(tokens, deadline_ns.map(|ns| ns as u64), true)
}

fn kernel_park_current(
    timeout_ns: Option<u64>,
    interruptible: bool,
    token: WaitToken,
) -> SysResult<()> {
    let deadline = timeout_ns.map(|ns| kernel_monotonic_time_ns().saturating_add(ns));
    park_with_tokens(alloc::vec![token], deadline, interruptible)
}

fn park_with_tokens(
    tokens: Vec<WaitToken>,
    deadline: Option<u64>,
    interruptible: bool,
) -> SysResult<()> {
    debug_assert_eq!(
        current_irq_depth(),
        0,
        "cannot park while holding a spinlock"
    );
    // A killed task's kernel stack is discarded. The TCB owns registrations until it resumes.
    let task = crate::task::current_task().unwrap();
    {
        let mut inner = task.inner_exclusive_access();
        debug_assert!(
            inner.wait_tokens.is_empty(),
            "task already has wait registrations"
        );
        inner.wait_tokens = tokens;
        inner.wait_interruptible = interruptible;
    }
    let result = if interruptible && kernel_check_interrupted() {
        Err(Errno::EINTR)
    } else {
        if let Some(deadline_ns) = deadline {
            let wake_ms = (deadline_ns.saturating_add(999_999) / 1_000_000) as usize;
            crate::timer::add_timer(wake_ms.max(crate::timer::get_time_ms() + 1), task);
        } else {
            drop(task);
        }
        let parked = crate::task::park_current_unless_permitted();
        if deadline.is_some() {
            crate::timer::remove_timer(crate::task::current_task().unwrap());
        }
        if interruptible && kernel_check_interrupted() {
            Err(Errno::EINTR)
        } else if parked && deadline.map_or(false, |end| crate::timer::get_time_ns() as u64 >= end)
        {
            Err(Errno::ETIMEDOUT)
        } else {
            Ok(())
        }
    };
    crate::task::clear_wait_tokens(&crate::task::current_task().unwrap());
    result
}

fn kernel_check_interrupted() -> bool {
    crate::task::current_task().is_some() && crate::syscall::signal::current_wait_interrupted()
}

fn kernel_monotonic_time_ns() -> u64 {
    crate::timer::get_time_ns() as u64
}

static KERNEL_ARCH_HOOKS: ArchHooks = ArchHooks {
    cpu_id: crate::arch::hart_id,
    irq_enabled: crate::arch::irq_enabled,
    irq_disable: crate::arch::irq_disable,
    irq_restore: crate::arch::irq_restore,
};

static KERNEL_TASK_HOOKS: TaskHooks = TaskHooks {
    current_waker: kernel_current_waker,
    park_current: kernel_park_current,
    check_interrupted: kernel_check_interrupted,
    monotonic_time_ns: kernel_monotonic_time_ns,
};

pub fn init_hooks() {
    hx_sync::register_arch_hooks(&KERNEL_ARCH_HOOKS);
    hx_sync::register_task_hooks(&KERNEL_TASK_HOOKS);
}
