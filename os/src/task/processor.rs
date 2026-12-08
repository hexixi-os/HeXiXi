use super::{__switch, manager};
use super::{add_task, TaskStatus};
use super::{ProcessControlBlock, TaskContext, TaskControlBlock};
use crate::sync::{IrqSpinLock, PerCpu};
use crate::trap::TrapContext;
use alloc::sync::Arc;
use hx_sched::{RoundRobin, Scheduler};
use lazy_static::*;

#[cfg(feature = "sched_switch_stats")]
use core::sync::atomic::{AtomicUsize, Ordering};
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
    post_switch: Option<PostSwitch>,
    idle_task_cx: TaskContext,
    scheduler: RoundRobin,
}

impl Processor {
    pub fn new() -> Self {
        Self {
            current: None,
            post_switch: None,
            idle_task_cx: TaskContext::zero_init(),
            scheduler: RoundRobin::new((crate::arch::timer_frequency() / 200).max(1)),
        }
    }
    fn get_idle_task_cx_ptr(&mut self) -> *mut TaskContext {
        &mut self.idle_task_cx as *mut _
    }
    pub fn take_current(&mut self) -> Option<Arc<TaskControlBlock>> {
        self.current.take()
    }
    pub fn current(&self) -> Option<Arc<TaskControlBlock>> {
        self.current.as_ref().map(Arc::clone)
    }
}

lazy_static! {
    static ref PROCESSORS: PerCpu<IrqSpinLock<Processor>> =
        PerCpu::new_with(|_| IrqSpinLock::new(Processor::new()));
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
        super::drain_recycled_tasks();
        if let Some((task, next_task_cx_ptr)) = manager::fetch_task() {
            let idle_task_cx_ptr = {
                let mut processor = local_processor().lock();
                processor.current = Some(task);
                processor.scheduler.on_dispatch(crate::arch::read_ticks());
                processor.get_idle_task_cx_ptr()
            };
            if !super::has_ready_task() && !crate::net::has_active_sockets() {
                crate::timer::set_next_trigger();
            }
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
    local_processor().lock().take_current()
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

#[allow(dead_code)]
pub fn current_trap_cx_user_va() -> usize {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .res
        .as_ref()
        .unwrap()
        .trap_cx_user_va()
}

pub fn current_kstack_top() -> usize {
    // panic 处理器会调用这里；没有当前任务时返回 0，避免二次 panic
    current_task().map(|t| t.kstack.get_top()).unwrap_or(0)
}

pub fn current_slice_elapsed() -> bool {
    local_processor().lock().scheduler.on_tick(crate::arch::read_ticks())
}

pub(super) fn schedule_with_action(switched_task_cx_ptr: *mut TaskContext, action: Option<PostSwitch>) {
    debug_assert_eq!(crate::sync::current_irq_depth(), 0);
    let mut processor = local_processor().lock();
    debug_assert!(processor.post_switch.is_none());
    processor.post_switch = action;
    let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
    drop(processor);
    unsafe {
        __switch(switched_task_cx_ptr, idle_task_cx_ptr);
    }
}

#[allow(dead_code)]
pub fn schedule(switched_task_cx_ptr: *mut TaskContext) {
    schedule_with_action(switched_task_cx_ptr, None);
}
