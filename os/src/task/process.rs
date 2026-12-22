use crate::sync::HxWaitQueue;
use hx_abi::Errno;
use hx_abi::SysResult;
use super::cpu_usage::CpuUsage;
use super::family::{ChildEvents, ChildRef};
use super::files::Files;
use super::sighand::Sighand;
use super::id::{try_kstack_alloc, RecycleAllocator, TaskUserRes};
use super::manager::insert_into_pid2process;
use super::{add_task, pid_alloc, PidHandle, SignalFlags, TaskControlBlock};
use crate::config::{PAGE_SIZE, USER_STACK_SIZE};
use crate::fs::Executable;
use crate::mm::{kernel_token, write_user, LockMode, MapPermission, MemorySet, ResidentPage, VirtPageNum, VmaBacking};
use crate::sync::IrqSpinLock;
use crate::syscall::sync::{Condvar, Mutex, Semaphore};
use crate::syscall::sysvipc::{shm_detach_id, ShmAttachment};
use crate::arch::TrapFrameOps;
use crate::trap::{trap_handler, TrapContext};
use alloc::collections::BTreeSet;
use alloc::sync::{Arc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use hx_sync::IrqSpinGuard;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(crate) const RLIMIT_NOFILE: usize = 7;
pub(crate) const MAX_OPEN_FILES: usize = 1_048_576;
const DEFAULT_LIMITS: [[usize; 2]; 16] = {
    let mut limits = [[usize::MAX; 2]; 16];
    limits[3] = [8 * 1024 * 1024; 2]; // RLIMIT_STACK
    limits[4] = [8 * 1024 * 1024; 2]; // RLIMIT_CORE
    limits[RLIMIT_NOFILE] = [1024; 2];
    limits
};

pub struct ProcessControlBlock {
    // immutable
    pub pid: Arc<PidHandle>,
    // Once the wait relation is removed, lookups must not find this process
    // even before the registry entry can be unlinked outside the PCB locks.
    reaped: AtomicBool,
    // mutable
    pub(crate) group_exited: AtomicBool,
    pub(super) cached_user_token: AtomicUsize,
    inner: IrqSpinLock<ProcessControlBlockInner>,
    // Lock order: ProcessInner (L2) -> address space (L3) -> TaskInner (L6).
    memory_set: Arc<IrqSpinLock<ProcessMemory>>,
}

const ADDRESS_SPACE_LOCK_LEVEL: u8 = 3;
const MMAP_BASE: usize = 0x1000_0000;

pub(crate) struct ProcessMemory {
    pub(crate) space: MemorySet,
    pub(crate) shm_attachments: Vec<ShmAttachment>,
    pub(crate) brk_base: usize,
    pub(crate) brk: usize,
    pub(crate) mmap_top: usize,
}

pub struct ProcessControlBlockInner {
    pub is_zombie: bool,
    /// The first group exit selects the exit code and the parent-visible wait status.
    pub(crate) group_exit: Option<(i32, i32)>,
    pub parent: Option<Weak<ProcessControlBlock>>,
    pub(super) children: Vec<ChildRef>,
    pub(crate) child_waiters: HxWaitQueue,
    // Keep IDs reserved after the original group or session leader has exited.
    pub(crate) pgid: Arc<PidHandle>,
    pub(crate) sid: Arc<PidHandle>,
    pub(crate) execed: bool,
    pub(crate) job_stopped: bool,
    pub(crate) child_events: ChildEvents,
    /// Contributions of exited threads, including those retired during exec.
    pub(super) retired_cpu: CpuUsage,
    /// Frozen usage of children whose exit events this group consumed.
    pub(crate) waited_children_cpu: CpuUsage,
    pub(crate) leader_cred: Arc<crate::task::credentials::Credentials>,
    pub(crate) uid: u32,
    pub(crate) euid: u32,
    pub(crate) suid: u32,
    pub(crate) fsuid: u32,
    pub(crate) gid: u32,
    pub(crate) egid: u32,
    pub(crate) sgid: u32,
    pub(crate) fsgid: u32,
    pub(crate) groups: Vec<u32>,
    pub signals: SignalFlags,
    pub tasks: Vec<Option<Arc<TaskControlBlock>>>,
    pub task_res_allocator: RecycleAllocator,
    pub mutex_list: Vec<Option<Arc<Mutex>>>,
    pub semaphore_list: Vec<Option<Arc<Semaphore>>>,
    pub condvar_list: Vec<Option<Arc<Condvar>>>,
    pub executable: Option<String>,
    pub cmdline: Option<Arc<[u8]>>,
    pub(crate) pdeathsig: u8,
    pub(crate) exit_signal: usize,
    pub(crate) dumpable: u8,
    pub(crate) keepcaps: bool,
    pub(crate) no_new_privs: bool,
    pub(crate) timerslack_ns: u64,
    pub(crate) caps: [[u32; 3]; 2],
    pub(crate) cap_bounding: [u32; 2],
    /// Interval timers (ITIMER_REAL, ITIMER_VIRTUAL, ITIMER_PROF): [interval_us, deadline_us]
    pub(crate) itimers: [[u64; 2]; 3],
    /// RLIMIT_CPU soft/hard deadlines in us (0 = unarmed)
    pub(crate) cpu_soft_deadline_us: u64,
    pub(crate) cpu_hard_deadline_us: u64,
    // Common binding for all members. Kept separate from this group's pending
    // state, and dropped when the group becomes a zombie.
    pub(super) sighand: Option<Arc<Sighand>>,
    /// 待投递信号位图（bit = signo）
    pub signal_pending: u64,
    pub(crate) signal_info: crate::syscall::signal::PendingInfo,
    pub legacy_thread_exit: bool,
    pub(crate) resource_limits: [[usize; 2]; 16],
    pub(crate) tty_line_buf: Vec<u8>,
    #[cfg(feature = "elf_startup_stats")]
    pub(crate) pending_exec: Option<crate::exec_stats::PendingExec>,
}

impl ProcessMemory {
    pub(crate) fn unmap(&mut self, range: Range<VirtPageNum>, pid: usize) -> SysResult<()> {
        self.space.munmap(range.clone())?;
        self.forget_shm_range(&range, pid);
        Ok(())
    }
    pub(crate) fn forget_shm_range(&mut self, range: &Range<VirtPageNum>, pid: usize) {
        self.shm_attachments.retain_mut(|attachment| {
            attachment.unmap(range);
            if attachment.ranges.is_empty() {
                shm_detach_id(attachment.id, pid);
                false
            } else {
                true
            }
        });
    }
}

impl ProcessControlBlockInner {
    /// With the group lock held, each thread contributes either its live
    /// snapshot or the already-folded counters, even while exec/reaping runs.
    pub(crate) fn self_cpu_usage(&self) -> CpuUsage {
        let mut usage = self.retired_cpu;
        for task in self.tasks.iter().flatten() {
            let inner = task.inner_exclusive_access();
            if inner.exit_code.is_none() {
                usage += inner.cpu_usage.snapshot(crate::arch::read_ticks() as u64);
            }
        }
        usage
    }

    pub(crate) fn sighand(&self) -> Option<&Sighand> {
        self.sighand.as_deref()
    }

    pub(crate) fn signal_action(&self, signo: usize) -> hx_abi::SignalAction {
        self.sighand().map_or_else(Default::default, |table| table.action(signo))
    }

    pub(crate) fn memlock_limit(&self) -> Option<usize> {
        const CAP_IPC_LOCK: u32 = 1 << 14;
        const RLIMIT_MEMLOCK: usize = 8;
        (self.caps[0][0] & CAP_IPC_LOCK == 0).then_some(self.resource_limits[RLIMIT_MEMLOCK][0])
    }

    pub(crate) fn update_uids(&mut self, uid: u32, euid: u32, suid: u32) {
        let lost_root = [self.uid, self.euid, self.suid].contains(&0)
            && ![uid, euid, suid].contains(&0);
        for [effective, permitted, _] in &mut self.caps {
            if lost_root && !self.keepcaps {
                *permitted = 0;
                *effective = 0;
            } else if self.euid == 0 && euid != 0 {
                *effective = 0;
            } else if self.euid != 0 && euid == 0 {
                *effective = *permitted;
            }
        }
        self.uid = uid;
        self.euid = euid;
        self.suid = suid;
        self.fsuid = euid;
    }


    pub fn nofile_limit(&self) -> usize {
        self.resource_limits[RLIMIT_NOFILE][0]
    }

    pub fn alloc_tid(&mut self) -> usize {
        self.task_res_allocator.alloc()
    }

    pub fn dealloc_tid(&mut self, tid: usize) {
        self.task_res_allocator.dealloc(tid)
    }

    pub fn thread_count(&self) -> usize {
        self.tasks
            .iter()
            .flatten()
            .filter(|task| task.inner_exclusive_access().exit_code.is_none())
            .count()
    }

    /// Group-wide observations (signals, mount references) visit each live table once.
    pub(crate) fn file_tables(&self) -> Vec<Arc<Files>> {
        let mut seen = BTreeSet::new();
        self.tasks.iter().flatten().filter_map(|task| task.files())
            .filter(|files| seen.insert(files.id())).collect()
    }

    pub fn get_task(&self, tid: usize) -> Arc<TaskControlBlock> {
        self.tasks[tid].as_ref().unwrap().clone()
    }
}

impl ProcessControlBlock {
    pub(crate) fn group_in_session(pgid: usize, sid: usize) -> SysResult<Arc<PidHandle>> {
        for process in super::process_ids().into_iter().filter_map(super::pid2process) {
            let inner = process.inner_exclusive_access();
            if inner.pgid.0 == pgid {
                return if inner.sid.0 == sid { Ok(inner.pgid.clone()) } else { Err(Errno::EPERM) };
            }
        }
        Err(Errno::ESRCH)
    }

    pub(super) fn mark_reaped(&self) {
        debug_assert!(!self.is_reaped());
        self.reaped.store(true, Ordering::Release);
    }

    pub(super) fn is_reaped(&self) -> bool {
        self.reaped.load(Ordering::Acquire)
    }

    #[cfg_attr(feature = "lockdep", track_caller)]
    pub fn inner_exclusive_access(&self) -> IrqSpinGuard<'_, ProcessControlBlockInner> {
        self.inner.lock()
    }

    #[cfg_attr(feature = "lockdep", track_caller)]
    pub(crate) fn memory_exclusive_access(&self) -> IrqSpinGuard<'_, ProcessMemory> {
        self.memory_set.lock()
    }

    pub(crate) fn memory_for_mapping(&self) -> (IrqSpinGuard<'_, ProcessMemory>, Option<usize>) {
        let memory = self.memory_exclusive_access();
        if memory.space.future_lock == LockMode::Unlocked {
            return (memory, None);
        }
        // Only FUTURE needs the limit. Reacquire in process -> address-space order.
        drop(memory);
        let inner = self.inner_exclusive_access();
        (self.memory_exclusive_access(), inner.memlock_limit())
    }

    // Return the revalidated guard so the caller can publish mapping and metadata together.
    pub(crate) fn prepare_mapping<'a>(
        &'a self,
        memory: IrqSpinGuard<'a, ProcessMemory>,
        limit: Option<usize>,
        range: &Range<VirtPageNum>,
        permissions: MapPermission,
        backing: &VmaBacking,
    ) -> SysResult<(IrqSpinGuard<'a, ProcessMemory>, Vec<ResidentPage>)> {
        let files = crate::task::current_files();
        memory.space.check_future(range, limit)?;
        if memory.space.future_lock != LockMode::Eager
            || !permissions.intersects(MapPermission::R | MapPermission::X)
        {
            return Ok((memory, Vec::new()));
        }
        memory.space.check_replace(range)?;
        let version = memory.space.mapping_version();
        drop(memory);
        let pages = backing.populate(range.end.0 - range.start.0)?;
        let inner = self.inner_exclusive_access();
        let memory = self.memory_exclusive_access();
        if memory.space.mapping_version() != version || memory.space.future_lock != LockMode::Eager {
            return Err(Errno::EAGAIN);
        }
        if let VmaBacking::File { file, sysv: false, .. } = backing {
            if !files.contains_file(file) {
                return Err(Errno::EBADF);
            }
        }
        memory.space.check_future(range, inner.memlock_limit())?;
        Ok((memory, pages))
    }

    #[cfg_attr(feature = "lockdep", track_caller)]
    pub(crate) fn try_memory_exclusive_access(&self) -> Option<IrqSpinGuard<'_, ProcessMemory>> {
        self.memory_set.try_lock()
    }

    pub(crate) fn get_user_token(&self) -> usize {
        self.cached_user_token.load(Ordering::Acquire)
    }

    /// Replace this PCB's address-space binding (used by exec when the old
    /// binding may still be shared with other CLONE_VM process groups). The
    /// caller is the sole live task of this PCB and serializes with its own
    /// faults; other PCBs hold the old Arc independently.
    pub(crate) fn replace_memory_binding(
        &self,
        new: Arc<IrqSpinLock<ProcessMemory>>,
    ) -> Arc<IrqSpinLock<ProcessMemory>> {
        unsafe {
            let slot = core::ptr::addr_of!(self.memory_set) as *mut Arc<IrqSpinLock<ProcessMemory>>;
            core::ptr::replace(slot, new)
        }
    }

    /// Recycle an address space only when this PCB is its final owner.
    /// CLONE_VM cross-group children hold an Arc clone; their exit must not
    /// clear the parent's VMAs/pages or detach the shared shm segments.
    pub(crate) fn recycle_memory_if_exclusive(&self) -> Vec<ShmAttachment> {
        let mut memory = self.memory_exclusive_access();
        if Arc::strong_count(&self.memory_set) == 1 {
            memory.space.recycle_data_pages();
            core::mem::take(&mut memory.shm_attachments)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn flush_tty(&self) {
        let bytes = match self.inner.try_lock() {
            Some(mut inner) if !inner.tty_line_buf.is_empty() => {
                core::mem::take(&mut inner.tty_line_buf)
            }
            _ => return,
        };
        crate::console::write_bytes(&bytes);
    }

    pub fn new(source: Executable, executable: Option<&str>) -> Arc<Self> {
        let (mut memory_set, elf) = MemorySet::from_elf(source).expect("invalid initial executable");
        crate::syscall::signal::setup_signal_pages(&mut memory_set);
        // allocate a pid, and reserve a positive ID for the initial session/process group
        let pid_handle = Arc::new(pid_alloc());
        let group_handle = if pid_handle.0 == 0 {
            Arc::new(pid_alloc())
        } else {
            pid_handle.clone()
        };
        let process = Arc::new(Self {
            pid: pid_handle,
            group_exited: AtomicBool::new(false),
            cached_user_token: AtomicUsize::new(memory_set.token()),
            memory_set: Arc::new(IrqSpinLock::new_leveled(ProcessMemory {
                space: memory_set,
                shm_attachments: Vec::new(),
                brk_base: 0,
                brk: 0,
                mmap_top: MMAP_BASE,
            }, ADDRESS_SPACE_LOCK_LEVEL, "Process address space")),
            reaped: AtomicBool::new(false),
            inner: IrqSpinLock::new_leveled(ProcessControlBlockInner {
                    is_zombie: false,
                    group_exit: None,
                    parent: None,
                    children: Vec::new(),
                    child_waiters: HxWaitQueue::new(),
                    pgid: group_handle.clone(),
                    sid: group_handle,
                    execed: false,
                    job_stopped: false,
                    child_events: ChildEvents::default(),
                    retired_cpu: CpuUsage::default(),
                    waited_children_cpu: CpuUsage::default(),
                    leader_cred: crate::task::credentials::Credentials::initial(),
                    uid: 0,
                    euid: 0,
                    suid: 0,
                    fsuid: 0,
                    gid: 0,
                    egid: 0,
                    sgid: 0,
                    fsgid: 0,
                    groups: Vec::new(),
                    signals: SignalFlags::empty(),
                    tasks: Vec::new(),
                    task_res_allocator: RecycleAllocator::new(),
                    mutex_list: Vec::new(),
                    semaphore_list: Vec::new(),
                    condvar_list: Vec::new(),
                    executable: executable.map(String::from),
                    cmdline: None,
                    pdeathsig: 0,
                    exit_signal: 17,
                    dumpable: 1,
                    keepcaps: false,
                    no_new_privs: false,
                    timerslack_ns: 50_000,
                    caps: [[u32::MAX, u32::MAX, 0], [0x1ff, 0x1ff, 0]],
                    cap_bounding: [u32::MAX, 0x1ff],
                    itimers: [[0; 2]; 3],
                    cpu_soft_deadline_us: 0,
                    cpu_hard_deadline_us: 0,
                    sighand: Some(Sighand::empty()),
                    signal_pending: 0,
                    signal_info: Default::default(),
                    legacy_thread_exit: true,
                    resource_limits: DEFAULT_LIMITS,
                    tty_line_buf: Vec::new(),
                    #[cfg(feature = "elf_startup_stats")]
                    pending_exec: None,
                }, 2, "Process inner"),
        });
        // create a main thread, we should allocate ustack and trap_cx here
        let task = Arc::new(TaskControlBlock::new(
            Arc::clone(&process),
            elf.stack_base,
            true,
        ));
        // prepare trap_cx of main thread
        let (trap_cx, ustack_top) = {
            let task_inner = task.inner_exclusive_access();
            (task_inner.get_trap_cx(), task_inner.res.as_ref().unwrap().ustack_top())
        };
        let token = process.get_user_token();
        let initial_sp = Self::initial_stack(token, ustack_top, &[]);
        let kstack_top = task.kstack.get_top();
        *trap_cx = TrapContext::new_user(
            elf.entry,
            initial_sp,
            kernel_token(),
            kstack_top,
            trap_handler as *const () as usize,
        );
        // add main thread to the process
        let mut process_inner = process.inner_exclusive_access();
        process_inner.tasks.push(Some(Arc::clone(&task)));
        drop(process_inner);
        insert_into_pid2process(process.getpid(), Arc::clone(&process));
        process
    }

    #[cfg(feature = "oscomp_runner")]
    pub(super) fn set_initial_args(&self, args: &[&str]) {
        let mut inner = self.inner_exclusive_access();
        let token = self.get_user_token();
        let task = inner.get_task(0);
        inner.cmdline = Some(args.iter().flat_map(|arg| arg.bytes().chain(core::iter::once(0)))
            .take(PAGE_SIZE).collect::<Vec<_>>().into());
        drop(inner);
        let (trap_cx, stack_top) = {
            let inner = task.inner_exclusive_access();
            (inner.get_trap_cx(), inner.res.as_ref().unwrap().ustack_top())
        };
        trap_cx.set_sp(Self::initial_stack(token, stack_top, args));
    }

    fn initial_stack(token: usize, mut sp: usize, args: &[&str]) -> usize {
        let mut pointers = Vec::with_capacity(args.len());
        for arg in args {
            sp -= arg.len() + 1;
            for (offset, byte) in arg.bytes().chain(core::iter::once(0)).enumerate() {
                write_user(token, (sp + offset) as *mut u8, byte);
            }
            pointers.push(sp);
        }
        let word = core::mem::size_of::<usize>();
        // argc, argv, argv NULL, envp NULL, AT_NULL and its value.
        sp = (sp - (pointers.len() + 5) * word) & !15;
        for (index, pointer) in core::iter::once(args.len())
            .chain(pointers)
            .chain([0; 4])
            .enumerate()
        {
            write_user(token, (sp + index * word) as *mut usize, pointer);
        }
        sp
    }

    /// Only support processes with a single thread.
    pub fn exec(
        self: &Arc<Self>,
        source: Executable,
        path: &str,
        exec_name: &str,
        args: Vec<Vec<u8>>,
        envs: Vec<Vec<u8>>,
    ) -> SysResult<()> {
        const AUXV_ENTRIES: usize = 16;
        // Validate/prepare the image before any group handoff side effect: a
        // bad ELF must return ENOEXEC even with live siblings (Stage 6A).
        let (mut memory_set, elf) = MemorySet::from_exec(source, path)?;
        let caller = super::current_task().unwrap();
        let caller_tid = self.inner_exclusive_access().tasks.iter().position(|slot| {
            slot.as_ref().map_or(false, |task| Arc::ptr_eq(task, &caller))
        }).ok_or(Errno::ESRCH)?;
        let new_token = memory_set.token();
        let heap_start = 0x2000_0000.max(elf.stack_base + USER_STACK_SIZE + PAGE_SIZE);
        // A fixed-address interpreter can already occupy the usual heap start.
        let heap_base = memory_set
            .find_vacant((heap_start / PAGE_SIZE).into(), 1)
            .ok_or(Errno::ENOMEM)?
            .start.0 * PAGE_SIZE;
        let string_bytes = args.iter().chain(&envs).try_fold(0usize, |total, s| {
            total.checked_add(s.len() + 1)
        }).ok_or(Errno::E2BIG)?;
        let stack_words = 3 + args.len() + envs.len() + AUXV_ENTRIES * 2;
        // Leave room for AT_RANDOM and the two alignment adjustments.
        let phdr_copy_bytes = if elf.program_addr.is_some() { 0 } else { elf.programs.len() };
        let fixed_bytes = phdr_copy_bytes + stack_words * core::mem::size_of::<usize>()
            + exec_name.len() + 1 + 16 + 7 + 15;
        if fixed_bytes > USER_STACK_SIZE || string_bytes > USER_STACK_SIZE - fixed_bytes {
            return Err(Errno::E2BIG); // E2BIG
        }
        // 信号投递用的用户页：可执行 stub + 保存的 trap context
        self.flush_tty();
        crate::syscall::signal::setup_signal_pages(&mut memory_set);
        let task = Arc::clone(&caller);
        let stack_required = fixed_bytes + string_bytes;
        #[cfg(target_arch = "riscv64")]
        assert!(TaskUserRes::map_user_stack(&mut memory_set, elf.stack_base, stack_required));
        #[cfg(not(target_arch = "riscv64"))]
        let (trap_cx_ppn, launch_tid) = {
            let tid = task.inner_exclusive_access().res.as_ref().unwrap().tid;
            (TaskUserRes::map_user_res(&mut memory_set, elf.stack_base, tid, stack_required), tid)
        };
        // Fallible fd preparation is the last step before committing the image.
        let (files_id, close_fds) = task.apply_files(true, Files::detach_cloexec)?;
        // Stage 6B/C: ask every live sibling to leave at its next trap, then
        // wait until it is off CPU before replacing the image.  The leader's
        // slot is retained as a dead placeholder until the caller is promoted.
        if self.inner_exclusive_access().tasks.iter().flatten().count() != 1 || caller_tid != 0 {
            loop {
                let mut done = true;
                let mut to_wake = Vec::new();
                let mut force_retire = Vec::new();
                {
                    let inner = self.inner_exclusive_access();
                    for (idx, slot) in inner.tasks.iter().enumerate() {
                        if idx == caller_tid { continue; }
                        let Some(other) = slot else { continue };
                        let (exited_off_cpu, blocking) = {
                            let inner = other.inner_exclusive_access();
                            (inner.exit_code.is_some() && !inner.on_cpu,
                             matches!(inner.task_status, crate::task::TaskStatus::Blocking) && !inner.on_cpu)
                        };
                        if exited_off_cpu { continue; }
                        if blocking {
                            force_retire.push((idx, Arc::clone(other)));
                            continue;
                        }
                        done = false;
                        other.exec_terminate.store(true, core::sync::atomic::Ordering::Release);
                        to_wake.push(Arc::clone(other));
                    }
                }
                for (idx, other) in force_retire {
                    let (clear_child_tid, robust_list) = {
                        let ti = other.inner_exclusive_access();
                        (ti.clear_child_tid, ti.robust_list)
                    };
                    if clear_child_tid != 0 || robust_list != 0 {
                        let token = self.get_user_token();
                        if robust_list != 0 {
                            crate::syscall::futex::exit_robust_list(&other, token);
                        }
                        if clear_child_tid != 0
                            && crate::mm::clear_child_tid(self, token, clear_child_tid)
                        {
                            crate::syscall::futex::wake_one(token, clear_child_tid);
                        }
                    }
                    crate::syscall::futex::remove_task(&other);
                    crate::task::clear_wait_tokens(&other);
                    crate::timer::interrupt_sleep(&other);
                    other.wake_permit.store(false, core::sync::atomic::Ordering::SeqCst);
                    other.inner_exclusive_access().exit_code = Some(0);
                    let mut pi = self.inner_exclusive_access();
                    if pi.tasks.get(idx).and_then(Option::as_ref).map_or(false, |t| Arc::ptr_eq(t, &other)) {
                        pi.tasks[idx] = None;
                    }
                    drop(pi);
                    drop(other);
                }
                for other in to_wake {
                    other.wake_permit.store(true, core::sync::atomic::Ordering::SeqCst);
                    crate::syscall::signal::wake_exec_sibling(&other);
                }
                if done { break; }
                super::suspend_current_and_run_next();
            }
            let mut inner = self.inner_exclusive_access();
            let dead_leader = if caller_tid != 0 { inner.tasks[0].take() } else { None };
            if caller_tid != 0 {
                inner.tasks[caller_tid] = None;
                inner.tasks[0] = Some(Arc::clone(&caller));
            }
            drop(inner);
            drop(dead_leader);
        }
        let active_cpus = memory_set.active_cpus();
        let new_memory = Arc::new(IrqSpinLock::new_leveled(ProcessMemory {
            space: memory_set,
            shm_attachments: Vec::new(),
            brk_base: heap_base,
            brk: heap_base,
            mmap_top: MMAP_BASE,
        }, ADDRESS_SPACE_LOCK_LEVEL, "Process address space"));
        let old_binding = self.replace_memory_binding(new_memory);
        super::processor::replace_current_address_space(active_cpus, new_token);
        self.cached_user_token.store(new_token, Ordering::Release);
        #[cfg(feature = "process_probe")]
        super::probe::record("exec", self.getpid(), 0, 0);
        let old_attachments = if Arc::strong_count(&old_binding) == 1 {
            let mut old_memory = old_binding.lock();
            core::mem::take(&mut old_memory.shm_attachments)
        } else {
            Vec::new()
        };
        drop(old_binding);
        for attachment in old_attachments {
            shm_detach_id(attachment.id, self.getpid());
        }
        let promoted = self.inner_exclusive_access().tasks.first().and_then(|slot| slot.as_ref()).map_or(false, |leader| Arc::ptr_eq(leader, &task));
        let exec_cred = task.credentials().for_exec();
        // The new address space already contains the main thread's stack and trap frame.
        let mut task_inner = task.inner_exclusive_access();
        task_inner.credentials = exec_cred.clone();
        if promoted {
            task_inner.res.as_mut().unwrap().tid = 0;
        }
        task_inner.clear_child_tid = 0;
        task_inner.robust_list = 0;
        task_inner.alt_stack = Default::default();
        {
            let short = path.rsplit('/').next().unwrap_or(path).as_bytes();
            let mut comm = [0u8; 16];
            let n = short.len().min(15);
            comm[..n].copy_from_slice(&short[..n]);
            task_inner.comm = comm;
        }
        task_inner.res.as_mut().unwrap().ustack_base = elf.stack_base;
        #[cfg(not(target_arch = "riscv64"))]
        {
            task_inner.trap_cx_ppn = trap_cx_ppn;
            let res = task_inner.res.as_mut().unwrap();
            res.trap_slot = launch_tid;
            // The exec image's trap page is mapped by launch TID, not from
            // the shared-slot allocator; do not return that TID to its pool.
            res.shared_trap_slot = false;
        }
        drop(task_inner);
        let mut exec_sighand = Sighand::empty();
        let mut reclassify_parent = None;
        let (uid, euid, gid, egid, old_sighand) = {
            let mut pinner = self.inner_exclusive_access();
            pinner.suid = pinner.euid;
            pinner.sgid = pinner.egid;
            pinner.fsuid = pinner.euid;
            pinner.fsgid = pinner.egid;
            pinner.dumpable = 1;
            pinner.leader_cred = exec_cred.clone();
            pinner.keepcaps = false;
            if pinner.uid != 0 && pinner.euid != 0 {
                for [effective, permitted, _] in &mut pinner.caps {
                    *effective = 0;
                    *permitted = 0;
                }
            }
            pinner.executable = Some(String::from(path));
            pinner.cmdline = Some(args.iter().flat_map(|arg| arg.iter().copied().chain(core::iter::once(0)))
                .take(PAGE_SIZE).collect::<Vec<_>>().into());
            pinner.legacy_thread_exit = true;
            // Successful exec moves a non-SIGCHLD clone into the normal
            // wait class; wake __WCLONE waiters so they return ECHILD/retry.
            if pinner.exit_signal != 17 {
                pinner.exit_signal = 17;
                reclassify_parent = pinner.parent.as_ref().and_then(|p| p.upgrade());
            }
            pinner.execed = true;
            Arc::get_mut(&mut exec_sighand).unwrap().reset_from(pinner.sighand().unwrap());
            let old_sighand = pinner.sighand.replace(exec_sighand);
            (pinner.uid, pinner.euid, pinner.gid, pinner.egid, old_sighand)
        };
        drop(old_sighand);
        super::family::wake_parent(reclassify_parent);
        crate::syscall::fs::notify_file_closes(self, files_id, close_fds, false);
        // ---- 构造 Linux 进程启动栈 ----
        // 低地址 -> 高地址：argc | argv[..] | NULL | envp[..] | NULL | auxv | 字符串/程序头/随机数
        let mut sp = elf.stack_base + USER_STACK_SIZE;
        let argc = args.len();

        // 环境变量字符串（和参数字符串一样放高地址）
        let mut env_ptrs: Vec<usize> = Vec::with_capacity(envs.len());
        for env in envs.iter().rev() {
            sp -= env.len() + 1;
            let mut ep = sp;
            for c in env {
                write_user(new_token, ep as *mut u8, *c);
                ep += 1;
            }
            write_user(new_token, ep as *mut u8, 0);
            env_ptrs.push(sp);
        }
        env_ptrs.reverse();

        // 1. 参数字符串（先放到高地址区）
        let mut arg_ptrs: Vec<usize> = Vec::with_capacity(argc);
        for arg in args.iter().rev() {
            sp -= arg.len() + 1;
            let mut p = sp;
            for c in arg {
                write_user(new_token, p as *mut u8, *c);
                p += 1;
            }
            write_user(new_token, p as *mut u8, 0);
            arg_ptrs.push(sp);
        }
        arg_ptrs.reverse();

        sp -= exec_name.len() + 1;
        let execfn_addr = sp;
        for (i, byte) in exec_name.bytes().chain(core::iter::once(0)).enumerate() {
            write_user(new_token, (execfn_addr + i) as *mut u8, byte);
        }
        // ld.so derives the main executable's load bias from its mapped program table.
        let phdr_addr = if let Some(address) = elf.program_addr {
            address
        } else {
            sp -= elf.programs.len();
            sp -= sp % 8;
            for (i, &byte) in elf.programs.iter().enumerate() {
                write_user(new_token, (sp + i) as *mut u8, byte);
            }
            sp
        };

        // 3. AT_RANDOM 的 16 字节
        sp -= 16;
        let random_addr = sp;
        for i in 0..16usize {
            let byte = (i as u8).wrapping_mul(37).wrapping_add(11);
            write_user(new_token, (random_addr + i) as *mut u8, byte);
        }

        // 4. 数组区：argc / argv / envp / auxv 必须连续
        let auxv: [(usize, usize); AUXV_ENTRIES] = [
            (3, phdr_addr),
            (4, elf.program_entry_size()),
            (5, elf.program_count()),
            (6, PAGE_SIZE),
            (7, elf.interpreter_base),
            (9, elf.entry),
            (11, uid as usize),
            (12, euid as usize),
            (13, gid as usize),
            (14, egid as usize),
            (23, 0),
            (25, random_addr),
            (31, execfn_addr),
            (17, 100),
            (16, 0),
            (0, 0),
        ];
        sp -= stack_words * core::mem::size_of::<usize>();
        sp -= sp % 16;
        let base = sp;
        let sz = core::mem::size_of::<usize>();
        write_user(new_token, base as *mut usize, argc);
        for i in 0..argc {
            write_user(new_token, (base + (1 + i) * sz) as *mut usize, arg_ptrs[i]);
        }
        write_user(new_token, (base + (1 + argc) * sz) as *mut usize, 0);
        for (i, p) in env_ptrs.iter().enumerate() {
            write_user(new_token, (base + (2 + argc + i) * sz) as *mut usize, *p);
        }
        let envc = env_ptrs.len();
        write_user(new_token, (base + (2 + argc + envc) * sz) as *mut usize, 0);
        for (i, (t, v)) in auxv.iter().enumerate() {
            write_user(new_token, (base + (3 + argc + envc + i * 2) * sz) as *mut usize, *t);
            write_user(new_token, (base + (4 + argc + envc + i * 2) * sz) as *mut usize, *v);
        }
        let trap_cx = TrapContext::new_user(
            elf.start_entry,
            base,
            kernel_token(),
            task.kstack.get_top(),
            trap_handler as *const () as usize,
        );
        {
            let mut task_inner = task.inner_exclusive_access();
            *task_inner.get_trap_cx() = trap_cx;
            let vfork_completion = task_inner.vfork_completion.take();
            drop(task_inner);
            if let Some(completion) = vfork_completion {
                completion.complete();
            }
        }
        if promoted {
            task.promote_to_leader();
        }
        Ok(())
    }

    /// Only support processes with a single thread.
    pub fn fork(
        self: &Arc<Self>,
        stack: usize,
        tls: Option<usize>,
        exit_signal: usize,
        clear_sighand: bool,
        share_sighand: bool,
        share_files: bool,
        share_fs: bool,
        share_mm: bool,
        vfork_completion: Option<Arc<crate::task::VforkCompletion>>,
        set_child_tid: Option<usize>,
        clear_child_tid: Option<usize>,
        pid: Option<PidHandle>,
    ) -> SysResult<usize> {
        #[cfg(feature = "elf_startup_stats")]
        crate::fork_stats::begin();
        self.flush_tty();
        let fs_context = super::current_task().unwrap().inherit_fs_context(share_fs);
        let source_sighand = self.inner_exclusive_access().sighand.clone().ok_or(Errno::EAGAIN)?;
        let sighand = Sighand::inherit(&source_sighand, share_sighand, clear_sighand);
        // Fork from the calling thread, even when it is not the group leader
        // or siblings exist. The child copies only the caller's user context;
        // other threads are not recreated in the new process image.
        let parent = self.inner_exclusive_access();
        let kstack = try_kstack_alloc().ok_or(Errno::ENOMEM)?;
        let files = super::current_task().unwrap().inherit_files(share_files)?;
        #[cfg(target_arch = "riscv64")]
        let trap_frame = crate::mm::frame_alloc().ok_or(Errno::ENOMEM)?;
        let memory = if share_mm {
            // Cross-group CLONE_VM shares the exact address-space binding;
            // the group's Arc owns it, not any one thread/PCB.
            self.memory_set.clone()
        } else {
            let mut parent_memory = self.memory_exclusive_access();
            Arc::new(IrqSpinLock::new_leveled(ProcessMemory {
                space: parent_memory.space.fork()?,
                shm_attachments: parent_memory.shm_attachments.clone(),
                brk_base: parent_memory.brk_base,
                brk: parent_memory.brk,
                mmap_top: parent_memory.mmap_top,
            }, ADDRESS_SPACE_LOCK_LEVEL, "Process address space"))
        };
        let pid = Arc::new(pid.unwrap_or_else(pid_alloc));
        if !share_mm {
            let memory_guard = memory.lock();
            for attachment in &memory_guard.shm_attachments {
                crate::syscall::sysvipc::shm_attach_id(attachment.id);
            }
        }
        // create child process pcb
        let child = Arc::new(Self {
            pid,
            group_exited: AtomicBool::new(false),
            cached_user_token: AtomicUsize::new(if share_mm { self.cached_user_token.load(Ordering::Acquire) } else { memory.lock().space.token() }),
            memory_set: memory,
            reaped: AtomicBool::new(false),
            inner: IrqSpinLock::new_leveled(ProcessControlBlockInner {
                    is_zombie: false,
                    group_exit: None,
                    parent: Some(Arc::downgrade(self)),
                    children: Vec::new(),
                    child_waiters: HxWaitQueue::new(),
                    pgid: parent.pgid.clone(),
                    sid: parent.sid.clone(),
                    execed: false,
                    job_stopped: false,
                    child_events: ChildEvents::default(),
                    retired_cpu: CpuUsage::default(),
                    waited_children_cpu: CpuUsage::default(),
                    leader_cred: crate::task::current_credentials(),
                    uid: parent.uid,
                    euid: parent.euid,
                    suid: parent.suid,
                    fsuid: parent.fsuid,
                    gid: parent.gid,
                    egid: parent.egid,
                    sgid: parent.sgid,
                    fsgid: parent.fsgid,
                    groups: parent.groups.clone(),
                    signals: SignalFlags::empty(),
                    tasks: Vec::new(),
                    task_res_allocator: RecycleAllocator::new(),
                    mutex_list: Vec::new(),
                    semaphore_list: Vec::new(),
                    condvar_list: Vec::new(),
                    executable: parent.executable.clone(),
                    cmdline: parent.cmdline.clone(),
                    pdeathsig: 0,
                    exit_signal,
                    dumpable: parent.dumpable,
                    keepcaps: parent.keepcaps,
                    no_new_privs: parent.no_new_privs,
                    timerslack_ns: parent.timerslack_ns,
                    caps: parent.caps,
                    cap_bounding: parent.cap_bounding,
                    itimers: [[0; 2]; 3],
                    cpu_soft_deadline_us: 0,
                    cpu_hard_deadline_us: 0,
                    sighand: Some(sighand),
                    signal_pending: 0,
                    signal_info: Default::default(),
                    legacy_thread_exit: parent.legacy_thread_exit,
                    resource_limits: parent.resource_limits,
                    tty_line_buf: Vec::new(),
                    #[cfg(feature = "elf_startup_stats")]
                    pending_exec: None,
                }, 2, "Process inner"),
        });
        // 子进程继承父进程的工作目录
        let parent_cpu_limit = parent.resource_limits[0];
        let (ustack_base, parent_cx, signal_mask, alt_stack, cpu_affinity, sched, parent_group) = {
            let parent_task = super::current_task().unwrap();
            let thread = parent_task.inner_exclusive_access();
            (thread.res.as_ref().unwrap().ustack_base(), *thread.get_trap_cx(),
             thread.signal_mask, thread.alt_stack, thread.cpu_affinity, thread.sched.for_fork(),
             thread.sched_group)
        };
        drop(parent);
        if parent_cpu_limit != [usize::MAX; 2] {
            crate::syscall::signal::arm_cpu_limit(&child, parent_cpu_limit[0], parent_cpu_limit[1]);
        }
        // create main thread of child process
        let task = Arc::new(TaskControlBlock::for_fork(
            Arc::clone(&child),
            ustack_base,
            kstack,
            cpu_affinity,
            #[cfg(target_arch = "riscv64")]
            trap_frame,
            files,
            fs_context,
        ));
        let sched = crate::task::admit_inherited_deadline(&task, sched);
        // attach task to child process
        let mut child_inner = child.inner_exclusive_access();
        child_inner.tasks.push(Some(Arc::clone(&task)));
        drop(child_inner);
        let mut task_inner = task.inner_exclusive_access();
        task_inner.signal_mask = signal_mask;
        task_inner.alt_stack = if share_mm { Default::default() } else { alt_stack };
        if share_mm {
            #[cfg(not(target_arch = "riscv64"))]
            {
                if let Some(res) = task_inner.res.as_mut() {
                    assert!(res.assign_shared_trap_slot(), "out of shared trap contexts");
                }
                let ppn = task_inner.res.as_ref().unwrap().trap_cx_ppn();
                task_inner.trap_cx_ppn = ppn;
            }
            if let Some(res) = task_inner.res.as_mut() {
                res.set_owns_stack(false);
            }
        }
        task_inner.sched = sched;
        crate::task::apply_sched_change(&mut task_inner, &sched);
        task_inner.set_child_tid = set_child_tid;
        task_inner.vfork_completion = vfork_completion;
        task_inner.clear_child_tid = clear_child_tid.unwrap_or(0);
        let trap_cx = task_inner.get_trap_cx();
        *trap_cx = parent_cx;
        trap_cx.set_kernel_sp(task.kstack.get_top());
        if stack != 0 {
            trap_cx.set_sp(stack);
        }
        if let Some(tls) = tls {
            trap_cx.set_tls(tls);
        }
        trap_cx.set_return_value(0);
        drop(task_inner);
        let _ = crate::task::group_join(&task, parent_group);
        insert_into_pid2process(child.getpid(), Arc::clone(&child));
        let caller = super::current_task().unwrap();
        self.inner_exclusive_access().children.push(ChildRef::new(Arc::clone(&child), &caller));
        #[cfg(feature = "process_probe")]
        super::probe::record("spawn", child.getpid(), 0, 0);
        // add this thread to scheduler
        add_task(task);
        #[cfg(feature = "elf_startup_stats")]
        crate::fork_stats::prepared(child.getpid());
        Ok(child.getpid())
    }

    pub fn getpid(&self) -> usize {
        self.pid.0
    }
}
