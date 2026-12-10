use super::task::ReadyNode;
use super::{
    ProcessControlBlock, TaskContext, TaskControlBlock, TaskControlBlockInner, TaskStatus,
};
use crate::sync::{IrqSpinLock, PerCpu, RwSpinLock};
use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};
use hx_sched::{select_cpu, FifoRunQueue, RunQueue};
use lazy_static::*;

type LocalRunQueue = FifoRunQueue<Option<Arc<TaskControlBlock>>>;

#[derive(Default)]
struct CpuSched {
    queued: AtomicUsize,
    is_idle: AtomicBool,
    running: AtomicBool,
    dispatches: AtomicUsize,
    steals: AtomicUsize,
    ipi_wakes: AtomicUsize,
    migrations: AtomicUsize,
    idle_entries: AtomicUsize,
}

lazy_static! {
    static ref RUN_QUEUES: PerCpu<IrqSpinLock<LocalRunQueue>> =
        PerCpu::new_with(|_| IrqSpinLock::new_leveled(LocalRunQueue::new(), 7, "Scheduler run queue"));
    static ref CPU_SCHED: PerCpu<CpuSched> = PerCpu::new_default();
    pub static ref PID2PCB: RwSpinLock<BTreeMap<usize, Arc<ProcessControlBlock>>> =
        RwSpinLock::new_leveled(BTreeMap::new(), 0, "PID2PROCESS");
}

struct EnqueueTarget {
    cpu: usize,
    wake_idle: bool,
    first_ready: bool,
}

// All queue operations move an already allocated node. No locks, allocation or
// task destructors are allowed under a RunQueue guard.
fn enqueue_locked(
    task: &Arc<TaskControlBlock>,
    inner: &mut TaskControlBlockInner,
) -> EnqueueTarget {
    let local = crate::arch::hart_id();
    let last = if inner.last_cpu == usize::MAX {
        local
    } else {
        inner.last_cpu
    };
    let eligible = inner.cpu_affinity & crate::arch::online_hart_mask();
    let cpu = select_cpu(eligible, last, |cpu| {
        let state = CPU_SCHED.get(cpu);
        state.queued.load(Ordering::Relaxed) + usize::from(state.running.load(Ordering::Relaxed))
    })
    .expect("runnable task without an eligible CPU");
    let mut node = inner.ready_node.take().expect("ready node already in use");
    *node.value_mut() = Some(Arc::clone(task));
    inner.queued_cpu = Some(cpu);

    let state = CPU_SCHED.get(cpu);
    let mut queue = RUN_QUEUES.get(cpu).lock();
    let first_ready = queue.is_empty();
    queue.enqueue(node);
    state.queued.store(queue.len(), Ordering::Release);
    let wake_idle = cpu != local && state.is_idle.swap(false, Ordering::Relaxed);
    EnqueueTarget {
        cpu,
        wake_idle,
        first_ready,
    }
}

fn notify_enqueue(target: EnqueueTarget) {
    if target.cpu == crate::arch::hart_id() {
        crate::timer::arm_within_ms(10);
    } else if target.wake_idle || target.first_ready {
        if target.wake_idle {
            CPU_SCHED
                .get(target.cpu)
                .ipi_wakes
                .fetch_add(1, Ordering::Relaxed);
        }
        // A busy CPU may have programmed its timer while it was running alone.
        #[cfg(feature = "smp")]
        crate::arch::send_ipi(1 << target.cpu);
    }
}

pub fn add_task(task: Arc<TaskControlBlock>) {
    let placement = {
        let mut inner = task.inner_exclusive_access();
        if inner.exit_code.is_some() || inner.res.is_none() {
            return;
        }
        debug_assert!(!inner.on_cpu && inner.task_status == TaskStatus::Ready);
        enqueue_locked(&task, &mut inner)
    };
    notify_enqueue(placement);
}

