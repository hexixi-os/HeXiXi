//! Serialized EXT4 transaction jobs (J0).
//!
//! J0 is deliberately a *single-owner* design: callers enqueue a small owned job
//! and wait on its per-job result, while one kernel worker performs the old
//! locked operation.  The job buffer is owned by the job, so a caller may sleep
//! without keeping any EXT4 lock or borrowing its stack.
//!
//! The queue is bounded.  Submitting to a full queue parks the submitter on a
//! WaitQueue (without holding the queue spinlock); the worker wakes one or more
//! submitters whenever it removes a job.

use super::Ext4Storage;
use super::super::page_cache::{CacheTxnOps, InodePageCache};
use crate::fs::qos::IoClass;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};
use hx_sync::{IrqSpinLock, PollEvents, WaitQueue};
use hx_vfs_core::{CreateSpec, MetaPatch};

/// Maximum number of accepted-but-not-started jobs.  The running job is not
/// counted, so at most `CAPACITY + 1` jobs can be alive in the worker.
pub(crate) const JOB_QUEUE_CAPACITY: usize = 64;
const MAX_BACKGROUND_STREAK: u8 = 4;
/// Fairness bounds: priority may not let a continuous stream of Critical/Normal
/// jobs starve a queued lower-class job (a starved Background writeback job can
/// hold an inode reservation and turn into a foreground fsync stall).
const MAX_FOREGROUND_SKIP_BACKGROUND: u8 = 4;
const MAX_CRITICAL_STREAK: u8 = 4;

/// Result value carried by a transaction job.  The enum keeps a single
/// `JobResult` type usable by the future job kinds in design §6 without
/// forcing a separate wait queue per return type.
#[derive(Clone)]
pub(crate) enum JobValue {
    Inode(super::Inode),
    Links(u16),
    Unlink { ino: u32, links: u16, is_dir: bool },
    Rename(Option<(u32, u16, bool)>),
    Count(usize),
    Unit,
}

struct JobResultState {
    result: Option<SysResult<JobValue>>,
    completions: u32,
}

/// Completion object shared by the submitting task and the EXT4 worker.
///
/// `complete` is idempotent with respect to the queued result: only the first
/// completion is published, later completions are counted for diagnostics and
/// must not overwrite the value or wake waiters a second time.
pub(crate) struct JobResult {
    state: IrqSpinLock<JobResultState>,
    pub(crate) waiters: WaitQueue,
}

impl JobResult {
    pub(crate) fn new() -> Self {
        Self {
            state: IrqSpinLock::new_leveled(
                JobResultState {
                    result: None,
                    completions: 0,
                },
                6,
                "EXT4 job result",
            ),
            waiters: WaitQueue::new(),
        }
    }

    pub(crate) fn complete(&self, result: SysResult<JobValue>) -> bool {
        let published = {
            let mut state = self.state.lock();
            state.completions = state.completions.saturating_add(1);
            if state.result.is_none() {
                state.result = Some(result);
                true
            } else {
                false
            }
        };
        if published {
            self.waiters.wake_all(PollEvents::all());
        }
        published
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.state.lock().result.is_some()
    }

    pub(crate) fn value(&self) -> Option<SysResult<JobValue>> {
        self.state.lock().result.clone()
    }

    #[allow(dead_code)] // Read by the host ext4 queue probe.
    pub(crate) fn completion_count(&self) -> u32 {
        self.state.lock().completions
    }

    #[cfg(target_os = "none")]
    pub(super) fn wait(&self) -> SysResult<JobValue> {
        self.waiters.wait_until_uninterruptible(|| self.is_complete());
        self.value()
            .unwrap_or(Err(Errno::EIO))
    }
}

pub(crate) enum JobKind {
    WriteRange {
        storage: Weak<Ext4Storage>,
        ino: u32,
        offset: u64,
        data: Box<[u8]>,
    },
    Truncate {
        storage: Weak<Ext4Storage>,
        ino: u32,
        size: u64,
    },
    UpdateMeta {
        storage: Weak<Ext4Storage>,
        ino: u32,
        patch: MetaPatch,
    },
    Fallocate {
        storage: Weak<Ext4Storage>,
        ino: u32,
        offset: u64,
        length: u64,
        keep_size: bool,
    },
    Create {
        storage: Weak<Ext4Storage>,
        dir: u32,
        name: Box<str>,
        spec: CreateSpec,
    },
    CreateSymlink {
        storage: Weak<Ext4Storage>,
        dir: u32,
        name: Box<str>,
        target: Box<[u8]>,
        uid: u32,
        gid: u32,
    },
    Link {
        storage: Weak<Ext4Storage>,
        dir: u32,
        name: Box<str>,
        target_ino: u32,
    },
    Unlink {
        storage: Weak<Ext4Storage>,
        dir: u32,
        name: Box<str>,
        is_dir: bool,
    },
    Rename {
        storage: Weak<Ext4Storage>,
        old_dir: u32,
        old_name: Box<str>,
        new_dir: u32,
        new_name: Box<str>,
        flags: u32,
    },
    ReclaimInode {
        storage: Weak<Ext4Storage>,
        ino: u32,
        is_dir: bool,
    },
    /// Ext4 page-cache flush/evict/truncate operations.  These run on the
    /// single transaction owner; the caller only submits and waits, and no
    /// inode writeback reservation is held across their block I/O.
    FlushRange {
        cache: Weak<InodePageCache>,
        start: u64,
        end: u64,
    },
    EvictPages {
        cache: Weak<InodePageCache>,
        max_pages: usize,
        class: Option<IoClass>,
        foreground_priority: bool,
    },
    TruncatePages {
        cache: Weak<InodePageCache>,
        first_drop_page: u64,
    },
    /// Ordered fsync barrier.  A global barrier (`ino == 0`, or `storage:
    /// None` for host queue tests) drains every older EXT4 job; a per-inode
    /// barrier drains only older jobs touching that inode and blocks newer
    /// same-inode jobs.  An eligible per-inode barrier may also be issued
    /// inline by the caller using a fast-barrier reservation.
    Barrier {
        storage: Option<Weak<Ext4Storage>>,
        ino: u32,
    },
}

