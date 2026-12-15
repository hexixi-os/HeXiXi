use super::cpu_usage::CpuUsage;
use super::family::{ChildEvents, ChildRef};
use crate::sync::{park_until_termination, register_event, HxWaitQueue};
use hx_abi::Errno;
use hx_abi::SysResult;
use super::files::Files;
use super::sighand::Sighand;
use super::id::{try_kstack_alloc, RecycleAllocator, TaskUserRes};
use super::manager::insert_into_pid2process;
use super::{add_task, pid_alloc, PidHandle, SignalFlags, TaskControlBlock};
use crate::config::PAGE_SIZE;
use crate::fs::Executable;
use crate::mm::{write_user, MemorySet, Mm, KERNEL_SPACE};
use crate::sync::IrqSpinLock;
use crate::syscall::sync::{Condvar, Mutex, Semaphore};
use crate::arch::TrapFrameOps;
use crate::trap::{trap_handler, TrapContext};
use alloc::collections::BTreeSet;
use alloc::sync::{Arc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use hx_sync::IrqSpinGuard;
use core::sync::atomic::{AtomicBool, Ordering};

pub(crate) const RLIMIT_NOFILE: usize = 7;
pub(crate) const MAX_OPEN_FILES: usize = 1_048_576;
const DEFAULT_LIMITS: [[usize; 2]; 16] = {
    let mut limits = [[usize::MAX; 2]; 16];
    limits[3] = [8 * 1024 * 1024; 2]; // RLIMIT_STACK
    limits[4] = [8 * 1024 * 1024; 2]; // RLIMIT_CORE
    limits[RLIMIT_NOFILE] = [1024; 2];
    limits
};

pub(crate) struct ForkOptions {
    pub(crate) stack: usize,
    pub(crate) tls: Option<usize>,
    pub(crate) exit_signal: usize,
    pub(crate) clear_sighand: bool,
    pub(crate) share_sighand: bool,
    pub(crate) share_files: bool,
    pub(crate) share_fs: bool,
    pub(crate) share_mm: bool,
    pub(crate) vfork_completion: Option<Arc<super::VforkCompletion>>,
    pub(crate) set_parent_tid: Option<usize>,
    pub(crate) set_child_tid: Option<usize>,
    pub(crate) clear_child_tid: Option<usize>,
    pub(crate) pid: Option<PidHandle>,
}

pub struct ProcessControlBlock {
    // immutable
    pub pid: Arc<PidHandle>,
    // Once the wait relation is removed, lookups must not find this process
    // even before the registry entry can be unlinked outside the PCB locks.
    reaped: AtomicBool,
    // mutable
    inner: IrqSpinLock<ProcessControlBlockInner>,
}

struct ExecOwner {
    tid: usize,
    waiters: HxWaitQueue,
}

pub struct ProcessControlBlockInner {
    pub is_zombie: bool,
    /// The first group exit selects the exit code and the parent-visible wait status.
    pub(crate) group_exit: Option<(i32, i32)>,
    // Valid until the owner adopts the TGID, under the same membership lock.
    exec_owner: Option<ExecOwner>,
    pub(super) vfork_completion: Option<Arc<super::VforkCompletion>>,
    pub(crate) mm: Option<Arc<Mm>>,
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

    pub fn get_user_token(&self) -> usize {
        self.mm.as_ref().expect("live process without Mm").token()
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

    pub(crate) fn accepts_new_tasks(&self) -> bool {
        !self.is_zombie && self.group_exit.is_none() && self.exec_owner.is_none()
    }

    pub(crate) fn exec_retires(&self, task: &TaskControlBlock) -> bool {
        self.exec_owner.as_ref().map_or(false, |owner| owner.tid != task.linux_tid())
    }

    pub(crate) fn begin_group_exit(&mut self, status: (i32, i32)) -> bool {
        if self.group_exit.is_some() {
            return false;
        }
        self.group_exit = Some(status);
        self.exec_owner = None;
        true
    }

    pub(super) fn exec_waiters(&self) -> Option<HxWaitQueue> {
        self.exec_owner.as_ref().map(|owner| owner.waiters.clone())
    }

    fn siblings_quiescent(&self, caller: &Arc<TaskControlBlock>) -> bool {
        self.tasks.iter().flatten().all(|task| {
            if Arc::ptr_eq(task, caller) {
                return true;
            }
            let thread = task.inner_exclusive_access();
            thread.exit_code.is_some() && !thread.on_cpu
        })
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

    /// 拿不到（已被借用）时返回 None，供内核代用户访问内存/补缺页时探测使用
    pub fn try_inner_exclusive_access(&self) -> Option<IrqSpinGuard<'_, ProcessControlBlockInner>> {
        self.inner.try_lock()
    }

    pub(crate) fn mm(&self) -> Option<Arc<Mm>> {
        self.inner_exclusive_access().mm.clone()
    }

    pub(crate) fn flush_tty(&self) {
        let bytes = match self.try_inner_exclusive_access() {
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
            reaped: AtomicBool::new(false),
            inner: IrqSpinLock::new_leveled(ProcessControlBlockInner {
                    is_zombie: false,
                    group_exit: None,
                    exec_owner: None,
                    vfork_completion: None,
                    mm: Some(Mm::new(memory_set, 0)),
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
                }, 2, "Process group state"),
        });
        // create a main thread, we should allocate ustack and trap_cx here
        let task = Arc::new(TaskControlBlock::new(
            Arc::clone(&process),
            elf.stack_base,
        ));
        // prepare trap_cx of main thread
        let (trap_cx, ustack_top) = {
            let task_inner = task.inner_exclusive_access();
            (task_inner.get_trap_cx(), task_inner.res.as_ref().unwrap().ustack_top())
        };
        let token = process.inner_exclusive_access().get_user_token();
        let initial_sp = Self::initial_stack(token, ustack_top, &[]);
        let kstack_top = task.kstack.get_top();
        *trap_cx = TrapContext::new_user(
            elf.entry,
            initial_sp,
            KERNEL_SPACE.lock().token(),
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
        let token = inner.get_user_token();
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

    /// Commit a prepared image once the caller is the sole runnable member.
    /// Siblings can already have exited, but this path does not yet stop live ones.
    pub fn exec(
        self: &Arc<Self>,
        source: Executable,
        path: &str,
        exec_name: &str,
        args: Vec<Vec<u8>>,
        envs: Vec<Vec<u8>>,
    ) -> SysResult<()> {
        let task = super::current_task().unwrap();
        if !self.inner_exclusive_access().accepts_new_tasks() {
            return Err(Errno::EBUSY);
        }
        let super::exec::ExecImage { memory, context, stack_base, heap_base, identity_auxv } =
            super::exec::ExecImage::prepare(source, path, exec_name, &args, &envs, task.kstack.get_top())?;
        let executable = String::from(path);
        let cmdline = args.iter().flat_map(|arg| arg.iter().copied().chain(core::iter::once(0)))
            .take(PAGE_SIZE).collect::<Vec<_>>().into();
        let short = path.rsplit('/').next().unwrap_or(path).as_bytes();
        let mut comm = [0; 16];
        let n = short.len().min(15);
        comm[..n].copy_from_slice(&short[..n]);
        let members = alloc::vec![Some(task.clone())];
        let mut exec_files = task.prepare_exec_files()?;
        // Allocate before requesting sibling retirement; sample only at commit.
        let mut exec_sighand = Sighand::empty();
        let mm = Mm::new(memory, heap_base);
        let owner = task.linux_tid();
        let exec_owner = ExecOwner { tid: owner, waiters: HxWaitQueue::new() };
        self.flush_tty();
        let retired_live_siblings = {
            let mut group = self.inner_exclusive_access();
            if !group.accepts_new_tasks() {
                return Err(Errno::EBUSY);
            }
            group.exec_owner = Some(exec_owner);
            let mut requested = false;
            for sibling in group.tasks.iter().flatten().filter(|sibling| !Arc::ptr_eq(sibling, &task)) {
                if sibling.inner_exclusive_access().exit_code.is_none() {
                    requested = true;
                    crate::syscall::signal::wake_terminating_task(sibling);
                }
            }
            requested
        };

        // A TCB with an exit code can still be running on its kernel stack.
        // Test and register under the lock used by PostSwitch::Recycle.
        let ids = loop {
            let token = {
                let group = self.inner_exclusive_access();
                if group.group_exit.is_some() {
                    return Err(Errno::EINTR);
                }
                if group.siblings_quiescent(&task) {
                    break [group.uid, group.euid, group.gid, group.egid];
                }
                register_event(&group.exec_owner.as_ref().unwrap().waiters)
            };
            park_until_termination(token)?;
        };
        // Credential changes by siblings during ELF preparation must be visible
        // to the new image, just like descriptor changes before convergence.
        for (i, value) in ids.into_iter().enumerate() {
            let addr = identity_auxv + i * 2 * core::mem::size_of::<usize>();
            write_user(mm.token(), addr as *mut usize, value as usize);
        }

        let mut reclassify_parent = None;
        let (old_mm, old_mapping, old_tid, retired, vfork, files_id, old_files, old_sighand) = loop {
            let mut group = self.inner_exclusive_access();
            if group.group_exit.is_some() {
                return Err(Errno::EINTR);
            }
            debug_assert_eq!(group.exec_owner.as_ref().map(|entry| entry.tid), Some(owner));
            debug_assert!(group.siblings_quiescent(&task));
            let (files_id, old_files) = match task.install_exec_files(&mut exec_files) {
                Ok(installed) => installed,
                Err(capacity) => {
                    // A sharer can open more fds or change flags after planning.
                    // Do not freeze their table or allocate under the PCB lock.
                    drop(group);
                    if let Err(error) = exec_files.reserve(capacity) {
                        if retired_live_siblings {
                            // The old image is no longer viable. Unwind the
                            // syscall, but force a group exit before user mode.
                            crate::syscall::signal::terminate_thread_group(self);
                        } else {
                            self.inner_exclusive_access().exec_owner = None;
                        }
                        return Err(error);
                    }
                    continue;
                }
            };
            Arc::get_mut(&mut exec_sighand).unwrap().reset_from(group.sighand().unwrap());
            let old_sighand = group.sighand.replace(exec_sighand);
            let slot = task.inner_exclusive_access().res.as_ref().unwrap().tid;
            let mut retired = core::mem::replace(&mut group.tasks, members);
            let survivor = retired[slot].take().unwrap();
            debug_assert!(Arc::ptr_eq(&survivor, &task));
            if slot != 0 {
                let leader = retired[0].as_ref().expect("missing retired leader");
                // Transfer ownership of the local slot consumed by the caller.
                // The old leader releases that slot when its resources are dropped.
                let mut leader = leader.inner_exclusive_access();
                leader.res.as_mut().unwrap().tid = slot;
            }
            let mut thread = task.inner_exclusive_access();
            let res = thread.res.as_mut().unwrap();
            res.tid = 0;
            super::processor::replace_current_address_space(mm.active_cpus());
            let old_mapping = res.replace_image(mm.clone(), stack_base, context);
            let old_tid = task.adopt_group_id(&mut thread, self.getpid());
            thread.clear_child_tid = 0;
            thread.robust_list = 0;
            thread.alt_stack = Default::default();
            thread.comm = comm;
            let old_mm = group.mm.replace(mm).unwrap();
            group.suid = group.euid;
            group.sgid = group.egid;
            group.fsuid = group.euid;
            group.fsgid = group.egid;
            group.dumpable = 1;
            group.keepcaps = false;
            if group.uid != 0 && group.euid != 0 {
                for [effective, permitted, _] in &mut group.caps {
                    *effective = 0;
                    *permitted = 0;
                }
            }
            group.executable = Some(executable);
            group.cmdline = Some(cmdline);
            group.legacy_thread_exit = true;
            // Only successful exec changes the wait class. A parent in
            // __WCLONE may now have no matching child, even before we exit.
            if group.exit_signal != crate::syscall::signal::SIGCHLD {
                group.exit_signal = crate::syscall::signal::SIGCHLD;
                reclassify_parent = group.parent.as_ref().and_then(Weak::upgrade);
            }
            group.execed = true;
            group.exec_owner = None;
            break (old_mm, old_mapping, old_tid, retired, group.vfork_completion.take(),
                   files_id, old_files, old_sighand);
        };
        #[cfg(feature = "process_probe")]
        super::probe::record("exec", self.getpid(), 0, 0);
        super::family::wake_parent(reclassify_parent);
        // Release leases, TID reservations and stack owners only after publication.
        drop(retired);
        drop(old_tid);
        old_mm.group_leaving(self.getpid());
        drop(old_mapping);
        drop(old_mm);
        drop(old_files);
        drop(old_sighand);
        crate::syscall::fs::notify_file_closes(self, files_id, exec_files.into_closed(), false);
        if let Some(completion) = vfork {
            completion.complete();
        }
        Ok(())
    }

    /// Create one task in a new thread group, with a private or shared Mm.
    pub(crate) fn fork(self: &Arc<Self>, options: ForkOptions) -> SysResult<usize> {
        let ForkOptions {
            stack, tls, exit_signal, clear_sighand, share_sighand, share_files, share_fs, share_mm,
            vfork_completion,
            set_parent_tid, set_child_tid, clear_child_tid, pid,
        } = options;
        #[cfg(feature = "elf_startup_stats")]
        crate::fork_stats::begin();
        self.flush_tty();
        let caller = super::current_task().unwrap();
        let parent_mm = caller.mm();
        // Take the caller's filesystem snapshot without holding the group lock.
        let fs_context = caller.inherit_fs_context(share_fs);
        let source_sighand = self.inner_exclusive_access().sighand.clone().ok_or(Errno::EAGAIN)?;
        let sighand = Sighand::inherit(&source_sighand, share_sighand, clear_sighand);
        let parent = self.inner_exclusive_access();
        if !parent.accepts_new_tasks() {
            return Err(Errno::EAGAIN);
        }
        let (ustack_base, parent_cx, signal_mask, alt_stack, cpu_affinity, sched) = {
            let thread = caller.inner_exclusive_access();
            (thread.res.as_ref().unwrap().ustack_base, *thread.get_trap_cx(), thread.signal_mask,
             if share_mm { Default::default() } else { thread.alt_stack },
             thread.cpu_affinity, thread.sched.for_fork())
        };
        let kstack = try_kstack_alloc().ok_or(Errno::ENOMEM)?;
        let files = caller.inherit_files(share_files)?;
        // Avoid dropping cloned descriptions under the PCB lock on fork failure.
        let address_space = if share_mm {
            parent_mm.lock().memory_set.try_user_context().map(|context| (parent_mm.clone(), context)).ok_or(Errno::ENOMEM)
        } else {
            parent_mm.fork()
        };
        let (child_mm, context) = match address_space {
            Ok(result) => result,
            Err(error) => {
                drop(parent);
                return Err(error);
            }
        };
        let pid = Arc::new(pid.unwrap_or_else(pid_alloc));
        // create child process pcb
        let child = Arc::new(Self {
            pid,
            reaped: AtomicBool::new(false),
            inner: IrqSpinLock::new_leveled(ProcessControlBlockInner {
                    is_zombie: false,
                    group_exit: None,
                    exec_owner: None,
                    vfork_completion,
                    mm: Some(child_mm.clone()),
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
                }, 2, "Process group state"),
        });
        let parent_cpu_limit = parent.resource_limits[0];
        drop(parent);
        let res = TaskUserRes::for_fork(&child, child_mm.clone(), ustack_base, context);
        let task = Arc::new(TaskControlBlock::for_fork(
            Arc::clone(&child),
            res,
            kstack,
            cpu_affinity,
            files,
            fs_context,
        ));
        // attach task to child process
        let mut child_inner = child.inner_exclusive_access();
        child_inner.tasks.push(Some(Arc::clone(&task)));
        drop(child_inner);
        let mut task_inner = task.inner_exclusive_access();
        task_inner.signal_mask = signal_mask;
        task_inner.alt_stack = alt_stack;
        task_inner.sched = sched;
        task_inner.set_child_tid = set_child_tid;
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
        let commit = (|| {
            #[cfg(feature = "process_probe")]
            if super::probe::fail(super::probe::PUBLISH) {
                return Err(Errno::ENOMEM);
            }
            // For private CoW this write must not leak into the child's snapshot.
            if let Some(va) = set_parent_tid {
                if !crate::mm::prepare_tid_word(&parent_mm, va) {
                    return Err(Errno::EFAULT);
                }
            }
            let mut parent = self.inner_exclusive_access();
            if !parent.accepts_new_tasks() {
                return Err(Errno::EAGAIN);
            }
            if let Some(va) = set_parent_tid {
                if !crate::mm::store_tid_word(&mut parent_mm.lock().memory_set, va, child.getpid() as i32) {
                    return Err(Errno::EFAULT);
                }
            }
            if !share_mm {
                child_mm.publish_fork();
            }
            parent.children.push(ChildRef::new(Arc::clone(&child), &caller));
            Ok(())
        })();
        commit?;
        insert_into_pid2process(child.getpid(), Arc::clone(&child));
        if parent_cpu_limit != [usize::MAX; 2] {
            crate::syscall::signal::arm_cpu_limit(&child, parent_cpu_limit[0], parent_cpu_limit[1]);
        }
        // Publish to the scheduler only after family and PID registry are linked.
        #[cfg(feature = "process_probe")]
        super::probe::record("spawn", child.getpid(), 0, 0);
        add_task(task);
        #[cfg(feature = "elf_startup_stats")]
        crate::fork_stats::prepared(child.getpid());
        Ok(child.getpid())
    }

    pub fn getpid(&self) -> usize {
        self.pid.0
    }
}
