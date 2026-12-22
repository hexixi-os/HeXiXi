mod context;
pub(crate) mod cpu_usage;
pub(crate) mod family;
pub(crate) mod files;
mod fs_context;
mod sighand;
mod id;
mod manager;
mod process;
mod groups;
mod sched;
mod sched_latency;
mod processor;
mod signal;
mod switch;
#[allow(clippy::module_inception)]
mod task;
pub(crate) use task::BufferedIo;
mod vfork;
pub use vfork::VforkCompletion;
pub(crate) mod credentials;
pub(crate) use credentials::{current_credentials, update_credentials};

use self::id::TaskUserRes;
use alloc::{sync::Arc, vec::Vec};
use lazy_static::*;
pub(crate) use process::{ProcessControlBlock, ProcessControlBlockInner, MAX_OPEN_FILES, RLIMIT_NOFILE};
use switch::__switch;
use crate::timer::remove_timer;

pub use context::TaskContext;
pub use id::{kstack_alloc, pid_alloc, KernelStack, PidHandle, IDLE_PID};
pub(crate) use id::pid_alloc_exact;
pub(crate) use manager::{
    has_shared_writable_mapping, invalidate_file_pages, mount_is_busy, process_ids, schedstat,
    set_task_affinity, task_affinity,
};
pub use manager::{add_task, remove_task, pid2process, tid2task};
#[allow(unused_imports)]
pub use processor::{
    current_kstack_top, current_process, current_should_yield, current_task, current_trap_cx,
    current_user_token, run_tasks, take_current_task,
};
pub use signal::SignalFlags;
pub(crate) use manager::{has_ready_task, wake_blocked_task};
pub(crate) use manager::{clear_wait_tokens, interrupt_blocked_wait, reschedule_task};
pub use task::{TaskControlBlock, TaskStatus};
pub(crate) use task::SchedAttr;
pub(crate) use sched::task_snapshot as sched_snapshot;
pub(crate) use sched_latency::snapshot as sched_latency_snapshot;
pub(crate) use sched_latency::{enabled as sched_latency_enabled, set_enabled as set_sched_latency_enabled};
pub(crate) use manager::{
    rt_period_us, rt_runtime_us, set_rt_period_us, set_rt_runtime_us,
};
pub(crate) use groups::snapshot as sched_groups_snapshot;
pub(crate) use groups::{destroy as group_destroy, set_weight as group_set_weight};
pub(crate) fn group_create(weight: u32) -> hx_abi::SysResult<u64> { groups::create(weight) }
pub(crate) fn group_join(task: &Arc<TaskControlBlock>, gid: u64) -> hx_abi::SysResult<()> { groups::join(task, gid) }
pub(crate) fn group_of(task: &TaskControlBlock) -> u64 { groups::group_of(task) }
pub(crate) fn group_weight(gid: u64) -> u32 { groups::weight(gid) }
pub(crate) use sched::{
    admit_inherited_deadline, apply_sched_change, update_deadline_admission,
};
pub(crate) use task::TaskControlBlockInner;
use hx_sync::{PollEvents, WaitQueue as HxWaitQueue};

lazy_static! {
    static ref POLL_WAITERS: HxWaitQueue = HxWaitQueue::new();
    /// Kernel-only tasks are not members of a process's thread list. Keep a
    /// strong owner here so a parked worker (whose wait wakers hold Weak
    /// references) is not dropped and lost while it is blocked on a sleep lock.
    static ref KERNEL_WORKERS: hx_sync::IrqSpinLock<Vec<Arc<TaskControlBlock>>> =
        hx_sync::IrqSpinLock::new_leveled(Vec::new(), 3, "Kernel worker keepalive");
}

pub(crate) fn current_fs_context() -> Arc<fs_context::FsContext> {
    current_task().unwrap().fs_context().expect("running task without FsContext")
}

pub(crate) fn current_files() -> Arc<files::Files> {
    current_task().unwrap().files().expect("running task without Files")
}

pub(crate) fn current_files_and_limit() -> (Arc<files::Files>, usize) {
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let limit = process.inner_exclusive_access().nofile_limit();
    (task.files().expect("running task without Files"), limit)
}

pub(crate) fn poll_waiters() -> &'static HxWaitQueue {
    &POLL_WAITERS
}

pub(crate) fn wake_poll_waiters() {
    POLL_WAITERS.wake_all(PollEvents::all());
}