pub(crate) struct Ext4Job {
    order: u64,
    class: IoClass,
    kind: JobKind,
    result: Arc<JobResult>,
}

impl Ext4Storage {
    /// Queue an fsync barrier and wait.  All EXT4 jobs accepted before this
    /// submission drain before the worker issues the ordered device FLUSH;
    /// jobs accepted afterwards remain behind the barrier in queue order.
    pub(super) fn sync_device_barrier(self: &Arc<Self>, ino: u32) -> SysResult<()> {
        // Fast path: reserve a per-inode barrier order and issue the ordered
        // block FLUSH from this task when no accepted/active job touches the
        // inode. The reservation blocks newer same-inode jobs in the worker
        // scheduler, so this is logically the same Barrier job without paying
        // a worker wakeup/scheduling handoff on every fsync. Unrelated
        // Background jobs may proceed; the block layer's ordered FLUSH holds
        // any request accepted after it and drains every accepted write before
        // it. Pending same-inode work falls back to an actual queued Barrier.
        if let Some(result) = self.txn.try_fast_device_flush(self, ino) {
            return result;
        }
        // Pending same-inode work: fall back to an actual queued Barrier job
        // so the single owner drains those jobs before the device FLUSH.
        match self.submit_txn_job(JobKind::Barrier {
            storage: Some(Arc::downgrade(self)),
            ino,
        })? {
            JobValue::Unit => Ok(()),
            _ => Err(Errno::EINVAL),
        }
    }

    /// Enqueue a job without waiting.  Callers may pipeline several bounded
    /// jobs (for example one-page EvictPages jobs) and then wait for each
    /// result; the single worker still executes them one at a time.
    pub(super) fn submit_txn_job_async(
        self: &Arc<Self>,
        kind: JobKind,
    ) -> Arc<JobResult> {
        self.txn.submit(crate::fs::qos::current_io_class(), kind)
    }

    pub(super) fn wait_txn_job(self: &Arc<Self>, result: &Arc<JobResult>) -> SysResult<JobValue> {
        #[cfg(target_os = "none")]
        {
            if crate::task::current_task().is_none() {
                // Boot-context metadata setup runs before the scheduler owns a
                // current task (and before the worker is spawned); drain its
                // own bounded queue cooperatively instead of parking on a
                // WaitQueue that has no task to wake.
                while !result.is_complete() {
                    if !self.txn.run_one() {
                        return Err(Errno::EIO);
                    }
                }
                result.value().unwrap_or(Err(Errno::EIO))
            } else {
                result.wait()
            }
        }
        #[cfg(not(target_os = "none"))]
        {
            self.txn.wait_host(result)
        }
    }

    /// Enqueue a job in this storage's bounded queue and wait for its own
    /// result.  The caller holds no EXT4 write lock or inode lock while the
    /// worker runs; the job owns every argument that is not Copy.
    pub(super) fn submit_txn_job(
        self: &Arc<Self>,
        kind: JobKind,
    ) -> SysResult<JobValue> {
        let result = self.submit_txn_job_async(kind);
        self.wait_txn_job(&result)
    }
}

// Getter API for queue diagnostics.
#[allow(dead_code)]
impl Ext4Job {
    pub(crate) fn order(&self) -> u64 {
        self.order
    }

    pub(crate) fn class(&self) -> IoClass {
        self.class
    }

    pub(crate) fn result(&self) -> Arc<JobResult> {
        Arc::clone(&self.result)
    }
}

struct QueueState {
    jobs: VecDeque<Arc<Ext4Job>>,
    next_order: u64,
    background_streak: u8,
    foreground_streak: u8,
    critical_streak: u8,
    /// Job currently executing on the single owner (kept out of `jobs`).
    active: Option<Arc<Ext4Job>>,
    /// Inline per-inode barriers already issued by submitting tasks: (order, ino).
    fast_barriers: Vec<(u64, u32)>,
    /// Inodes whose metadata-stable data flush is executing in the submitting
    /// task.  While non-empty, the single owner must not start another job so
    /// a later barrier cannot pass an in-flight inline data write.
    inline_active: Vec<u32>,
}

