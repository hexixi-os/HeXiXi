use super::{__switch, manager};
use super::{add_task, TaskStatus};
use super::{ProcessControlBlock, TaskContext, TaskControlBlock};
use crate::sync::{IrqSpinLock, PerCpu};
use crate::trap::TrapContext;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use lazy_static::*;

#[cfg(feature = "sched_switch_stats")]
static READY_YIELDS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "sched_switch_stats")]
pub(super) fn record_ready_yield() {
    READY_YIELDS.fetch_add(1, Ordering::Relaxed);
}

#[cfg(feature = "sched_switch_stats")]
pub(super) fn report_switch_stats() {
    println!(
        "[sched] task_dispatches={} ready_yields={}",
        manager::dispatch_count(),
        READY_YIELDS.load(Ordering::Relaxed)
    );
}

/// Deferred action executed on this hart's idle stack *after* `__switch` finishes saving
/// the outgoing task's registers, preventing any other hart from reusing its kernel stack
/// or unmapping it while it is still active on this CPU.
pub(super) enum PostSwitch {
    Requeue(Arc<TaskControlBlock>),
    Parked(Arc<TaskControlBlock>),
    Recycle(Arc<TaskControlBlock>),
}

pub struct Processor {
    current: Option<Arc<TaskControlBlock>>,
    active_cpus: Option<Arc<AtomicUsize>>,
    post_switch: Option<PostSwitch>,
    idle_task_cx: TaskContext,
}

impl Processor {
    pub fn new() -> Self {
        Self {
            current: None,
            active_cpus: None,
            post_switch: None,
            idle_task_cx: TaskContext::zero_init(),
        }
    }
    fn get_idle_task_cx_ptr(&mut self) -> *mut TaskContext {
        &mut self.idle_task_cx as *mut _
    }
    fn set_address_space(&mut self, active_cpus: Option<Arc<AtomicUsize>>) -> Option<Arc<AtomicUsize>> {
        let bit = 1 << crate::arch::hart_id();
        let old = core::mem::replace(&mut self.active_cpus, active_cpus);
        if let Some(mask) = &old {
            mask.fetch_and(!bit, Ordering::Release);
        }
        if let Some(mask) = &self.active_cpus {
            mask.fetch_or(bit, Ordering::AcqRel);
        }
        old
    }
    pub fn current(&self) -> Option<Arc<TaskControlBlock>> {
        self.current.as_ref().map(Arc::clone)
    }
}

lazy_static! {
    static ref PROCESSORS: PerCpu<IrqSpinLock<Processor>> =
        PerCpu::new_with(|_| IrqSpinLock::new_leveled(Processor::new(), 7, "Scheduler processor"));
}

fn local_processor() -> &'static IrqSpinLock<Processor> {
    PROCESSORS.current()
}

fn finish_post_switch() {
    let action = local_processor().lock().post_switch.take();
    match action {
        Some(PostSwitch::Requeue(task)) => {
            {
                let mut inner = task.inner_exclusive_access();
                inner.on_cpu = false;
                inner.pending_wakeup = false;
                inner.task_status = TaskStatus::Ready;
            }
            add_task(task);
        }
        Some(PostSwitch::Parked(task)) => {
            let should_requeue = {
                let mut inner = task.inner_exclusive_access();
                inner.on_cpu = false;
                if inner.pending_wakeup {
                    inner.pending_wakeup = false;
                    inner.task_status = TaskStatus::Ready;
                    true
                } else {
                    false
                }
            };
            if should_requeue {
                add_task(task);
            }
        }
        Some(PostSwitch::Recycle(task)) => {
            {
                let mut inner = task.inner_exclusive_access();
                inner.on_cpu = false;
                inner.pending_wakeup = false;
            }
            drop(task);
        }
        None => {}
    }
}

