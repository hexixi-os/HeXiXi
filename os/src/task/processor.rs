use super::__switch;
use super::{add_task, fetch_task, TaskStatus};
use super::{ProcessControlBlock, TaskContext, TaskControlBlock};
use crate::sync::{IrqSpinLock, PerCpu};
use crate::trap::TrapContext;
use alloc::sync::Arc;
use lazy_static::*;

#[cfg(feature = "sched_switch_stats")]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "sched_switch_stats")]
static TASK_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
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
        TASK_DISPATCHES.load(Ordering::Relaxed),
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
    dispatch_ticks: usize,
}

impl Processor {
    pub fn new() -> Self {
        Self {
            current: None,
            post_switch: None,
            idle_task_cx: TaskContext::zero_init(),
            dispatch_ticks: 0,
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
        let mut processor = local_processor().lock();
        if let Some(task) = fetch_task() {
            let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
            // access coming task TCB exclusively
            let mut task_inner = task.inner_exclusive_access();
            let next_task_cx_ptr = &task_inner.task_cx as *const TaskContext;
            task_inner.task_status = TaskStatus::Running;
            task_inner.on_cpu = true;
            task_inner.pending_wakeup = false;
            drop(task_inner);
            // release coming task TCB manually
            processor.current = Some(task);
            processor.dispatch_ticks = crate::arch::read_ticks();
            // release processor manually
            drop(processor);
            if !super::has_ready_task() && !crate::net::has_active_sockets() {
                crate::timer::set_next_trigger();
            }
            #[cfg(feature = "sched_switch_stats")]
            TASK_DISPATCHES.fetch_add(1, Ordering::Relaxed);
            unsafe {
                __switch(idle_task_cx_ptr, next_task_cx_ptr);
            }
        } else {
            drop(processor);
            // 空闲核先处理到期定时器与挂起外部中断/网络事件；若仍无就绪任务，
            // 装填下一次定时中断并进入低功耗 wfi/idle 等待，避免忙等空转。
            crate::trap::dispatch_external_irqs();
            crate::timer::check_timer();
            if crate::net::has_active_sockets() {
                crate::net::poll();
            }
            if !super::has_ready_task() {
                crate::timer::set_next_trigger();
                crate::arch::wait_for_interrupt();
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
    let dispatch = local_processor().lock().dispatch_ticks;
    let min_slice = crate::arch::timer_frequency() / 200;
    crate::arch::read_ticks().wrapping_sub(dispatch) >= min_slice
}

pub(super) fn schedule_with_action(switched_task_cx_ptr: *mut TaskContext, action: Option<PostSwitch>) {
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
