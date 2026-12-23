use super::cpu_usage::TaskCpuUsage;
use super::files::{Description, FileBinding, Files, FilesId, InheritedFiles};
use super::fs_context::FsContext;
use super::id::{try_kstack_alloc, TaskUserRes};
use super::{kstack_alloc, pid_alloc, KernelStack, PidHandle, ProcessControlBlock, TaskContext};
use crate::trap::TrapContext;
use crate::{
    mm::{FrameTracker, PhysPageNum, PhysPageNumExt},
    sync::IrqSpinLock,
};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use super::sched::ReadyKey;
use hx_sched::QueueEntry;
use hx_sync::IrqSpinGuard;

pub(super) type ReadyNode = QueueEntry<Option<Arc<TaskControlBlock>>>;

pub(crate) struct BufferedIo {
    pub user: crate::mm::UserBuffer,
    pub bytes: Vec<u8>,
}

// The task owns the translated layout and pins its frames until the syscall ends.
unsafe impl Send for BufferedIo {}

pub struct TaskControlBlock {
    // immutable
    pub process: Weak<ProcessControlBlock>,
    pub kstack: KernelStack,
    linux_tid: IrqSpinLock<Option<PidHandle>>,
    #[cfg(feature = "process_probe")]
    pub(super) probe: super::probe::TaskProbe,
    pub(super) linux_thread: core::sync::atomic::AtomicBool,
    pub(super) kernel_thread: bool,
    pub(crate) wake_permit: core::sync::atomic::AtomicBool,
    /// Temporary block-I/O class override while a kernel worker executes a job
    /// captured at submission. 0 = derive from `sched`; 1/2/3 = B/N/C.
    pub(crate) io_class_override: AtomicU8,
    /// True only while this task is the EXT4 transaction worker executing a
    /// job.  Used to let nested page-cache flushers write directly instead of
    /// submitting a child job to the same single owner queue.
    pub(crate) txn_job_active: core::sync::atomic::AtomicBool,
    /// Set by a successful exec candidate on sibling tasks; they exit at the
    /// next user/kernel safe point instead of running into the replaced image.
    pub(crate) exec_terminate: core::sync::atomic::AtomicBool,
    /// Lock-free filter for the runqueue. The TCB lock protects the authoritative mask.
    pub(super) ready_affinity: AtomicUsize,
    // Lockdep level 3: the task's replaceable binding, not its scheduler state.
    // Take a table reference and release this lock before operating on Files.
    files: IrqSpinLock<Option<Arc<FileBinding>>>,
    // mutable
    inner: IrqSpinLock<TaskControlBlockInner>,
}

impl TaskControlBlock {
    pub fn linux_tid(&self) -> usize {
        self.linux_tid.lock()
            .as_ref()
            .map_or_else(|| self.process.upgrade().unwrap().getpid(), |tid| tid.0)
    }

    /// A successfully exec'd nonleader becomes the single thread and takes
    /// over the group leader's TID (the old TID handle is released).
    /// Convert a parked exec sibling into a kernel entry that executes the
    /// normal exit path on the sibling's own kernel stack when re-enqueued.
    pub(super) fn prepare_exec_retire(&self) {
        let top = self.kstack.get_top();
        self.inner_exclusive_access().task_cx =
            TaskContext::goto_kernel(super::finish_exec_retire as *const () as usize, top);
    }