pub fn run_tasks() -> ! {
    loop {
        finish_post_switch();
        if let Some((task, next_task_cx_ptr)) = manager::fetch_task() {
            let process = task.process.upgrade().unwrap();
            // Serialize publication with PTE changes and exec. Both architectures
            // invalidate old translations before the dispatched task enters user mode.
            // The kernel-only writeback worker uses the kernel page table throughout
            // and has no user address space to publish or mark active.
            let address_space = if task.kernel_thread {
                None
            } else {
                Some(process.memory_exclusive_access())
            };
            let idle_task_cx_ptr = {
                let mut processor = local_processor().lock();
                debug_assert!(processor.active_cpus.is_none());
                if let Some(address_space) = address_space.as_ref() {
                    processor.set_address_space(Some(address_space.space.active_cpus()));
                }
                processor.current = Some(Arc::clone(&task));
                processor.get_idle_task_cx_ptr()
            };
            drop(address_space);
            drop(process);
            if !super::has_ready_task() && !crate::net::has_active_sockets() {
                crate::timer::set_next_trigger();
            }
            // Start the new kernel segment after idle-side setup, including
            // for a task resuming a parked syscall rather than returning to user.
            task.inner_exclusive_access().cpu_usage.dispatch(crate::arch::read_ticks() as u64);
            drop(task);
            unsafe {
                __switch(idle_task_cx_ptr, next_task_cx_ptr);
            }
            manager::finish_dispatch();
        } else {
            crate::trap::dispatch_external_irqs();
            crate::timer::check_timer();
            crate::syscall::signal::check_alarm();
            if crate::net::has_active_sockets() {
                crate::net::poll();
            }
            if manager::publish_idle() {
                crate::timer::set_next_trigger();
                manager::record_idle_entry();
                debug_assert!(!crate::arch::irq_enabled());
                crate::arch::wait_for_interrupt();
                manager::clear_idle();
            }
        }
    }
}

pub fn take_current_task() -> Option<Arc<TaskControlBlock>> {
    let (task, old) = {
        let mut processor = local_processor().lock();
        // The task is already in the kernel. Clear its bit before teardown or
        // requeue, including the park path that already holds the task lock.
        #[cfg(target_arch = "riscv64")]
        crate::arch::activate_kernel_table(crate::mm::kernel_token());
        (processor.current.take(), processor.set_address_space(None))
    };
    drop(old);
    // The task is leaving the CPU: the fair scheduler's active group must
    // be reinserted (if it still has queued tasks) before the task can be
    // requeued into it.
    manager::clear_active_group();
    task
}

pub(super) fn replace_current_address_space(active_cpus: Arc<AtomicUsize>, _token: usize) {
    #[cfg(target_arch = "riscv64")]
    crate::arch::activate_kernel_table(_token);
    let old = local_processor().lock().set_address_space(Some(active_cpus));
    debug_assert!(old.is_some());
}

pub fn current_task() -> Option<Arc<TaskControlBlock>> {
    local_processor().lock().current()
}

pub fn current_process() -> Arc<ProcessControlBlock> {
    current_task().unwrap().process.upgrade().unwrap()
}

pub fn current_user_token() -> usize {
    let task = current_task().unwrap();
    task.get_user_token()
}

pub fn current_trap_cx() -> &'static mut TrapContext {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .get_trap_cx()
}

pub fn current_kstack_top() -> usize {
    // panic 处理器会调用这里；没有当前任务时返回 0，避免二次 panic
    current_task().map(|t| t.kstack.get_top()).unwrap_or(0)
}

/// Whether the running task should be preempted by a ready task on this
/// CPU: its slice is exhausted, a higher-priority RT task is queued, or a
/// queued fair task has an earlier virtual deadline.
pub fn current_should_yield() -> bool {
    let Some(task) = current_task() else { return false };
    let check = {
        let inner = task.inner_exclusive_access();
        super::sched::yield_check(&inner, crate::arch::read_ticks())
    };
    manager::should_yield(&check)
}

pub(super) fn schedule_with_action(switched_task_cx_ptr: *mut TaskContext, action: Option<PostSwitch>) {
    #[cfg(feature = "lockdep")]
    hx_sync::lockdep::assert_can_block("schedule");
    debug_assert_eq!(crate::sync::current_irq_depth(), 0);
    let mut processor = local_processor().lock();
    debug_assert!(processor.post_switch.is_none());
    processor.post_switch = action;
    let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
    drop(processor);
    #[cfg(feature = "lockdep")]
    let held = hx_sync::lockdep::suspend();
    unsafe {
        __switch(switched_task_cx_ptr, idle_task_cx_ptr);
    }
    #[cfg(feature = "lockdep")]
    hx_sync::lockdep::resume(held);
}