struct TxnQueueInner {
    state: IrqSpinLock<QueueState>,
    space_waiters: WaitQueue,
    capacity: usize,
}

/// Per-storage bounded job queue.  It is shared with the kernel worker through
/// the registry below on `target_os = "none"`; the host probe drives the same
/// queue explicitly in `run_one` because it has no kernel task scheduler.
pub(crate) struct TxnQueue {
    inner: Arc<TxnQueueInner>,
}

impl TxnQueue {
    pub(crate) fn new() -> Self {
        Self::with_capacity(JOB_QUEUE_CAPACITY)
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(TxnQueueInner {
                state: IrqSpinLock::new_leveled(
                    QueueState {
                        jobs: VecDeque::new(),
                        next_order: 0,
                        background_streak: 0,
                        foreground_streak: 0,
                        critical_streak: 0,
                        active: None,
                        fast_barriers: Vec::new(),
                        inline_active: Vec::new(),
                    },
                    6,
                    "EXT4 txn queue",
                ),
                space_waiters: WaitQueue::new(),
                capacity: capacity.max(1),
            }),
        }
    }

    #[allow(dead_code)] // Part of the queue diagnostic API.
    pub(crate) fn capacity(&self) -> usize {
        self.inner.capacity
    }

    /// Reserve the transaction queue for a metadata-stable in-place data flush
    /// executed by the submitting task.  Only allowed when no older job/barrier
    /// touches this inode (or is a global barrier).  On success all worker job
    /// selection pauses until `end_inline_data_flush` is called.
    pub(crate) fn begin_inline_data_flush(&self, ino: u32) -> bool {
        if ino == 0 {
            return false;
        }
        let mut state = self.inner.state.lock();
        let busy = |job: &Ext4Job| {
            job_touches_ino(&job.kind, ino)
                || matches!(barrier_scope(job), Some(BarrierScope::Global))
        };
        if state.inline_active.contains(&ino)
            || state.active.as_ref().map_or(false, |job| busy(job))
            || state.jobs.iter().any(|job| busy(job))
            || state.fast_barriers.iter().any(|&(_, target)| target == ino)
        {
            return false;
        }
        state.inline_active.push(ino);
        true
    }

    /// Release the inline data-flush reservation and wake the worker so newer
    /// jobs or barriers may be selected in order.
    pub(crate) fn end_inline_data_flush(&self, ino: u32) {
        let removed = {
            let mut state = self.inner.state.lock();
            if let Some(index) = state.inline_active.iter().position(|&x| x == ino) {
                state.inline_active.remove(index);
                true
            } else {
                false
            }
        };
        if removed {
            notify_worker();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn pending_len(&self) -> usize {
        self.inner.state.lock().jobs.len()
    }

    #[allow(dead_code)]
    pub(crate) fn has_pending(&self) -> bool {
        !self.inner.state.lock().jobs.is_empty()
    }

    fn try_place(&self, pending: &mut Option<(IoClass, JobKind)>, result: &Arc<JobResult>) -> bool {
        let mut state = self.inner.state.lock();
        if state.jobs.len() >= self.inner.capacity {
            return false;
        }
        let Some((class, kind)) = pending.take() else {
            return true;
        };
        let order = state.next_order;
        state.next_order = state.next_order.wrapping_add(1);
        state.jobs.push_back(Arc::new(Ext4Job {
            order,
            class,
            kind,
            result: Arc::clone(result),
        }));
        true
    }

    /// Try to enqueue without sleeping.  Returns false when the bounded queue is
    /// full; used by the host queue tests to exercise backpressure
    /// deterministically without needing a second thread.
    #[allow(dead_code)]
    pub(crate) fn try_submit(
        &self,
        class: IoClass,
        kind: JobKind,
        result: Arc<JobResult>,
    ) -> Option<Arc<Ext4Job>> {
        let mut pending = Some((class, kind));
        if !self.try_place(&mut pending, &result) {
            return None;
        }
        let order = self
            .inner
            .state
            .lock()
            .jobs
            .back()
            .map(|job| job.order)
            .unwrap_or(0);
        notify_worker();
        self.inner.state.lock().jobs.iter().find(|job| job.order == order).cloned()
    }

    /// Enqueue a job, waiting (without holding any EXT4 lock) while the bounded
    /// queue is full.  Returns the per-job completion object to wait on.
    pub(crate) fn submit(&self, class: IoClass, kind: JobKind) -> Arc<JobResult> {
        let result = Arc::new(JobResult::new());
        let mut pending = Some((class, kind));
        loop {
            if self.try_place(&mut pending, &result) {
                notify_worker();
                return result;
            }
            // Registering on the space queue happens before try_place is
            // evaluated again, so a dequeue between the failed attempt and the
            // park cannot be lost.
            self.inner
                .space_waiters
                .wait_until_uninterruptible(|| {
                    if self.try_place(&mut pending, &result) {
                        true
                    } else {
                        false
                    }
                });
            if pending.is_none() {
                notify_worker();
                return result;
            }
        }
    }

    /// Pop the next job according to the J0 ordering rules: a pending oldest
    /// barrier forces strict FIFO drain of all earlier jobs; otherwise classes
    /// are served Critical -> Normal -> Background, with a bounded Background
    /// streak so foreground work cannot be starved by a single burst.
    fn pop_next(&self) -> Option<Arc<Ext4Job>> {
        let mut state = self.inner.state.lock();
        let next = select_next(&mut state);
        if let Some(job) = &next {
            state.active = Some(Arc::clone(job));
        }
        drop(state);
        if next.is_some() {
            self.inner.space_waiters.wake_all(PollEvents::all());
        }
        next
    }

    fn execute(job: Arc<Ext4Job>) {
        // Preserve the submitter's block-I/O class inside the single worker;
        // otherwise every migrated write would inherit the worker's SCHED_BATCH
        // class and lose the class priority it had before J0.
        #[cfg(target_os = "none")]
        let previous_class = crate::fs::qos::enter_worker_io_class(job.class);
        let job_context = enter_txn_job_context();
        let result = match &job.kind {
            JobKind::WriteRange {
                storage,
                ino,
                offset,
                data,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.write_file_range_locked_job(*ino, *offset, data)
                })
                .map(JobValue::Inode),
            JobKind::Truncate { storage, ino, size } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.truncate_inode_locked_job(*ino, *size)
                })
                .map(JobValue::Inode),
            JobKind::UpdateMeta { storage, ino, patch } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.update_inode_meta_locked_job(*ino, *patch)
                })
                .map(JobValue::Inode),
            JobKind::Fallocate {
                storage,
                ino,
                offset,
                length,
                keep_size,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.fallocate_inode_locked_job(*ino, *offset, *length, *keep_size)
                })
                .map(JobValue::Inode),
            JobKind::Create {
                storage,
                dir,
                name,
                spec,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.create_child_locked_job(*dir, name, *spec)
                })
                .map(JobValue::Inode),
            JobKind::CreateSymlink {
                storage,
                dir,
                name,
                target,
                uid,
                gid,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.create_symlink_locked_job(*dir, name, target, *uid, *gid)
                })
                .map(JobValue::Inode),
            JobKind::Link {
                storage,
                dir,
                name,
                target_ino,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.link_entry_locked_job(*dir, name, *target_ino)
                })
                .map(JobValue::Links),
            JobKind::Unlink {
                storage,
                dir,
                name,
                is_dir,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.unlink_entry_locked_job(*dir, name, *is_dir)
                })
                .map(|(ino, links, is_dir)| JobValue::Unlink { ino, links, is_dir }),
            JobKind::Rename {
                storage,
                old_dir,
                old_name,
                new_dir,
                new_name,
                flags,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.rename_entry_locked_job(
                        *old_dir,
                        old_name,
                        *new_dir,
                        new_name,
                        *flags,
                    )
                })
                .map(JobValue::Rename),
            JobKind::ReclaimInode {
                storage,
                ino,
                is_dir,
            } => storage
                .upgrade()
                .map_or(Err(Errno::EIO), |storage| {
                    storage.reclaim_unlinked_inode_locked_job(*ino, *is_dir)
                })
                .map(|_| JobValue::Unit),
            JobKind::FlushRange { cache, start, end } => cache
                .upgrade()
                .map_or(Err(Errno::EIO), |cache| {
                    cache.flush_range_inner(*start, *end, false)
                })
                .map(|_| JobValue::Unit),
            JobKind::EvictPages {
                cache,
                max_pages,
                class,
                foreground_priority,
            } => cache.upgrade().map_or(Err(Errno::EIO), |cache| {
                Ok(JobValue::Count(cache.flush_dirty_batch_inner(
                    *max_pages,
                    *class,
                    *foreground_priority,
                    false,
                )))
            }),
            JobKind::TruncatePages {
                cache,
                first_drop_page,
            } => {
                if let Some(cache) = cache.upgrade() {
                    cache.truncate_from_inner(*first_drop_page, false);
                }
                Ok(JobValue::Unit)
            }
            JobKind::Barrier { storage, .. } => {
                #[cfg(target_os = "none")]
                let sync_start = crate::arch::read_ticks();
                let sync_result = match storage {
                    Some(storage) => storage
                        .upgrade()
                        .map_or(Err(Errno::EIO), |storage| storage.sync_device()),
                    None => Ok(()),
                };
                #[cfg(target_os = "none")]
                crate::fs::latency::record(
                    crate::fs::latency::WaitKind::Ext4SyncDeviceWorker,
                    crate::arch::read_ticks().saturating_sub(sync_start),
                );
                sync_result.map(|_| JobValue::Unit)
            }
        };
        leave_txn_job_context(job_context);
        #[cfg(target_os = "none")]
        crate::fs::qos::restore_worker_io_class(previous_class);
        job.result.complete(result);
    }

    /// Execute one queued job synchronously.  The kernel worker calls this
    /// after popping a job; the host probe uses it as its cooperative worker.
    pub(crate) fn run_one(&self) -> bool {
        let Some(job) = self.pop_next() else {
            return false;
        };
        Self::execute(Arc::clone(&job));
        self.inner.state.lock().active = None;
        true
    }

    /// Reserve an inline barrier when no queued/active job touches `ino`;
    /// otherwise return None so the caller enqueues a real Barrier job.
    fn try_fast_device_flush(
        &self,
        storage: &Arc<Ext4Storage>,
        ino: u32,
    ) -> Option<SysResult<()>> {
        if ino == 0 {
            return None;
        }
        let order = {
            let mut state = self.inner.state.lock();
            let active_touches = state.active.as_ref().map_or(false, |job| {
                job_touches_ino(&job.kind, ino)
                    || matches!(barrier_scope(job), Some(BarrierScope::Global))
            });
            let pending_touches = state.jobs.iter().any(|job| {
                job_touches_ino(&job.kind, ino)
                    || matches!(barrier_scope(job), Some(BarrierScope::Global))
            });
            let fast_touches = state.fast_barriers.iter().any(|&(_, target)| target == ino);
            if !state.inline_active.is_empty() || active_touches || pending_touches || fast_touches {
                return None;
            }
            let order = state.next_order;
            state.next_order = state.next_order.wrapping_add(1);
            state.fast_barriers.push((order, ino));
            order
        };
        let result = storage.sync_device();
        {
            let mut state = self.inner.state.lock();
            if let Some(index) = state
                .fast_barriers
                .iter()
                .position(|&(other_order, target)| other_order == order && target == ino)
            {
                state.fast_barriers.remove(index);
            }
        }
        // Jobs for this inode may have been skipped as blocked while the
        // inline barrier was reserved; wake the worker to reconsider them.
        notify_worker();
        Some(result)
    }

    #[cfg(not(target_os = "none"))]
    fn wait_for_host(&self, result: &Arc<JobResult>) -> SysResult<JobValue> {
        while !result.is_complete() {
            if !self.run_one() {
                // The host probe is single-threaded and this queue has no
                // worker; if the job disappeared something is badly wrong.
                return Err(Errno::EIO);
            }
        }
        result.value().unwrap_or(Err(Errno::EIO))
    }
}