    pub(crate) fn promote_to_leader(&self) {
        self.linux_thread.store(false, core::sync::atomic::Ordering::Release);
        let old = self.linux_tid.lock().take();
        drop(old);
    }

    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn inner_exclusive_access(&self) -> IrqSpinGuard<'_, TaskControlBlockInner> {
        self.inner.lock()
    }

    pub(super) fn publish_affinity(&self, inner: &mut TaskControlBlockInner, mask: usize) {
        inner.cpu_affinity = mask;
        self.ready_affinity.store(mask, Ordering::Relaxed);
    }

    pub(crate) fn files(&self) -> Option<Arc<Files>> {
        self.files.lock().as_ref().map(|binding| binding.table().clone())
    }

    /// Only the owning running task may create a new task from this binding.
    pub(crate) fn inherit_files(&self, share: bool) -> hx_abi::SysResult<InheritedFiles> {
        if share {
            return self.files.lock().as_ref().cloned()
                .map(InheritedFiles::Shared).ok_or(hx_abi::Errno::EBADF);
        }
        self.files().ok_or(hx_abi::Errno::EBADF)?.snapshot().map(InheritedFiles::Copy)
    }

    /// Operate on the active table or on a private snapshot before swapping it in.
    /// Called by the running task; only that task can replace its own binding.
    pub(crate) fn apply_files(
        &self,
        unshare: bool,
        action: impl FnOnce(&Files) -> hx_abi::SysResult<Vec<Description>>,
    ) -> hx_abi::SysResult<(FilesId, Vec<Description>)> {
        let (files, shared) = {
            let slot = self.files.lock();
            let binding = slot.as_ref().ok_or(hx_abi::Errno::EBADF)?;
            // Only task owners contribute to this count, not lookups/reservations.
            (binding.table().clone(), Arc::strong_count(binding) > 1)
        };
        if !unshare || !shared {
            return Ok((files.id(), action(&files)?));
        }
        let private = files.snapshot()?;
        let closed = action(&private)?;
        let id = private.id();
        let binding = FileBinding::new(private);
        let retired = self.files.lock().replace(binding);
        drop(retired);
        Ok((id, closed))
    }

    pub(super) fn take_files_binding(&self) -> Option<Arc<FileBinding>> {
        self.files.lock().take()
    }

    pub fn get_user_token(&self) -> usize {
        let process = self.process.upgrade().unwrap();
        process.cached_user_token.load(Ordering::Acquire)
    }

    pub(crate) fn fs_context(&self) -> Option<Arc<FsContext>> {
        self.inner_exclusive_access().fs_context.clone()
    }

    pub(crate) fn inherit_fs_context(&self, share: bool) -> Arc<FsContext> {
        let fs = self.fs_context().expect("running task without FsContext");
        if share { fs } else { fs.snapshot() }
    }

    pub(super) fn take_fs_context(&self) -> Option<Arc<FsContext>> {
        self.inner_exclusive_access().fs_context.take()
    }
}

/// Linux scheduling attributes associated with one thread.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SchedAttr {
    pub size: u32,
    pub policy: u32,
    pub flags: u64,
    pub nice: i32,
    pub priority: u32,
    pub runtime: u64,
    pub deadline: u64,
    pub period: u64,
    pub util_min: u32,
    pub util_max: u32,
    /// Linux SCHED_FLAG_LATENCY_NICE hint in [-20, 19]. Negative values
    /// request a shorter scheduling slice; the zero value is neutral.
    pub latency_nice: i32,
}

impl SchedAttr {
    pub(crate) fn for_fork(self) -> Self {
        if self.flags & 1 == 0 {
            return self;
        }
        Self {
            policy: if matches!(self.policy, 1 | 2 | 6) { 0 } else { self.policy },
            nice: self.nice.max(0),
            ..Self::default()
        }
    }
}