fn detach_queued(
    task: &Arc<TaskControlBlock>,
    inner: &mut TaskControlBlockInner,
) -> Option<Arc<TaskControlBlock>> {
    let cpu = inner.queued_cpu?;
    let mut node = {
        let mut queue = RUN_QUEUES.get(cpu).lock();
        let node = queue.remove(|queued| Arc::ptr_eq(queued.as_ref().unwrap(), task))?;
        CPU_SCHED
            .get(cpu)
            .queued
            .store(queue.len(), Ordering::Relaxed);
        node
    };
    inner.queued_cpu = None;
    let queued = node.value_mut().take();
    inner.ready_node = Some(node);
    queued
}

pub fn remove_task(task: Arc<TaskControlBlock>) {
    clear_wait_tokens(&task);
    let removed = detach_queued(&task, &mut task.inner_exclusive_access());
    drop(removed);
}

pub(crate) fn task_affinity(task: &TaskControlBlock) -> SysResult {
    let inner = task.inner_exclusive_access();
    if inner.exit_code.is_some() || inner.res.is_none() {
        return Err(Errno::ESRCH);
    }
    Ok(inner.cpu_affinity)
}

pub(crate) fn set_task_affinity(task: &Arc<TaskControlBlock>, mask: usize) -> SysResult<()> {
    let mut inner = task.inner_exclusive_access();
    if inner.exit_code.is_some() || inner.res.is_none() {
        return Err(Errno::ESRCH);
    }
    task.publish_affinity(&mut inner, mask);
    if inner.on_cpu && mask & (1 << inner.last_cpu) == 0 {
        #[cfg(feature = "smp")]
        let old_cpu = inner.last_cpu;
        drop(inner);
        // Remote migration is enforced at the return-to-user boundary.
        #[cfg(feature = "smp")]
        if old_cpu != crate::arch::hart_id() {
            crate::arch::send_ipi(1 << old_cpu);
        }
    } else if inner.queued_cpu.map_or(false, |cpu| mask & (1 << cpu) == 0) {
        // A concurrent dequeue may already own the node. Its dispatcher rechecks
        // this mask under the TCB lock and requeues it if necessary.
        if let Some(removed) = detach_queued(task, &mut inner) {
            let placement = enqueue_locked(task, &mut inner);
            drop(inner);
            drop(removed);
            notify_enqueue(placement);
        }
    }
    Ok(())
}

fn dequeue() -> Option<ReadyNode> {
    let state = CPU_SCHED.current();
    let mut queue = RUN_QUEUES.current().lock();
    let node = queue.dequeue()?;
    state.queued.store(queue.len(), Ordering::Relaxed);
    Some(node)
}

fn steal() -> Option<ReadyNode> {
    let local = crate::arch::hart_id();
    let local_bit = 1 << local;
    let online = crate::arch::online_hart_mask();
    for offset in 1..crate::sync::MAX_CPUS {
        let cpu = (local + offset) % crate::sync::MAX_CPUS;
        if online & (1 << cpu) == 0 || CPU_SCHED.get(cpu).queued.load(Ordering::Relaxed) == 0 {
            continue;
        }
        let Some(mut queue) = RUN_QUEUES.get(cpu).try_lock() else { continue };
        if let Some(node) = queue.steal_back_matching(|task| {
            task.as_ref()
                .unwrap()
                .ready_affinity
                .load(Ordering::Relaxed)
                & local_bit
                != 0
        }) {
            CPU_SCHED
                .get(cpu)
                .queued
                .store(queue.len(), Ordering::Relaxed);
            drop(queue);
            CPU_SCHED.current().steals.fetch_add(1, Ordering::Relaxed);
            return Some(node);
        }
    }
    None
}