#[derive(Clone, Copy)]
enum BarrierScope {
    /// sync_all/syncfs or a host queue-only barrier: strict global order.
    Global,
    /// fsync of one inode: drain that inode's older jobs, do not head-of-line
    /// block on unrelated Background writeback from other inodes.
    Inode(u32),
}

fn barrier_scope(job: &Ext4Job) -> Option<BarrierScope> {
    match &job.kind {
        JobKind::Barrier { storage, ino } => {
            if storage.is_none() || *ino == 0 {
                Some(BarrierScope::Global)
            } else {
                Some(BarrierScope::Inode(*ino))
            }
        }
        _ => None,
    }
}

fn job_touches_ino(kind: &JobKind, wanted: u32) -> bool {
    match kind {
        JobKind::WriteRange { ino, .. }
        | JobKind::Truncate { ino, .. }
        | JobKind::UpdateMeta { ino, .. }
        | JobKind::Fallocate { ino, .. }
        | JobKind::ReclaimInode { ino, .. } => *ino == wanted,
        JobKind::Create { dir, .. }
        | JobKind::CreateSymlink { dir, .. }
        | JobKind::Unlink { dir, .. } => *dir == wanted,
        JobKind::Link {
            dir, target_ino, ..
        } => *dir == wanted || *target_ino == wanted,
        JobKind::Rename {
            old_dir, new_dir, ..
        } => *old_dir == wanted || *new_dir == wanted,
        JobKind::FlushRange { cache, .. }
        | JobKind::EvictPages { cache, .. }
        | JobKind::TruncatePages { cache, .. } => cache
            .upgrade()
            .map_or(false, |cache| cache.inode_id_value() == wanted),
        JobKind::Barrier { storage: Some(_), ino } => *ino == wanted,
        JobKind::Barrier { storage: None, .. } => false,
    }
}

