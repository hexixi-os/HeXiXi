use hx_abi::Errno;
use hx_abi::SysResult;
use crate::{
    arch::TrapFrameOps,
    mm::kernel_token,
    task::{add_task, current_task, ForkOptions, TaskControlBlock},
    trap::{trap_handler, TrapContext},
};
use alloc::sync::Arc;

pub fn sys_thread_create(entry: usize, arg: usize) -> SysResult {
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let (ustack_base, cpu_affinity) = {
        let inner = task.inner_exclusive_access();
        (inner.res.as_ref().unwrap().ustack_base, inner.cpu_affinity)
    };
    let new_task = match TaskControlBlock::try_thread(
        Arc::clone(&process), Some(ustack_base), cpu_affinity, None, task.inherit_files(true)?,
        task.inherit_fs_context(true),
    ) {
        Some(task) => Arc::new(task),
        None => return Err(Errno::ENOMEM),
    };
    let kernel_token = kernel_token();
    let new_task_tid = {
        let new_task_inner = new_task.inner_exclusive_access();
        let new_task_res = new_task_inner.res.as_ref().unwrap();
        let new_task_tid = new_task_res.tid;
        let new_task_trap_cx = new_task_inner.get_trap_cx();
        *new_task_trap_cx = TrapContext::new_user(
            entry,
            new_task_res.ustack_top(),
            kernel_token,
            new_task.kstack.get_top(),
            trap_handler as *const () as usize,
        );
        new_task_trap_cx.set_arg(0, arg);
        new_task_tid
    };
    {
        let mut process_inner = process.inner_exclusive_access();
        if !process_inner.accepts_new_tasks() {
            return Err(Errno::EAGAIN);
        }
        let tasks = &mut process_inner.tasks;
        while tasks.len() < new_task_tid + 1 {
            tasks.push(None);
        }
        tasks[new_task_tid] = Some(Arc::clone(&new_task));
    }
    // Publish to the ready queue only after TrapContext and PCB registration are complete.
    add_task(new_task);
    Ok(new_task_tid as usize)
}
pub fn sys_gettid() -> SysResult {
    Ok(current_task()
        .unwrap()
        .inner_exclusive_access()
        .res
        .as_ref()
        .unwrap()
        .tid as usize)
}

/// thread does not exist, return -1
/// thread has not exited yet, return -2
/// otherwise, return thread's exit code
pub fn sys_waittid(tid: usize) -> i32 {
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let caller_tid = task.inner_exclusive_access().res.as_ref().unwrap().tid;
    // Slot zero belongs to the thread group, not the teaching join API.
    if tid == 0 || caller_tid == tid {
        return -1;
    }
    let mut process_inner = process.inner_exclusive_access();
    let exited = match process_inner.tasks.get(tid).and_then(Option::as_ref) {
        Some(waited) => {
            let thread = waited.inner_exclusive_access();
            if thread.on_cpu { return -2; }
            thread.exit_code
        },
        None => return -1,
    };
    let code = match exited {
        Some(code) => code,
        None => return -2,
    };
    let reaped = process_inner.tasks[tid].take();
    drop(process_inner);
    drop(reaped);
    code
}

const CLONE_VM: usize = 0x100;
const CLONE_FS: usize = 0x200;
const CLONE_SIGHAND: usize = 0x800;
const CLONE_SETTLS: usize = 0x80000;
const CLONE_PARENT_SETTID: usize = 0x100000;
const CLONE_CHILD_CLEARTID: usize = 0x200000;
const CLONE_DETACHED: usize = 0x400000;
const CLONE_CHILD_SETTID: usize = 0x1000000;
const CLONE_THREAD: usize = 0x10000;
const CLONE_VFORK: usize = 0x4000;
const CLONE_NEWUSER: usize = 0x10000000;
const CLONE_PIDFD: usize = 0x1000;
const CLONE_NEWPID: usize = 0x20000000;
const CLONE_NEWNS: usize = 0x20000;
const CLONE_PARENT: usize = 0x8000;
const CLONE_SYSVSEM: usize = 0x40000;
const CLONE_NEWIPC: usize = 0x0800_0000;
const CLONE_CLEAR_SIGHAND: usize = 1 << 32;