pub struct TaskControlBlockInner {
    // Copy the binding before acquiring the FsContext lock or calling VFS.
    fs_context: Option<Arc<FsContext>>,
    pub(super) credentials: Arc<super::credentials::Credentials>,
    pub res: Option<TaskUserRes>,
    pub trap_cx_ppn: PhysPageNum,
    pub task_cx: TaskContext,
    pub task_status: TaskStatus,
    pub(crate) on_cpu: bool,
    pub(crate) cpu_usage: TaskCpuUsage,
    pub(crate) cpu_affinity: usize,
    pub(super) last_cpu: usize,
    pub(super) queued_cpu: Option<usize>,
    pub(super) ready_node: Option<ReadyNode>,
    /// Membership key of the ready-queue entry, valid while `queued_cpu` is set.
    pub(super) ready_key: Option<ReadyKey>,
    /// EEVDF virtual runtime in `ticks * NICE_0_WEIGHT` units.
    pub(crate) vruntime: u64,
    /// Virtual deadline of the current scheduling request.
    pub(super) sched_deadline: u64,
    /// Raw timer tick at which the task was last dispatched.
    pub(crate) sched_dispatch_tick: usize,
    /// Raw timer tick at which virtual runtime was last charged.
    pub(crate) sched_charge_tick: usize,
    /// Absolute raw tick at which the current scheduling request ends.
    pub(crate) sched_slice_end_tick: usize,
    /// Raw tick at which this task last became ready (run-queue latency start).
    pub(crate) ready_since_tick: usize,
    /// SCHED_DEADLINE CBS parameters and state, in raw timer ticks.
    pub(crate) dl_runtime_ticks: usize,
    pub(crate) dl_deadline_ticks: usize,
    pub(crate) dl_period_ticks: usize,
    pub(crate) dl_budget_ticks: usize,
    pub(crate) dl_server_deadline_tick: usize,
    pub(crate) dl_initialized: bool,
    /// Parked because the CBS budget was exhausted; waiting for replenishment.
    pub(crate) dl_throttled: bool,
    pub(crate) pending_wakeup: bool,
    pub(super) vfork_completion: Option<alloc::sync::Arc<super::VforkCompletion>>,
    pub(crate) wait_interruptible: bool,
    pub(crate) wait_tokens: Vec<hx_sync::WaitToken>,
    pub exit_code: Option<i32>,
    /// CLONE_CHILD_CLEARTID 的地址：线程退出时把它清零
    pub clear_child_tid: usize,
    pub(crate) set_child_tid: Option<usize>,
    pub(crate) robust_list: usize,
    pub(crate) futex_result: Option<hx_abi::SysResult<()>>,
    pub(crate) signal_mask: u64,
    pub(crate) saved_signal_mask: Option<u64>,
    pub(crate) pending_signals: u64,
    pub(crate) signal_info: crate::syscall::signal::PendingInfo,
    pub(crate) alt_stack: crate::syscall::signal::AltStack,
    pub(crate) job_parked: bool,
    pub(crate) user_io_frames: Vec<Arc<FrameTracker>>,
    /// Owned by the task so group exit can cancel a parked producer.
    pub(crate) fd_reservation: Option<super::files::FdReservation>,
    pub(crate) user_io_file: Option<Arc<dyn crate::fs::OpenFile>>,
    pub(crate) buffered_io: Option<alloc::boxed::Box<BufferedIo>>,
    pub(crate) comm: [u8; 16],
    /// CPU scheduling group (0 = root); inherited across fork/clone.
    pub(crate) sched_group: u64,
    pub(crate) sched: SchedAttr,
}

impl TaskControlBlockInner {
    pub fn get_trap_cx(&self) -> &'static mut TrapContext {
        if self.trap_cx_ppn.0 == 0 {
            println!("[tcb] get_trap_cx with ppn=0!");
        }
        self.trap_cx_ppn.get_mut()
    }
}

impl TaskControlBlock {
    pub fn new(
        process: Arc<ProcessControlBlock>,
        ustack_base: usize,
        alloc_user_res: bool,
    ) -> Self {
        let res = TaskUserRes::new(
            Arc::clone(&process),
            ustack_base,
            alloc_user_res,
            #[cfg(target_arch = "riscv64")]
            crate::mm::frame_alloc().expect("out of trap frames"),
        );
        Self::with_resources(
            process, res, kstack_alloc(), None, false, crate::arch::online_hart_mask(),
            FileBinding::new(Files::stdio()), FsContext::initial(),
        )
    }