fn job_allowed(state: &QueueState, job: &Ext4Job) -> bool {
    for barrier in state.jobs.iter() {
        if let Some(BarrierScope::Inode(target)) = barrier_scope(barrier) {
            if barrier.order < job.order && job_touches_ino(&job.kind, target) {
                return false;
            }
        }
    }
    for &(order, target) in state.fast_barriers.iter() {
        if order < job.order && job_touches_ino(&job.kind, target) {
            return false;
        }
    }
    true
}

fn select_next(state: &mut QueueState) -> Option<Arc<Ext4Job>> {
    // The worker and the no-current-task boot/teardown path are separate
    // callers of this selector.  Only one of them may own a job at a time:
    // Ext4 metadata updates rely on a single executor, not on inode locks.
    if state.active.is_some() || state.jobs.is_empty() || !state.inline_active.is_empty() {
        return None;
    }
    // Global barriers (sync_all/syncfs and queue-only test barriers) keep the
    // strict "all older accepted jobs first" rule.
    let oldest_global_barrier = state
        .jobs
        .iter()
        .filter(|job| matches!(barrier_scope(job), Some(BarrierScope::Global)))
        .map(|job| job.order)
        .min();
    if let Some(barrier_order) = oldest_global_barrier {
        let older = state
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.order < barrier_order)
            .min_by_key(|(_, job)| job.order)
            .map(|(index, _)| index);
        if let Some(index) = older {
            return state.jobs.remove(index);
        }
        if let Some(index) = state.jobs.iter().position(|job| job.order == barrier_order) {
            return state.jobs.remove(index);
        }
    }

    // A per-inode barrier is not ready while an older job touching that inode
    // is still queued.  Drive the oldest such blocker first so a same-inode
    // write cannot be starved behind unrelated Critical work.
    let mut oldest_unready: Option<(u64, u32)> = None;
    for job in state.jobs.iter() {
        if let Some(BarrierScope::Inode(target)) = barrier_scope(job) {
            let blocked = state
                .jobs
                .iter()
                .any(|other| other.order < job.order && job_touches_ino(&other.kind, target));
            if blocked && oldest_unready.map_or(true, |(order, _)| job.order < order) {
                oldest_unready = Some((job.order, target));
            }
        }
    }
    if let Some((barrier_order, target)) = oldest_unready {
        if let Some(index) = state
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.order < barrier_order && job_touches_ino(&job.kind, target))
            .min_by_key(|(_, job)| job.order)
            .map(|(index, _)| index)
        {
            return state.jobs.remove(index);
        }
    }

    // Jobs for the same inode accepted after a per-inode barrier stay behind
    // that barrier.  Unrelated inodes remain eligible and do not inflate an
    // fsync's device-FLUSH wait.
    let pick = |state: &QueueState, class: IoClass| {
        state
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.class == class && job_allowed(state, job))
            .min_by_key(|(_, job)| job.order)
            .map(|(index, _)| index)
    };
    let critical = pick(state, IoClass::Critical);
    let normal = pick(state, IoClass::Normal);
    let background = pick(state, IoClass::Background);
    let background_urgent = background.is_some()
        && state.foreground_streak >= MAX_FOREGROUND_SKIP_BACKGROUND;
    let critical_yield = normal.is_some() && state.critical_streak >= MAX_CRITICAL_STREAK;

    // Background/normal fairness first; otherwise class priority.
    let chosen = if background_urgent {
        background.map(|index| (index, IoClass::Background))
    } else if critical.is_some() && !critical_yield {
        critical.map(|index| (index, IoClass::Critical))
    } else if normal.is_some() {
        normal.map(|index| (index, IoClass::Normal))
    } else if critical.is_some() {
        critical.map(|index| (index, IoClass::Critical))
    } else {
        background.map(|index| (index, IoClass::Background))
    };
    let (index, class) = chosen?;
    match class {
        IoClass::Critical => {
            state.critical_streak = state.critical_streak.saturating_add(1);
            state.foreground_streak = state.foreground_streak.saturating_add(1);
            state.background_streak = 0;
        }
        IoClass::Normal => {
            state.critical_streak = 0;
            state.foreground_streak = state.foreground_streak.saturating_add(1);
            state.background_streak = 0;
        }
        IoClass::Background => {
            state.critical_streak = 0;
            state.foreground_streak = 0;
            if state.background_streak < MAX_BACKGROUND_STREAK {
                state.background_streak += 1;
            } else {
                state.background_streak = 0;
            }
        }
    }
    state.jobs.remove(index)
}