/// ABI-neutral request. Legacy clone encodes the exit signal in its low
/// flag byte; clone3 has a separate field and encodes a base and size for SP.
struct SpawnSpec {
    flags: usize,
    stack: usize,
    parent_tid: usize,
    child_tid: usize,
    tls: usize,
    exit_signal: usize,
    requested_tid: Option<usize>,
}

fn validate_spawn_flags(flags: usize, exit_signal: usize) -> SysResult<()> {
    if exit_signal > 64
        || flags & CLONE_THREAD != 0 && flags & (CLONE_NEWUSER | CLONE_NEWPID) != 0
        || flags & CLONE_FS != 0 && flags & (CLONE_NEWNS | CLONE_NEWUSER) != 0
        || flags & CLONE_NEWIPC != 0 && flags & CLONE_SYSVSEM != 0
        || flags & CLONE_NEWPID != 0 && flags & CLONE_PARENT != 0
        || flags & CLONE_PIDFD != 0 && flags & CLONE_DETACHED != 0
        || flags & CLONE_THREAD != 0 && (exit_signal != 0 || flags & CLONE_SIGHAND == 0)
        || flags & CLONE_SIGHAND != 0 && flags & (CLONE_VM | CLONE_CLEAR_SIGHAND) != CLONE_VM
    {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CloneArgs {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
    set_tid: u64,
    set_tid_size: u64,
    cgroup: u64,
}

unsafe impl super::user_abi::AbiValue for CloneArgs {}

pub fn sys_clone3(ptr: *const u8, size: usize) -> SysResult {
    const CLONE_INTO_CGROUP: usize = 1 << 33;
    const CLONE_NEWTIME: usize = 0x80;
    if size < 64 {
        return Err(Errno::EINVAL);
    }
    if size > crate::config::PAGE_SIZE {
        return Err(Errno::E2BIG);
    }
    let token = crate::task::current_user_token();
    let args: CloneArgs = super::user_abi::read_sized_abi(token, ptr, size)?;
    let flags = args.flags as usize;
    if flags & !(0xffff_ff00 | CLONE_NEWTIME | CLONE_CLEAR_SIGHAND | CLONE_INTO_CGROUP) != 0
        || flags & CLONE_DETACHED != 0
        || flags & CLONE_PARENT != 0 && args.exit_signal != 0
        || args.set_tid_size > 1
        || (args.set_tid == 0) != (args.set_tid_size == 0)
        || flags & CLONE_INTO_CGROUP != 0 && (size < 88 || args.cgroup > i32::MAX as u64)
    {
        return Err(Errno::EINVAL);
    }
    let exit_signal = args.exit_signal as usize;
    validate_spawn_flags(flags, exit_signal)?;
    let stack = match (args.stack, args.stack_size) {
        (0, 0) => 0,
        (0, _) | (_, 0) => return Err(Errno::EINVAL),
        (base, len) => base.checked_add(len)
            .filter(|&end| end <= crate::mm::USER_END as u64)
            .ok_or(Errno::EINVAL)? as usize,
    };
    let requested_tid = if args.set_tid_size != 0 {
        let tid = crate::mm::try_read_user(token, args.set_tid as *const i32).ok_or(Errno::EFAULT)?;
        if !(1..32768).contains(&tid) {
            return Err(Errno::EINVAL);
        }
        let cred = crate::task::current_credentials();
        // CAP_SYS_ADMIN or CAP_CHECKPOINT_RESTORE in the initial namespace.
        if cred.caps[0][0] & (1 << 21) == 0 && cred.caps[1][0] & (1 << 8) == 0 {
            return Err(Errno::EPERM);
        }
        Some(tid as usize)
    } else {
        None
    };
    if flags & CLONE_PIDFD != 0 {
        if flags & CLONE_PARENT_SETTID != 0 && args.pidfd == args.parent_tid {
            return Err(Errno::EINVAL);
        }
        crate::mm::prepare_user_write(token, args.pidfd as *mut i32).ok_or(Errno::EFAULT)?;
        return Err(Errno::EOPNOTSUPP);
    }
    spawn_task(SpawnSpec {
        flags,
        stack,
        parent_tid: args.parent_tid as usize,
        child_tid: args.child_tid as usize,
        tls: args.tls as usize,
        exit_signal,
        requested_tid,
    })
}

/// clone(220) receives a stack pointer and a signal in the low byte of flags.
/// The architecture-specific argument order has already been decoded.
pub fn sys_clone(flags: usize, stack: usize, parent_tid: usize, tls: usize, child_tid: usize) -> SysResult {
    const CSIGNAL: usize = 0xff;
    let exit_signal = flags & CSIGNAL;
    let flags = flags & !CSIGNAL;
    // The legacy ABI multiplexes pidfd and parent_tid in the same argument.
    if flags & !(0xffff_ff00 | CLONE_CLEAR_SIGHAND) != 0
        || flags & CLONE_PIDFD != 0 && flags & CLONE_PARENT_SETTID != 0
    {
        return Err(Errno::EINVAL);
    }
    validate_spawn_flags(flags, exit_signal)?;
    spawn_task(SpawnSpec {
        flags, stack, parent_tid, child_tid, tls, exit_signal, requested_tid: None,
    })
}

fn spawn_task(spec: SpawnSpec) -> SysResult {
    let SpawnSpec { flags, stack, parent_tid, child_tid, tls, exit_signal, requested_tid } = spec;
    const CLONE_FILES: usize = 0x400;
    const GROUP: usize = CLONE_VM | CLONE_SIGHAND | CLONE_THREAD;
    const THREAD_FLAGS: usize = GROUP
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SYSVSEM
        | CLONE_SETTLS
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_CLEARTID
        | CLONE_DETACHED
        | CLONE_CHILD_SETTID;
    const FORK_ALLOWED: usize = CLONE_VM
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SIGHAND
        | CLONE_CLEAR_SIGHAND
        | CLONE_SETTLS
        | CLONE_VFORK
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_SETTID
        | CLONE_CHILD_CLEARTID;
    // Both decoders have already rejected unknown bits and conflicts.
    let thread = flags & CLONE_THREAD != 0;
    let allowed = if thread { THREAD_FLAGS } else { FORK_ALLOWED };
    if flags & !allowed != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let vfork = flags & CLONE_VFORK != 0;
    let share_mm = flags & CLONE_VM != 0;
    if stack >= crate::mm::USER_END || share_mm && stack == 0 && !vfork {
        return Err(Errno::EINVAL);
    }
    // Validate before allocating an identity. The child still rechecks the
    // mapping on return to userspace and writes in its own (possibly CoW) Mm.
    if flags & CLONE_CHILD_SETTID != 0
        && !crate::mm::prepare_tid_word(&current_task().unwrap().mm(), child_tid)
    {
        return Err(Errno::EFAULT);
    }
    if !thread {
        let pid = requested_tid.map(crate::task::pid_alloc_exact).transpose()?;
        let (vfork_completion, vfork_wait) = if vfork {
            let (completion, wait) = crate::task::VforkCompletion::register();
            (Some(completion), Some(wait))
        } else {
            (None, None)
        };
        let child_pid = crate::task::current_process().fork(ForkOptions {
            stack,
            tls: (flags & CLONE_SETTLS != 0).then_some(tls),
            exit_signal,
            clear_sighand: flags & CLONE_CLEAR_SIGHAND != 0,
            share_sighand: flags & CLONE_SIGHAND != 0,
            share_files: flags & CLONE_FILES != 0,
            share_fs: flags & CLONE_FS != 0,
            share_mm,
            vfork_completion,
            set_parent_tid: (flags & CLONE_PARENT_SETTID != 0).then_some(parent_tid),
            set_child_tid: (flags & CLONE_CHILD_SETTID != 0).then_some(child_tid),
            clear_child_tid: (flags & CLONE_CHILD_CLEARTID != 0).then_some(child_tid),
            pid,
        })?;
        if let Some(wait) = vfork_wait {
            if wait.wait().is_err() {
                // Cancellation means this thread is already committed to exit.
                // Unwind to the trap boundary, where group exit and exec sibling
                // retirement are handled separately. Never return EINTR to user.
                return Err(Errno::EINTR);
            }
        }
        return Ok(child_pid);
    }
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let mm = task.mm();
    let parent_tid = (flags & CLONE_PARENT_SETTID != 0).then_some(parent_tid);
    if parent_tid.map_or(false, |va| !crate::mm::prepare_tid_word(&mm, va)) {
        return Err(Errno::EFAULT);
    }
    // 复制父线程的用户上下文
    let (parent_cx, signal_mask, cpu_affinity, sched) = {
        let parent_inner = task.inner_exclusive_access();
        (*parent_inner.get_trap_cx(), parent_inner.signal_mask, parent_inner.cpu_affinity, parent_inner.sched.for_fork())
    };
    let tid = requested_tid.map(crate::task::pid_alloc_exact).transpose()?;
    let files = task.inherit_files(flags & CLONE_FILES != 0)?;
    let fs = task.inherit_fs_context(flags & CLONE_FS != 0);
    let new_task = match TaskControlBlock::try_thread(Arc::clone(&process), None, cpu_affinity, tid, files, fs) {
        Some(task) => Arc::new(task),
        None => return Err(Errno::ENOMEM),
    };
    let linux_tid = new_task.linux_tid();
    let mut new_task_inner = new_task.inner_exclusive_access();
    new_task_inner.signal_mask = signal_mask;
    new_task_inner.sched = sched;
    new_task_inner.set_child_tid = (flags & CLONE_CHILD_SETTID != 0).then_some(child_tid);
    let new_task_res = new_task_inner.res.as_ref().unwrap();
    let new_tid = new_task_res.tid;
    // CLONE_CHILD_CLEARTID：线程退出时由内核清零该地址（musl 的 pthread_join 依赖它）
    if flags & CLONE_CHILD_CLEARTID != 0 {
        new_task_inner.clear_child_tid = child_tid;
    }
    let new_cx = new_task_inner.get_trap_cx();
    *new_cx = parent_cx;
    // 关键：内核栈必须是新线程自己的，否则切换过去会踩父线程的栈
    new_cx.set_kernel_sp(new_task.kstack.get_top());
    // 子线程从 ecall 之后继续，返回 0；栈/线程指针由调用者给出
    // libc may have placed a start record at this exact stack address.
    new_cx.set_sp(stack);
    if flags & CLONE_SETTLS != 0 {
        new_cx.set_tls(tls);
    }
    new_cx.set_return_value(0);
    drop(new_task_inner);
    {
        let mut process_inner = process.inner_exclusive_access();
        if !process_inner.accepts_new_tasks() {
            return Err(Errno::EAGAIN);
        }
        if let Some(va) = parent_tid {
            if !crate::mm::store_tid_word(&mut mm.lock().memory_set, va, linux_tid as i32) {
                return Err(Errno::EFAULT);
            }
        }
        process_inner.legacy_thread_exit = false;
        let tasks = &mut process_inner.tasks;
        while tasks.len() < new_tid + 1 {
            tasks.push(None);
        }
        tasks[new_tid] = Some(Arc::clone(&new_task));
    }
    add_task(new_task);
    Ok(linux_tid as usize)
}