    pub(super) fn for_fork(
        process: Arc<ProcessControlBlock>,
        ustack_base: usize,
        kstack: KernelStack,
        cpu_affinity: usize,
        #[cfg(target_arch = "riscv64")] trap_frame: FrameTracker,
        files: InheritedFiles,
        fs_context: Arc<FsContext>,
    ) -> Self {
        let res = TaskUserRes::new(
            Arc::clone(&process),
            ustack_base,
            false,
            #[cfg(target_arch = "riscv64")]
            trap_frame,
        );
        Self::with_resources(process, res, kstack, None, false, cpu_affinity, files.bind(), fs_context)
    }

    /// A kernel-only task has no user resources or filesystem context. It is
    /// scheduled through the same run queue and has its own kernel stack.
    pub(crate) fn new_kernel_thread(
        process: Arc<ProcessControlBlock>,
        entry: usize,
    ) -> Option<Self> {
        let kstack = try_kstack_alloc()?;
        let kstack_top = kstack.get_top();
        let cpu_affinity = crate::arch::online_hart_mask();
        let credentials = process.inner_exclusive_access().leader_cred.clone();
        Some(Self {
            process: Arc::downgrade(&process),
            kstack,
            linux_tid: IrqSpinLock::new(None),
            #[cfg(feature = "process_probe")]
            probe: super::probe::TaskProbe::new(),
            linux_thread: core::sync::atomic::AtomicBool::new(false),
            kernel_thread: true,
            wake_permit: core::sync::atomic::AtomicBool::new(false),
            io_class_override: AtomicU8::new(0),
            txn_job_active: core::sync::atomic::AtomicBool::new(false),
            exec_terminate: core::sync::atomic::AtomicBool::new(false),
            ready_affinity: AtomicUsize::new(cpu_affinity),
            files: IrqSpinLock::new_leveled(None, 3, "Task file table binding"),
            inner: IrqSpinLock::new_leveled(TaskControlBlockInner {
                    fs_context: None,
                    credentials,
                    res: None,
                    trap_cx_ppn: PhysPageNum(0),
                    task_cx: TaskContext::goto_kernel(entry, kstack_top),
                    task_status: TaskStatus::Ready,
                    on_cpu: false,
                    cpu_usage: TaskCpuUsage::default(),
                    cpu_affinity,
                    last_cpu: usize::MAX,
                    queued_cpu: None,
                    ready_node: Some(QueueEntry::new(None)),
                    ready_key: None,
                    vruntime: 0,
                    sched_deadline: 0,
                    sched_dispatch_tick: 0,
                    sched_charge_tick: 0,
                    sched_slice_end_tick: 0,
                    ready_since_tick: 0,
                    dl_runtime_ticks: 0,
                    dl_deadline_ticks: 0,
                    dl_period_ticks: 0,
                    dl_budget_ticks: 0,
                    dl_server_deadline_tick: 0,
                    dl_initialized: false,
                    dl_throttled: false,
                    pending_wakeup: false,
                    vfork_completion: None,
                    wait_interruptible: false,
                    wait_tokens: Vec::new(),
                    exit_code: None,
                    clear_child_tid: 0,
                    set_child_tid: None,
                    robust_list: 0,
                    futex_result: None,
                    signal_mask: 0,
                    saved_signal_mask: None,
                    pending_signals: 0,
                    signal_info: Default::default(),
                    alt_stack: Default::default(),
                    job_parked: false,
                    user_io_frames: Vec::new(),
                    fd_reservation: None,
                    user_io_file: None,
                    buffered_io: None,
                    comm: [0; 16],
                    // SCHED_BATCH makes the worker's block I/O Background class.
                    sched_group: 0,
                    sched: SchedAttr { policy: 3, ..SchedAttr::default() },
                }, 6, "Task scheduler and signal state"),
        })
    }