// ---------------------------------------------------------------------------
// Kernel worker and per-storage queue registry
// ---------------------------------------------------------------------------

#[cfg(target_os = "none")]
mod kernel {
    use super::*;
    use lazy_static::lazy_static;

    lazy_static! {
        static ref QUEUES: IrqSpinLock<Vec<Weak<TxnQueueInner>>> =
            IrqSpinLock::new_leveled(Vec::new(), 6, "EXT4 txn queue registry");
        static ref WORK_WAKE: WaitQueue = WaitQueue::new();
    }

    pub(super) fn register(queue: &TxnQueue) {
        let mut queues = QUEUES.lock();
        queues.retain(|weak| weak.strong_count() > 0);
        queues.push(Arc::downgrade(&queue.inner));
    }

    pub(super) fn notify_worker() {
        WORK_WAKE.wake_all(PollEvents::all());
    }

    fn snapshot() -> Vec<Arc<TxnQueueInner>> {
        let queues = QUEUES.lock();
        queues.iter().filter_map(Weak::upgrade).collect()
    }

    pub(super) fn has_pending() -> bool {
        snapshot().iter().any(|queue| {
            let state = queue.state.lock();
            state.inline_active.is_empty()
                && state.jobs.iter().any(|job| job_allowed(&state, job))
        })
    }