pub(super) fn fetch_task() -> Option<(Arc<TaskControlBlock>, *const TaskContext)> {
    let cpu = crate::arch::hart_id();
    loop {
        let mut node = dequeue().or_else(steal)?;
        let task = node.value_mut().take().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.queued_cpu = None;
        inner.ready_node = Some(node);
        if inner.exit_code.is_some()
            || inner.res.is_none()
            || inner.task_status != TaskStatus::Ready
        {
            continue;
        }
        if inner.cpu_affinity & (1 << cpu) == 0 {
            let placement = enqueue_locked(&task, &mut inner);
            drop(inner);
            notify_enqueue(placement);
            continue;
        }
        let state = CPU_SCHED.current();
        if inner.last_cpu != usize::MAX && inner.last_cpu != cpu {
            state.migrations.fetch_add(1, Ordering::Relaxed);
        }
        inner.last_cpu = cpu;
        debug_assert!(!inner.on_cpu);
        inner.on_cpu = true;
        inner.pending_wakeup = false;
        inner.task_status = TaskStatus::Running;
        let context = &inner.task_cx as *const TaskContext;
        drop(inner);
        state.running.store(true, Ordering::Relaxed);
        state.dispatches.fetch_add(1, Ordering::Relaxed);
        return Some((task, context));
    }
}

pub fn has_ready_task() -> bool {
    CPU_SCHED.current().queued.load(Ordering::Acquire) != 0
}

pub(super) fn finish_dispatch() {
    CPU_SCHED.current().running.store(false, Ordering::Relaxed);
}

pub(super) fn publish_idle() -> bool {
    let state = CPU_SCHED.current();
    let queue = RUN_QUEUES.current().lock();
    if !queue.is_empty() {
        return false;
    }
    // Serialized with target enqueues. A racing enqueue either appears above
    // or observes this flag and leaves a pending IPI.
    state.is_idle.store(true, Ordering::Relaxed);
    true
}

pub(super) fn record_idle_entry() {
    CPU_SCHED
        .current()
        .idle_entries
        .fetch_add(1, Ordering::Relaxed);
}

pub(super) fn clear_idle() {
    CPU_SCHED.current().is_idle.store(false, Ordering::Relaxed);
}

#[cfg(feature = "sched_switch_stats")]
pub(super) fn dispatch_count() -> usize {
    (0..crate::sync::MAX_CPUS)
        .map(|cpu| CPU_SCHED.get(cpu).dispatches.load(Ordering::Relaxed))
        .sum()
}

pub(crate) fn schedstat() -> Vec<u8> {
    let mut snapshot = String::new();
    let mut online = crate::arch::online_hart_mask();
    while online != 0 {
        let cpu = online.trailing_zeros() as usize;
        online &= online - 1;
        let state = CPU_SCHED.get(cpu);
        let _ = writeln!(
            snapshot,
            "cpu{} dispatches={} steals={} ipi_wakes={} migrations={} idle_entries={}",
            cpu,
            state.dispatches.load(Ordering::Relaxed),
            state.steals.load(Ordering::Relaxed),
            state.ipi_wakes.load(Ordering::Relaxed),
            state.migrations.load(Ordering::Relaxed),
            state.idle_entries.load(Ordering::Relaxed)
        );
    }
    snapshot.into_bytes()
}

pub(crate) fn clear_wait_tokens(task: &TaskControlBlock) {
    let tokens = {
        let mut inner = task.inner_exclusive_access();
        inner.wait_interruptible = false;
        core::mem::take(&mut inner.wait_tokens)
    };
    drop(tokens);
}

pub(crate) fn interrupt_blocked_wait(task: &Arc<TaskControlBlock>) {
    task.wake_permit.store(true, Ordering::SeqCst);
    let waiting = {
        let inner = task.inner_exclusive_access();
        !inner.job_parked && inner.wait_interruptible
    };
    if waiting {
        wake_blocked_task(Arc::clone(task));
    }
}

pub(crate) fn wake_blocked_task(task: Arc<TaskControlBlock>) {
    let mut inner = task.inner_exclusive_access();
    if inner.task_status == TaskStatus::Blocking && !inner.job_parked && inner.exit_code.is_none() {
        inner.task_status = TaskStatus::Ready;
        if inner.on_cpu {
            // The owning hart is still switching out; defer enqueue until it lands on its idle stack.
            inner.pending_wakeup = true;
            return;
        }
        drop(inner);
        add_task(task);
    }
}