    /// Linux clone supplies its own stack. Teaching threads pass a stack hint.
    pub(crate) fn try_thread(
        process: Arc<ProcessControlBlock>,
        stack_hint: Option<usize>,
        cpu_affinity: usize,
        tid: Option<PidHandle>,
        files: InheritedFiles,
        fs_context: Arc<FsContext>,
    ) -> Option<Self> {
        let kstack = try_kstack_alloc()?;
        let res = TaskUserRes::try_for_thread(&process, stack_hint)?;
        Some(Self::with_resources(
            process,
            res,
            kstack,
            Some(tid.unwrap_or_else(pid_alloc)),
            stack_hint.is_none(),
            cpu_affinity,
            files.bind(),
            fs_context,
        ))
    }

    fn with_resources(
        process: Arc<ProcessControlBlock>,
        res: TaskUserRes,
        kstack: KernelStack,
        linux_tid: Option<PidHandle>,
        linux_thread: bool,
        cpu_affinity: usize,
        files: Arc<FileBinding>,
        fs_context: Arc<FsContext>,
    ) -> Self {
        let trap_cx_ppn = res.trap_cx_ppn();
        let kstack_top = kstack.get_top();
        let credentials = if linux_tid.is_some() {
            super::current_credentials()
        } else {
            process.inner_exclusive_access().leader_cred.clone()
        };
        Self {
            process: Arc::downgrade(&process),
            kstack,
            linux_tid: IrqSpinLock::new(linux_tid),
            #[cfg(feature = "process_probe")]
            probe: super::probe::TaskProbe::new(),
            linux_thread: core::sync::atomic::AtomicBool::new(linux_thread),
            kernel_thread: false,
            wake_permit: core::sync::atomic::AtomicBool::new(false),
            io_class_override: AtomicU8::new(0),
            txn_job_active: core::sync::atomic::AtomicBool::new(false),
            exec_terminate: core::sync::atomic::AtomicBool::new(false),
            ready_affinity: AtomicUsize::new(cpu_affinity),
            files: IrqSpinLock::new_leveled(Some(files), 3, "Task file table binding"),
            inner: IrqSpinLock::new_leveled(TaskControlBlockInner {
                    fs_context: Some(fs_context),
                    credentials,
                    res: Some(res),
                    trap_cx_ppn,
                    task_cx: TaskContext::goto_trap_return(kstack_top),
                    task_status: TaskStatus::Ready,
                    on_cpu: false,
                    cpu_usage: TaskCpuUsage::default(),
                    cpu_affinity,
                    last_cpu: usize::MAX,
                    queued_cpu: None,
                    ready_node: Some(QueueEntry::new(None)),
                    ready_key: None,
                    vruntime: 0,
                    sched_deadline: 0,
                    sched_dispatch_tick: 0,
                    sched_charge_tick: 0,
                    sched_slice_end_tick: 0,
                    ready_since_tick: 0,
                    dl_runtime_ticks: 0,
                    dl_deadline_ticks: 0,
                    dl_period_ticks: 0,
                    dl_budget_ticks: 0,
                    dl_server_deadline_tick: 0,
                    dl_initialized: false,
                    dl_throttled: false,
                    pending_wakeup: false,
                    vfork_completion: None,
                    wait_interruptible: false,
                    wait_tokens: Vec::new(),
                    exit_code: None,
                    clear_child_tid: 0,
                    set_child_tid: None,
                    robust_list: 0,
                    futex_result: None,
                    signal_mask: 0,
                    saved_signal_mask: None,
                    pending_signals: 0,
                    signal_info: Default::default(),
                    alt_stack: Default::default(),
                    job_parked: false,
                    user_io_frames: Vec::new(),
                    fd_reservation: None,
                    user_io_file: None,
                    buffered_io: None,
                    comm: [0; 16],
                    sched_group: 0,
                    sched: SchedAttr::default(),
                }, 6, "Task scheduler and signal state"),
        }
    }
}

#[derive(Copy, Clone, PartialEq)]
pub enum TaskStatus {
    Ready,
    Running,
    Blocking,
}