    pub(super) fn run_one() -> bool {
        for queue in snapshot() {
            let next = {
                let mut state = queue.state.lock();
                let next = select_next(&mut state);
                if let Some(job) = &next {
                    state.active = Some(Arc::clone(job));
                }
                drop(state);
                if next.is_some() {
                    queue.space_waiters.wake_all(PollEvents::all());
                }
                next
            };
            if let Some(job) = next {
                TxnQueue::execute(job);
                queue.state.lock().active = None;
                return true;
            }
        }
        false
    }

    pub(super) fn wait_for_work() {
        WORK_WAKE.wait_until_uninterruptible(|| has_pending());
    }
}

#[cfg(not(target_os = "none"))]
mod kernel {
    use super::TxnQueue;

    pub(super) fn register(_queue: &TxnQueue) {}
    pub(super) fn notify_worker() {}
}

fn notify_worker() {
    kernel::notify_worker();
}

#[cfg(target_os = "none")]
static BOOT_TXN_JOB_DEPTH: AtomicUsize = AtomicUsize::new(0);
#[cfg(not(target_os = "none"))]
static HOST_TXN_JOB_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// True only while the current execution context is inside the single Ext4
/// transaction owner executing a job.  Flushers invoked by FlushRange/EvictPages
/// use this to call the storage write directly instead of enqueueing a child
/// job into the same queue (which would deadlock the single owner).
pub(crate) fn in_txn_worker_context() -> bool {
    #[cfg(target_os = "none")]
    {
        if let Some(task) = crate::task::current_task() {
            return task.txn_job_active.load(Ordering::Relaxed);
        }
        return BOOT_TXN_JOB_DEPTH.load(Ordering::Relaxed) != 0;
    }
    #[cfg(not(target_os = "none"))]
    {
        HOST_TXN_JOB_DEPTH.load(Ordering::Relaxed) != 0
    }
}

