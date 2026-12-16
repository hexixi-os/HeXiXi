use super::sched::{self, ReadyKey, YieldCheck};
use super::task::ReadyNode;
use super::{
    ProcessControlBlock, TaskContext, TaskControlBlock, TaskControlBlockInner, TaskStatus,
};
use crate::sync::{IrqSpinLock, PerCpu, RwSpinLock};
use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};
use hx_sched::{select_cpu, QueueEntry, VtimeQueue};
use lazy_static::*;

/// Per-CPU ready queue: an RT priority map plus the EEVDF-lite fair queue.
/// RT policies are ordered by priority (larger number first) and FIFO within
/// one priority; RR additionally preempts on the per-task quantum.
struct LocalRunQueue {
    fair: VtimeQueue<Option<Arc<TaskControlBlock>>>,
    rt: BTreeMap<(u32, u64), QueueEntry<Option<Arc<TaskControlBlock>>>>,
    rt_seq: u64,
}

impl LocalRunQueue {
    fn new() -> Self {
        Self { fair: VtimeQueue::new(), rt: BTreeMap::new(), rt_seq: 0 }
    }

    fn len(&self) -> usize {
        self.fair.len() + self.rt.len()
    }

    fn is_empty(&self) -> bool {
        self.fair.is_empty() && self.rt.is_empty()
    }

    fn enqueue_rt(&mut self, priority: u32, node: ReadyNode) -> u64 {
        self.rt_seq = self.rt_seq.wrapping_add(1);
        let seq = self.rt_seq;
        self.rt.insert((priority, seq), node);
        seq
    }

    fn dequeue_rt(&mut self) -> Option<ReadyNode> {
        let priority = self.rt.keys().next_back()?.0;
        let key = *self.rt.range((priority, u64::MIN)..=(priority, u64::MAX)).next()?.0;
        self.rt.remove(&key)
    }

    fn high_rt_priority(&self) -> Option<u32> {
        self.rt.keys().next_back().map(|(priority, _)| *priority)
    }

    fn remove_rt(&mut self, priority: u32, seq: u64) -> Option<ReadyNode> {
        self.rt.remove(&(priority, seq))
    }

    /// Steal the least urgent RT task matching `pred`: lowest priority first,
    /// newest arrival within that priority.
    fn steal_rt_matching(
        &mut self,
        mut pred: impl FnMut(&Option<Arc<TaskControlBlock>>) -> bool,
    ) -> Option<ReadyNode> {
        let mut found: Option<(u32, u64)> = None;
        for (&(priority, seq), node) in self.rt.iter() {
            if !pred(node.value()) {
                continue;
            }
            match found {
                None => found = Some((priority, seq)),
                Some((best_priority, _)) if priority == best_priority => {
                    found = Some((priority, seq))
                }
                Some(_) => break,
            }
        }
        let key = found?;
        self.rt.remove(&key)
    }