pub(crate) fn migrate_current_if_disallowed() {
    loop {
        let allowed = {
            let task = current_task().unwrap();
            let inner = task.inner_exclusive_access();
            inner.cpu_affinity & (1 << crate::arch::hart_id()) != 0
        };
        if allowed {
            return;
        }
        suspend_current_and_run_next();
    }
}

pub fn suspend_current_and_run_next() {
    // There must be an application running.
    let task = take_current_task().unwrap();

    // ---- access current TCB exclusively
    let mut task_inner = task.inner_exclusive_access();
    let now = crate::arch::read_ticks();
    sched::charge_runtime(&mut task_inner, now as u64);
    task_inner.cpu_usage.deschedule(now as u64);
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    // Defer status change & enqueue until this hart has switched onto its idle stack.
    drop(task_inner);
    // ---- release current TCB

    #[cfg(feature = "sched_switch_stats")]
    processor::record_ready_yield();
    // jump to scheduling cycle
    processor::schedule_with_action(task_cx_ptr, Some(processor::PostSwitch::Requeue(task)));
}

pub(crate) fn park_current_unless_permitted() -> bool {
    let task = current_task().unwrap();
    if task.exec_terminate.load(core::sync::atomic::Ordering::Acquire) {
        drop(task);
        exit_current_and_run_next(0);
        unreachable!("exec sibling retired before parking");
    }
    let mut task_inner = task.inner_exclusive_access();
    if task.wake_permit.swap(false, core::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let now = crate::arch::read_ticks();
    sched::charge_runtime(&mut task_inner, now as u64);
    task_inner.cpu_usage.deschedule(now as u64);
    let _ = take_current_task();
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    task_inner.task_status = TaskStatus::Blocking;
    drop(task_inner);
    processor::schedule_with_action(task_cx_ptr, Some(processor::PostSwitch::Parked(task)));
    true
}

/// Charge the running fair task on every timer tick and lift the local
/// fair-queue floor with its progress. Without this a task that ran alone
/// for seconds would only be charged when it finally yields or is
/// preempted, leaving a later wakeup unjustly far behind.
/// Absolute raw tick at which the running task's slice ends, if any.
pub(crate) fn current_slice_end_tick() -> Option<usize> {
    let task = current_task()?;
    let end = task.inner_exclusive_access().sched_slice_end_tick;
    (end != 0 && end != usize::MAX).then_some(end)
}

pub(crate) enum TimerTickAction {
    None,
    Reschedule,
    Parked,
}

pub(crate) fn account_timer_tick() -> TimerTickAction {
    let Some(task) = current_task() else { return TimerTickAction::None };
    let now = crate::arch::read_ticks();
    let mut inner = task.inner_exclusive_access();
    match inner.sched.policy {
        sched::SCHED_DEADLINE => {
            // Constant Bandwidth Server: charge the running deadline task's
            // budget; when exhausted, advance its server deadline by a period,
            // replenish the budget and park it until the new deadline.
            let elapsed = now.saturating_sub(inner.sched_charge_tick);
            inner.sched_charge_tick = now;
            inner.dl_budget_ticks = inner.dl_budget_ticks.saturating_sub(elapsed);
            if inner.dl_budget_ticks == 0 {
                let period = inner.dl_period_ticks.max(1);
                inner.dl_server_deadline_tick =
                    inner.dl_server_deadline_tick.saturating_add(period);
                inner.dl_throttled = true;
                let wake_ms = sched::ticks_to_ms_ceil(inner.dl_server_deadline_tick)
                    .max(crate::timer::get_time_ms() + 1);
                drop(inner);
                park_current_until(wake_ms);
                return TimerTickAction::Parked;
            }
            TimerTickAction::None
        }
        sched::SCHED_FIFO | sched::SCHED_RR => {
            let elapsed = now.saturating_sub(inner.sched_charge_tick) as u64;
            inner.sched_charge_tick = now;
            drop(inner);
            if manager::account_rt_tick(now, elapsed) {
                TimerTickAction::Reschedule
            } else {
                TimerTickAction::None
            }
        }
        _ => {
            let elapsed = now.saturating_sub(inner.sched_charge_tick) as u64;
            sched::charge_runtime(&mut inner, now as u64);
            let vruntime = inner.vruntime;
            drop(inner);
            manager::charge_active_group(elapsed);
            manager::advance_fair_floor(vruntime);
            TimerTickAction::None
        }
    }
}

/// Park the current task until `wake_ms` (used by SCHED_DEADLINE budget
/// exhaustion). The timer wakes it through the normal blocked-task path.
fn park_current_until(wake_ms: usize) {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let now = crate::arch::read_ticks();
    inner.cpu_usage.deschedule(now as u64);
    inner.task_status = TaskStatus::Blocking;
    task.wake_permit.store(false, core::sync::atomic::Ordering::SeqCst);
    let task_cx_ptr = &mut inner.task_cx as *mut TaskContext;
    drop(inner);
    let _ = take_current_task();
    crate::timer::add_timer(wake_ms, Arc::clone(&task));
    processor::schedule_with_action(task_cx_ptr, Some(processor::PostSwitch::Parked(task)));
}

/// Explicit `sched_yield`: forfeit the remainder of the current request so
/// another runnable task gets the CPU even if our vruntime is still lowest.
pub(crate) fn yield_current() {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let last_charge = inner.sched_charge_tick;
    sched::forfeit_current_slice(&mut inner);
    let vruntime = inner.vruntime;
    drop(inner);
    let elapsed = crate::arch::read_ticks().saturating_sub(last_charge) as u64;
    manager::charge_active_group(elapsed);
    // A yield alone must also lift the floor; otherwise a later wakeup is
    // placed behind the forfeited vruntime and gets a long solo-run credit.
    manager::advance_fair_floor(vruntime);
    suspend_current_and_run_next();
}

pub fn exit_current_and_run_next(exit_code: i32) {
    exit_current_with_status(exit_code, exit_code << 8, false);
}

pub fn exit_current_group(exit_code: i32) {
    exit_current_with_status(exit_code, exit_code << 8, true);
}

pub fn exit_current_by_signal(signal: i32) {
    exit_current_with_status(-signal, signal, true);
}

fn exit_current_with_status(exit_code: i32, wait_status: i32, group: bool) {
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let (tid, clear_child_tid, has_robust) = {
        let inner = task.inner_exclusive_access();
        (inner.res.as_ref().unwrap().tid, inner.clear_child_tid, inner.robust_list != 0)
    };
    if has_robust || clear_child_tid != 0 {
        let token = process.get_user_token();
        if has_robust {
            crate::syscall::futex::exit_robust_list(&task, token);
        }
        // A shared mapping or multi-threaded exit may have a waiter on clear_child_tid.
        if clear_child_tid != 0 && crate::mm::clear_child_tid(&process, token, clear_child_tid) {
            crate::syscall::futex::wake_one(token, clear_child_tid);
        }
    }
    let linux_thread = task.linux_thread.load(core::sync::atomic::Ordering::Acquire);
    let files = task.take_files_binding();
    crate::syscall::lock::clear_record_waiter(task.linux_tid());
    // Close outside task/PCB locks and before removing the CPU's current task.
    drop(files);
    drop(task.take_fs_context());
    task.inner_exclusive_access().cpu_usage.deschedule(crate::arch::read_ticks() as u64);
    drop(take_current_task());
    sched::deadline_release(&task);
    groups::leave(&task);
    let (notify_group, last_thread, status, file, reservation, _vfork_completion) = {
        let mut process_inner = process.inner_exclusive_access();
        let exec_terminating = task.exec_terminate.load(core::sync::atomic::Ordering::Acquire);
        let notify = (group || tid == 0 && process_inner.legacy_thread_exit && !exec_terminating)
            && process_inner.group_exit.is_none();
        if notify {
            process_inner.group_exit = Some((exit_code, wait_status));
            process.group_exited.store(true, core::sync::atomic::Ordering::Release);
        }
        let mut memory = process.memory_exclusive_access();
        let mut task_inner = task.inner_exclusive_access();
        // Account this thread before marking it dead. A concurrent group
        // snapshot sees either the live TCB or its contribution here, not both.
        process_inner.retired_cpu += task_inner.cpu_usage.off_cpu_total();
        task_inner.exit_code = Some(exit_code);
        task_inner.pending_signals = 0;
        task_inner.signal_info.clear();
        if let Some(res) = task_inner.res.as_mut() {
            res.release_mappings(&mut memory.space);
        }
        drop(memory);
        task_inner.buffered_io = None;
        task_inner.user_io_frames.clear();
        let file = task_inner.user_io_file.take();
        let reservation = task_inner.fd_reservation.take();
        let vfork_completion = task_inner.vfork_completion.take();
        drop(task_inner);
        // Mark the exit and count surviving threads in the same PCB critical section.
        let last_thread = process_inner.thread_count() == 0;
        if !last_thread && linux_thread {
            drop(process_inner.tasks[tid].take());
        }
        (notify, last_thread, process_inner.group_exit.unwrap_or((exit_code, wait_status)), file, reservation, vfork_completion)
    };
    drop(reservation);
    drop(file);
    if let Some(completion) = _vfork_completion {
        completion.complete();
    }
    if notify_group && !last_thread {
        crate::syscall::signal::terminate_thread_group(&process);
    }
    if last_thread {
        let (exit_code, wait_status) = status;
        process.flush_tty();
        let pid = process.getpid();
        if pid == IDLE_PID {
            #[cfg(feature = "sched_switch_stats")]
            processor::report_switch_stats();
            let _ = crate::fs::sync_mounts();
            println!(
                "[kernel] Idle process exit with exit_code {} ...",
                exit_code
            );
            crate::arch::shutdown_with_status(exit_code == 0);
        }
        let mut process_inner = process.inner_exclusive_access();
        crate::syscall::signal::cancel_alarm(pid, &mut process_inner);
        // mark this process as a zombie process
        process_inner.is_zombie = true;
        process_inner.signal_pending = 0;
        process_inner.signal_info.clear();
        let sighand = process_inner.sighand.take();
        // Publish the child's exit event with the UID frozen at exit.
        let uid = process_inner.uid;
        let usage = process_inner.retired_cpu + process_inner.waited_children_cpu;
        process_inner.child_events.publish_exit(wait_status, uid, usage);
        // Take parent handle and release child's PCB lock before locking parent (prevents parent<->child AB-BA deadlock with waitpid).
        let exit_signal = process_inner.exit_signal;
        let parent_proc = process_inner.parent.as_ref().and_then(|p| p.upgrade());
        drop(process_inner);
        drop(sighand);

        if let Some(parent) = parent_proc {
            let (code, status) = if wait_status & 0x7f == 0 {
                (1, (wait_status >> 8) & 0xff) // CLD_EXITED
            } else {
                (2, wait_status & 0x7f) // CLD_KILLED
            };
            let parent_waiters = {
                let mut parent_inner = parent.inner_exclusive_access();
                if exit_signal != 0 {
                    let info = crate::syscall::signal::SignalInfo::child_exit(exit_signal, pid, code, status);
                    crate::syscall::signal::queue_process_signal(&mut parent_inner, info);
                }
                parent_inner.child_waiters.clone()
            };
            parent_waiters.wake_all(PollEvents::all());
        }

        let mut process_inner = process.inner_exclusive_access();
        let mut pdeath_targets: Vec<(Arc<ProcessControlBlock>, usize)> = Vec::new();
        if !process_inner.children.is_empty() {
            // No wait claim from this parent can survive its last thread.
            let children = core::mem::take(&mut process_inner.children);
            drop(process_inner);
            let mut initproc_inner = INITPROC.inner_exclusive_access();
            let reaper = initproc_inner.tasks.iter().flatten().find(|task| {
                task.inner_exclusive_access().exit_code.is_none()
            }).cloned();
            for mut relation in children {
                let child = &relation.process;
                let sig = {
                    let mut ci = child.inner_exclusive_access();
                    ci.parent = Some(Arc::downgrade(&INITPROC));
                    ci.exit_signal = 17;
                    if !ci.is_zombie && ci.pdeathsig != 0 {
                        Some(ci.pdeathsig as usize)
                    } else {
                        None
                    }
                };
                if let Some(sig) = sig {
                    pdeath_targets.push((Arc::clone(child), sig));
                }
                relation.adopt(reaper.as_ref());
                initproc_inner.children.push(relation);
            }
            let init_waiters = initproc_inner.child_waiters.clone();
            drop(initproc_inner);
            init_waiters.wake_all(PollEvents::all());
            process_inner = process.inner_exclusive_access();
        }
        let exit_uid = process_inner.uid;

        // deallocate user res (including tid/trap_cx/ustack) of all threads
        // it has to be done before we dealloc the whole memory_set
        // otherwise they will be deallocated twice
        let mut recycle_res = Vec::<TaskUserRes>::new();
        let mut pinned_files = Vec::new();
        let mut reservations = Vec::new();
        let mut file_bindings = Vec::new();
        for task in process_inner.tasks.iter().filter(|t| t.is_some()) {
            let task = task.as_ref().unwrap();
            // Unlink waits before dropping an in-flight file, which can wake its peer.
            remove_inactive_task(Arc::clone(&task));
            let mut task_inner = task.inner_exclusive_access();
            task_inner.buffered_io = None;
            task_inner.user_io_frames.clear();
            pinned_files.extend(task_inner.user_io_file.take());
            reservations.extend(task_inner.fd_reservation.take());
            if let Some(res) = task_inner.res.take() {
                recycle_res.push(res);
            }
            drop(task_inner);
            file_bindings.extend(task.take_files_binding());
        }
        // dealloc_tid and dealloc_user_res require access to PCB inner, so we
        // need to collect those user res first, then release process_inner
        // for now to avoid deadlock/double borrow problem.
        drop(process_inner);
        recycle_res.clear();
        drop(reservations);
        drop(pinned_files);
        drop(file_bindings);

        let mut process_inner = process.inner_exclusive_access();
        process_inner.cmdline = None;
        // deallocate other data in user space i.e. program code/data section
        let old_shm = process.recycle_memory_if_exclusive();
        // remove all tasks
        process_inner.tasks.clear();
        drop(process_inner);
        for (child, sig) in pdeath_targets {
            crate::syscall::signal::send_process_signal(&child, sig, pid, exit_uid);
        }
        crate::syscall::sysvipc::on_process_exit(pid, &old_shm);
    }
    drop(process);
    // Retain the current stack even if another hart removes the task from the PCB.
    let mut _unused = TaskContext::zero_init();
    processor::schedule_with_action(&mut _unused as *mut _, Some(processor::PostSwitch::Recycle(task)));
}

lazy_static! {
    pub static ref INITPROC: Arc<ProcessControlBlock> = {
        #[cfg(feature = "oscomp_runner")]
        let runner = include_bytes!(env!("OSCOMP_RUNNER_ELF"));
        #[cfg(feature = "oscomp_runner")]
        if crate::fs::has_ext4() && crate::fs::exists("musl/basic_testcode.sh") {
            return ProcessControlBlock::new(crate::fs::Executable::Embedded(runner), None);
        }
        // 测试盘上有 run_tests 标记时，改为启动自动跑测的 autorun
        // 盘里有 oscomp_runner 就交给它去跑 *_testcode.sh
        let name = if crate::fs::exists("oscomp_runner") {
            "oscomp_runner"
        } else if crate::fs::exists("run_tests") {
            "autorun"
        } else if crate::fs::exists("initproc") {
            "initproc"
        } else {
            #[cfg(feature = "oscomp_runner")]
            if crate::fs::has_ext4() {
                if let Ok(cwd) = crate::fs::working_directory("musl") {
                    let process = ProcessControlBlock::new(crate::fs::Executable::Embedded(runner), None);
                    let fs = process.inner_exclusive_access().tasks[0]
                        .as_ref().unwrap().fs_context().unwrap();
                    fs.set_cwd(cwd);
                    return process;
                }
            }
            panic!("missing init executable");
        };
        ProcessControlBlock::new(crate::fs::open_executable(name).expect("missing init executable"), Some(name))
    };
}

pub(crate) fn spawn_kernel_worker(process: Arc<ProcessControlBlock>, entry: usize) {
    if let Some(task) = TaskControlBlock::new_kernel_thread(process, entry) {
        let task = Arc::new(task);
        KERNEL_WORKERS.lock().push(Arc::clone(&task));
        add_task(task);
    }
}

pub fn add_initproc(oscomp_group: Option<&str>) {
    let initproc = INITPROC.clone();
    #[cfg(feature = "oscomp_runner")]
    if let Some(group) = oscomp_group {
        if crate::fs::has_ext4() && crate::fs::exists("musl/basic_testcode.sh") {
            initproc.set_initial_args(&["oscomp_runner", group]);
        }
    }
    #[cfg(not(feature = "oscomp_runner"))]
    let _ = oscomp_group;
    // Publish the task only after its working directory and startup arguments
    // are ready. Another CPU can steal it as soon as it is enqueued.
    let task = initproc.inner_exclusive_access().get_task(0);
    add_task(task);
}

/// 进程被 kill(SIGKILL) 后，在内核里的轮询/等待循环中尽快退出。
/// （用户态循环靠时钟中断里的信号检查退出；内核态等待循环必须主动检查）
pub fn check_kill_current() {
    crate::syscall::signal::check_stop_or_fatal_current();
}

/// 当前进程是否给 signo 注册了真的用户 handler（不是 SIG_DFL/SIG_IGN）
pub fn current_has_handler(signo: usize) -> bool {
    (1..=64).contains(&signo)
        && current_process().inner_exclusive_access().signal_action(signo).handler > 1
}

pub fn check_signals_of_current() -> Option<(i32, &'static str)> {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    process_inner.signals.check_error()
}

pub fn remove_inactive_task(task: Arc<TaskControlBlock>) {
    crate::syscall::futex::remove_task(&task);
    remove_task(Arc::clone(&task));
    remove_timer(Arc::clone(&task));
}