pub fn pid2process(pid: usize) -> Option<Arc<ProcessControlBlock>> {
    let map = PID2PCB.read();
    map.get(&pid).filter(|process| !process.is_reaped()).cloned()
}

pub(crate) fn process_ids() -> alloc::vec::Vec<usize> {
    PID2PCB.read().iter().filter_map(|(&pid, process)| (!process.is_reaped()).then_some(pid)).collect()
}

pub fn tid2task(tid: usize) -> Option<Arc<TaskControlBlock>> {
    PID2PCB.read().values().find_map(|process| {
        process.inner_exclusive_access().tasks.iter().flatten()
            .find(|task| task.linux_tid() == tid)
            .cloned()
    })
}

pub fn insert_into_pid2process(pid: usize, process: Arc<ProcessControlBlock>) {
    PID2PCB.write().insert(pid, process);
}

/// Retire only this instance; a stale reference may not delete a different PCB.
pub(super) fn retire_process(process: &Arc<ProcessControlBlock>) {
    debug_assert!(process.is_reaped());
    let pid = process.getpid();
    let removed = {
        let mut map = PID2PCB.write();
        if map.get(&pid).map_or(false, |entry| Arc::ptr_eq(entry, process)) {
            map.remove(&pid)
        } else {
            None
        }
    };
    debug_assert!(removed.is_some(), "reaped child missing from PID registry");
    drop(removed);
}

/// A shared address space only needs one invalidation even if several TGIDs
/// point to it. Keep references so the pointer identity cannot be recycled.
fn live_address_spaces() -> Vec<Arc<crate::mm::Mm>> {
    let mut mms: Vec<_> = PID2PCB.read().values().filter_map(|p| p.mm()).collect();
    mms.sort_unstable_by_key(|mm| Arc::as_ptr(mm) as usize);
    mms.dedup_by(|a, b| Arc::ptr_eq(a, b));
    mms
}

pub(crate) fn invalidate_file_pages(identity: (u64, u64), first_invalid: usize) {
    for mm in live_address_spaces() {
        mm.lock().memory_set.invalidate_file_pages(identity, first_invalid);
    }
}

pub(crate) fn has_shared_writable_mapping(identity: (u64, u64)) -> bool {
    live_address_spaces().iter().any(|mm| mm.lock().memory_set.has_shared_writable_mapping(identity))
}

pub(crate) fn mount_is_busy(root: &Arc<hx_vfs_core::Dentry>, dev: Option<u64>) -> bool {
    let processes: Vec<_> = PID2PCB.read().values().cloned().collect();
    for process in processes {
        let inner = process.inner_exclusive_access();
        if inner.is_zombie {
            continue;
        }
        let mm = inner.mm.clone();
        let contexts: Vec<_> = inner.tasks.iter().flatten().filter_map(|task| task.fs_context()).collect();
        let tables = inner.file_tables();
        drop(inner);
        if contexts.iter().any(|fs| {
            let (cwd, task_root) = fs.directories();
            cwd.path_from(root).is_some() || task_root.path_from(root).is_some()
        }) {
            return true;
        }
        if dev.map_or(false, |device| mm.map_or(false, |mm| mm.lock().memory_set.has_device_mapping(device))) {
            return true;
        }
        for file in tables.iter().flat_map(|table| table.open_files(|_| true)) {
            if file.dentry().map_or(false, |dentry| dentry.path_from(root).is_some()) {
                return true;
            }
            if dev.map_or(false, |dev| file.filesystem().is_none()
                && crate::fs::file_identity(file.as_ref()).map_or(false, |(file_dev, _)| file_dev == dev)) {
                return true;
            }
        }
    }
    false
}