fn enter_txn_job_context() -> Option<bool> {
    #[cfg(target_os = "none")]
    {
        match crate::task::current_task() {
            Some(task) => Some(task.txn_job_active.swap(true, Ordering::Relaxed)),
            None => {
                BOOT_TXN_JOB_DEPTH.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
    #[cfg(not(target_os = "none"))]
    {
        HOST_TXN_JOB_DEPTH.fetch_add(1, Ordering::Relaxed);
        None
    }
}

fn leave_txn_job_context(previous: Option<bool>) {
    #[cfg(target_os = "none")]
    {
        if let Some(previous) = previous {
            if let Some(task) = crate::task::current_task() {
                task.txn_job_active.store(previous, Ordering::Relaxed);
            }
        } else {
            BOOT_TXN_JOB_DEPTH.fetch_sub(1, Ordering::Relaxed);
        }
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = previous;
        HOST_TXN_JOB_DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Build the page-cache offload hook for one Ext4Storage instance.
pub(super) fn cache_ops(storage: &Arc<Ext4Storage>) -> Arc<dyn CacheTxnOps> {
    Arc::new(Ext4CacheOps {
        storage: Arc::downgrade(storage),
    })
}

struct Ext4CacheOps {
    storage: Weak<Ext4Storage>,
}

impl CacheTxnOps for Ext4CacheOps {
    fn in_worker(&self) -> bool {
        in_txn_worker_context()
    }

    fn submit_flush_range(
        &self,
        cache: Weak<InodePageCache>,
        start_page: u64,
        end_page: u64,
    ) -> SysResult<()> {
        let storage = self.storage.upgrade().ok_or(Errno::EIO)?;
        if crate::fs::qos::fsync_priority_enabled()
            && crate::fs::qos::current_io_class().is_critical()
        {
            crate::fs::qos::record_inline_flush_attempt();
            if let Some(cache_ref) = cache.upgrade() {
                let ino = cache_ref.inode_id_value();
                if storage.txn.begin_inline_data_flush(ino) {
                    let result = cache_ref.try_flush_range_inline(start_page, end_page);
                    storage.txn.end_inline_data_flush(ino);
                    match result {
                        Ok(true) => {
                            crate::fs::qos::record_inline_flush_success();
                            return Ok(());
                        }
                        Ok(false) => crate::fs::qos::record_inline_flush_shape_fallback(),
                        Err(err) => return Err(err),
                    }
                } else {
                    crate::fs::qos::record_inline_flush_busy_fallback();
                }
            } else {
                crate::fs::qos::record_inline_flush_shape_fallback();
            }
        }
        match storage.submit_txn_job(JobKind::FlushRange {
            cache,
            start: start_page,
            end: end_page,
        })? {
            JobValue::Unit => Ok(()),
            _ => Err(Errno::EINVAL),
        }
    }

    fn submit_evict(
        &self,
        cache: Weak<InodePageCache>,
        max_pages: usize,
        class: Option<IoClass>,
        foreground_priority: bool,
    ) -> usize {
        let Some(storage) = self.storage.upgrade() else {
            return 0;
        };
        // Pipeline bounded multi-page EvictPages jobs: submit the whole batch
        // before waiting so the worker does not park/wake between jobs.  Each
        // job writes up to EVICT_JOB_PAGES pages with one shared inode metadata
        // write, while a Critical FlushRange can still overtake remaining jobs
        // between dispatches (bounded head-of-line <= one small job).
        const EVICT_JOB_PAGES: usize = 2;
        let mut handles = Vec::new();
        let mut remaining = max_pages;
        while remaining > 0 {
            let pages = remaining.min(EVICT_JOB_PAGES);
            handles.push(storage.submit_txn_job_async(JobKind::EvictPages {
                cache: cache.clone(),
                max_pages: pages,
                class,
                foreground_priority,
            }));
            remaining -= pages;
        }
        let mut total = 0usize;
        for handle in handles {
            if let Ok(JobValue::Count(count)) = storage.wait_txn_job(&handle) {
                total = total.saturating_add(count);
            }
        }
        total
    }

    fn submit_truncate(&self, cache: Weak<InodePageCache>, first_drop_page: u64) {
        let Some(storage) = self.storage.upgrade() else {
            return;
        };
        let _ = storage.submit_txn_job(JobKind::TruncatePages {
            cache,
            first_drop_page,
        });
    }
}

/// Register an Ext4Storage's queue with the single kernel transaction worker.
/// No-op on the host, where ext4_probe drives the queue cooperatively.
pub(super) fn register_queue(queue: &TxnQueue) {
    kernel::register(queue);
}

/// Single owner EXT4 transaction worker.  It processes one job at a time
/// and parks on the worker WaitQueue when no queue has work.  It holds no
/// EXT4 lock while parked or between jobs.
#[cfg(target_os = "none")]
pub(crate) fn ext4_txn_worker_entry() -> ! {
    // spawn_kernel_worker creates kernel workers as SCHED_BATCH so their own
    // block I/O defaults to Background.  This worker runs one job at a time
    // and captures/overrides the submitter's block-I/O class per job, so its
    // CPU scheduling must not add a BATCH-sized 20 ms virtual-deadline delay to
    // every foreground fsync handoff.  Keep it fair-weight (no privilege) with
    // the same short latency hint as a foreground critical request while
    // keeping ordinary fair weight (no RT priority).
    if let Some(task) = crate::task::current_task() {
        let mut inner = task.inner_exclusive_access();
        inner.sched.policy = 0; // SCHED_OTHER
        inner.sched.latency_nice = -20;
    }
    loop {
        // Drain the bounded ready queue without an artificial yield after
        // every tiny page job; the worker is still a normal fair task and is
        // preempted by the scheduler timer, and it parks as soon as the queue
        // is empty.
        while kernel::run_one() {}
        kernel::wait_for_work();
    }
}

/// Diagnostics used by host tests and `/proc`-style counters later.
static SUBMITTED: AtomicU64 = AtomicU64::new(0);
static COMPLETED: AtomicU64 = AtomicU64::new(0);
static COMPLETION_ERRORS: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub(crate) fn submitted_count() -> u64 {
    SUBMITTED.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub(crate) fn completed_count() -> u64 {
    COMPLETED.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub(crate) fn duplicate_completion_count() -> usize {
    COMPLETION_ERRORS.load(Ordering::Relaxed)
}

#[allow(dead_code)]
fn note_submitted() {
    SUBMITTED.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)]
fn note_completed(published: bool) {
    if published {
        COMPLETED.fetch_add(1, Ordering::Relaxed);
    } else {
        COMPLETION_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(not(target_os = "none"))]
impl TxnQueue {
    /// Resolve a submitted job on the host harness, which has no kernel worker.
    pub(crate) fn wait_host(&self, result: &Arc<JobResult>) -> SysResult<JobValue> {
        self.wait_for_host(result)
    }
}

/// Host-only J0 invariant check: enqueueing a WriteRange job must not hold the
/// EXT4 global write lock or inode lookup locks, and the caller must be able to
/// acquire the write lock while the job is still pending.
#[cfg(not(target_os = "none"))]
pub(crate) fn host_check_write_submission(
    fs: &Arc<super::Ext4Fs>,
    ino: u32,
    offset: u64,
    data: &[u8],
) -> SysResult<super::Inode> {
    let storage = &fs.storage;
    let result = storage.txn.submit(
        IoClass::Normal,
        JobKind::WriteRange {
            storage: Arc::downgrade(storage),
            ino,
            offset,
            data: data.to_vec().into_boxed_slice(),
        },
    );
    assert!(!storage.write_lock.is_locked(), "submitter held EXT4 write_lock");
    let lock_probe = storage.write_lock.try_lock();
    assert!(lock_probe.is_some(), "EXT4 write_lock was not free while caller waits");
    drop(lock_probe);
    let value = storage.txn.wait_host(&result)?;
    match value {
        JobValue::Inode(inode) => Ok(inode),
        _ => Err(Errno::EINVAL),
    }
}