    /// Fallback removal when the key was lost (e.g. a concurrent dequeue).
    fn remove_by_task(&mut self, task: &Arc<TaskControlBlock>) -> Option<ReadyNode> {
        let matching = |queued: &Option<Arc<TaskControlBlock>>| {
            queued.as_ref().map_or(false, |queued| Arc::ptr_eq(queued, task))
        };
        if let Some(node) = self.fair.remove(matching) {
            return Some(node);
        }
        let key = self
            .rt
            .iter()
            .find(|(_, node)| matching(node.value()))
            .map(|(key, _)| *key)?;
        self.rt.remove(&key)
    }
}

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
    let rt = sched::is_rt(inner.sched.policy);
    let rt_priority = if rt { sched::rt_priority(&inner.sched) } else { 0 };
    let weight = if rt { 0 } else { sched::fair_weight(&inner.sched) };
    let slice = if rt { 0 } else { sched::slice_raw_ticks(&inner.sched) as u64 };

    let state = CPU_SCHED.get(cpu);
    let mut queue = RUN_QUEUES.get(cpu).lock();
    let first_ready = queue.is_empty();
    if rt {
        let seq = queue.enqueue_rt(rt_priority, node);
        inner.ready_key = Some(ReadyKey::Rt { priority: rt_priority, seq });
    } else {
        let vruntime = inner.vruntime.max(queue.fair.floor());
        inner.vruntime = vruntime;
        let deadline = hx_sched::virtual_deadline(vruntime, slice, weight);
        let key = queue.fair.enqueue(vruntime, deadline, weight, node);
        inner.ready_key = Some(ReadyKey::Fair(key));
        inner.sched_deadline = deadline;
    }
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
        if inner.exit_code.is_some() || (inner.res.is_none() && !task.kernel_thread) {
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
    let key = inner.ready_key.take();
    let mut node = {
        let mut queue = RUN_QUEUES.get(cpu).lock();
        let node = match key {
            Some(ReadyKey::Fair(key)) => queue
                .fair
                .cancel_key(key)
                .or_else(|| queue.remove_by_task(task)),
            Some(ReadyKey::Rt { priority, seq }) => queue
                .remove_rt(priority, seq)
                .or_else(|| queue.remove_by_task(task)),
            None => queue.remove_by_task(task),
        }?;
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
    let node = queue
        .dequeue_rt()
        .or_else(|| queue.fair.dequeue().map(|(_, node)| node))?;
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
        let eligible = |task: &Option<Arc<TaskControlBlock>>| {
            task.as_ref().map_or(false, |task| {
                task.ready_affinity.load(Ordering::Relaxed) & local_bit != 0
            })
        };
        let node = queue
            .fair
            .steal_back_matching(eligible)
            .or_else(|| queue.steal_rt_matching(eligible));
        if let Some(node) = node {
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
        inner.ready_key = None;
        inner.ready_node = Some(node);
        if inner.exit_code.is_some()
            || (inner.res.is_none() && !task.kernel_thread)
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
        let now = crate::arch::read_ticks();
        inner.sched_dispatch_tick = now;
        inner.sched_charge_tick = now;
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
        let (queued, fair_floor) = {
            let queue = RUN_QUEUES.get(cpu).lock();
            (queue.len(), queue.fair.floor())
        };
        let _ = writeln!(
            snapshot,
            "cpu{} dispatches={} steals={} ipi_wakes={} migrations={} idle_entries={} queued={} fair_floor={}",
            cpu,
            state.dispatches.load(Ordering::Relaxed),
            state.steals.load(Ordering::Relaxed),
            state.ipi_wakes.load(Ordering::Relaxed),
            state.migrations.load(Ordering::Relaxed),
            state.idle_entries.load(Ordering::Relaxed),
            queued,
            fair_floor
        );
    }
    snapshot.into_bytes()
}

/// Lift the local fair-queue floor to the running task's virtual runtime so a
/// later wakeup is not placed behind work that ran alone for a long time.
pub(super) fn advance_fair_floor(vruntime: u64) {
    let mut queue = RUN_QUEUES.current().lock();
    // Like CFS min_vruntime: the floor tracks the minimum virtual runtime
    // among runnable entities (the running task and the queued minimum), not
    // just the running task. Raising it past a queued lower vruntime would
    // otherwise clamp that task on its next enqueue and destroy its weight share.
    let target = match queue.fair.min_vruntime() {
        Some(queued) => vruntime.min(queued),
        None => vruntime,
    };
    queue.fair.advance_floor(target);
}

/// Decide whether the running task should give way to a ready task on this CPU.
pub(super) fn should_yield(check: &YieldCheck) -> bool {
    let queue = RUN_QUEUES.current().lock();
    let highest_rt = queue.high_rt_priority();
    if sched::is_rt(check.policy) {
        if let Some(priority) = highest_rt {
            if priority > check.priority {
                return true;
            }
        }
        return sched::is_rr(check.policy) && check.elapsed >= check.slice as u64;
    }
    if highest_rt.is_some() {
        return true;
    }
    if check.elapsed >= check.slice as u64 {
        return true;
    }
    queue
        .fair
        .min_eligible_deadline()
        .map_or(false, |deadline| deadline < check.deadline)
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
    map.get(&pid).map(Arc::clone)
}

pub(crate) fn process_ids() -> alloc::vec::Vec<usize> {
    PID2PCB.read().keys().copied().collect()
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

/// Truncate holds the kernel lock and has released its file borrow.
pub(crate) fn invalidate_file_pages(identity: (u64, u64), first_invalid: usize) {
    for process in PID2PCB.read().values() {
        process.memory_exclusive_access().space.invalidate_file_pages(identity, first_invalid);
    }
}

pub(crate) fn has_shared_writable_mapping(identity: (u64, u64)) -> bool {
    for process in PID2PCB.read().values() {
        let inner = process.inner_exclusive_access();
        if !inner.is_zombie && process.memory_exclusive_access().space.has_shared_writable_mapping(identity) {
            return true;
        }
    }
    false
}

pub(crate) fn mount_is_busy(root: &Arc<hx_vfs_core::Dentry>, dev: Option<u64>) -> bool {
    let processes: Vec<_> = PID2PCB.read().values().cloned().collect();
    for process in processes {
        let inner = process.inner_exclusive_access();
        if inner.is_zombie {
            continue;
        }
        let contexts: Vec<_> = inner.tasks.iter().flatten().filter_map(|task| task.fs_context()).collect();
        let tables = inner.file_tables();
        if dev.map_or(false, |device| process.memory_exclusive_access().space.has_device_mapping(device)) {
            return true;
        }
        drop(inner);
        if contexts.iter().any(|fs| {
            let (cwd, task_root) = fs.directories();
            cwd.path_from(root).is_some() || task_root.path_from(root).is_some()
        }) {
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
