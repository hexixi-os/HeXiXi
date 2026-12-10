use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use hx_abi::{Errno, SysResult};
use hx_sync::{ArchHooks, TaskHooks};

#[allow(unused_imports)]
pub use hx_sync::{
    current_irq_depth, CachePadded, IrqGuard, IrqSpinGuard, IrqSpinLock, PerCpu, PollEvents,
    Pollable, RwSpinLock, RwSpinReadGuard, RwSpinWriteGuard, SleepMutex, SleepMutexGuard,
    WaitQueue as HxWaitQueue, WaitToken, WakeCallback, MAX_CPUS,
};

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
    let token = register_event(&queue);
    park_registered(alloc::vec![token], deadline_ns)
}

/// Register while the lock protecting the readiness condition is still held.
pub(crate) fn register_event(queue: &HxWaitQueue) -> WaitToken {
    let waker = kernel_current_waker().expect("event wait outside a task");
    queue.register_oneshot(PollEvents::all(), waker)
}

pub(crate) fn park_registered(tokens: Vec<WaitToken>, deadline_ns: Option<usize>) -> SysResult<()> {
    if deadline_ns.map_or(false, |end| crate::timer::get_time_ns() >= end) {
        return if kernel_check_interrupted() {
            Err(Errno::EINTR)
        } else {
            Err(Errno::ETIMEDOUT)
        };
    }
    park_with_tokens(tokens, deadline_ns.map(|ns| ns as u64), WaitMode::Interruptible)
}

pub(crate) fn park_until_timer(deadline_ns: usize, ordinary_signals: bool) -> SysResult<()> {
    crate::task::current_task()
        .unwrap()
        .wake_permit
        .store(false, Ordering::SeqCst);
    let mode = if ordinary_signals { WaitMode::Interruptible } else { WaitMode::Termination };
    park_with_tokens(Vec::new(), Some(deadline_ns as u64), mode)
}

fn kernel_park_current(
    timeout_ns: Option<u64>,
    interruptible: bool,
    token: WaitToken,
) -> SysResult<()> {
    let deadline = timeout_ns.map(|ns| kernel_monotonic_time_ns().saturating_add(ns));
    park_with_tokens(alloc::vec![token], deadline, WaitMode::from_interruptible(interruptible))
}

pub(crate) fn park_until_termination(token: WaitToken) -> SysResult<()> {
    park_with_tokens(alloc::vec![token], None, WaitMode::Termination)
}

#[derive(Clone, Copy)]
enum WaitMode {
    Uninterruptible,
    Interruptible,
    Termination,
}

impl WaitMode {
    fn from_interruptible(interruptible: bool) -> Self {
        if interruptible { Self::Interruptible } else { Self::Uninterruptible }
    }

    fn interrupted(self) -> bool {
        match self {
            Self::Uninterruptible => false,
            Self::Interruptible => kernel_check_interrupted(),
            Self::Termination => crate::syscall::signal::current_termination_pending(),
        }
    }
}

fn park_with_tokens(
    tokens: Vec<WaitToken>,
    deadline: Option<u64>,
    mode: WaitMode,
) -> SysResult<()> {
    #[cfg(feature = "lockdep")]
    hx_sync::lockdep::assert_can_block("park");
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
        // Signals may wake the waiter; a mode-specific predicate determines
        // whether a wakeup may actually interrupt the syscall.
        inner.wait_interruptible = !matches!(mode, WaitMode::Uninterruptible);
    }
    let result = if mode.interrupted() {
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
        if mode.interrupted() {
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
