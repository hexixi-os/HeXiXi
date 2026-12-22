use hx_abi::Errno;
use hx_abi::SysResult;
use crate::{
    arch::TrapFrameOps,
    mm::kernel_token,
    task::{add_task, current_task, TaskControlBlock},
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
    // a thread cannot wait for itself
    if caller_tid == tid {
        return -1;
    }
    let mut process_inner = process.inner_exclusive_access();
    let exited = match process_inner.tasks.get(tid).and_then(Option::as_ref) {
        Some(waited) => waited.inner_exclusive_access().exit_code,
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
const CLONE_CLEAR_SIGHAND: usize = 1 << 32;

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
    const CLONE_PARENT: usize = 0x8000;
    const CLONE_NEWTIME: usize = 0x80;
    const CLONE_PIDFD: usize = 0x1000;
    const CLONE_NEWNS: usize = 0x20000;
    const CLONE_NEWUSER: usize = 0x10000000;
    const CLONE_NEWPID: usize = 0x20000000;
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
        || (flags & CLONE_SIGHAND != 0 && flags & (CLONE_VM | CLONE_CLEAR_SIGHAND) != CLONE_VM)
        || flags & CLONE_THREAD != 0 && flags & (CLONE_NEWUSER | CLONE_NEWPID) != 0
        || flags & CLONE_FS != 0 && flags & (CLONE_NEWNS | CLONE_NEWUSER) != 0
        || flags & 0x0800_0000usize != 0 && flags & 0x40000usize != 0
        || flags & CLONE_NEWPID != 0 && flags & CLONE_PARENT != 0
        || flags & CLONE_PIDFD != 0 && flags & CLONE_THREAD != 0
        || flags & CLONE_PIDFD != 0 && flags & CLONE_DETACHED != 0
        || flags & (CLONE_THREAD | CLONE_PARENT) != 0 && args.exit_signal != 0
        || args.exit_signal > 64
        || args.set_tid_size > 1
        || (args.set_tid == 0) != (args.set_tid_size == 0)
        || flags & CLONE_INTO_CGROUP != 0 && (size < 88 || args.cgroup > i32::MAX as u64)
    {
        return Err(Errno::EINVAL);
    }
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
        let process = crate::task::current_process();
        let cred = process.inner_exclusive_access();
        // CAP_SYS_ADMIN or CAP_CHECKPOINT_RESTORE in the initial namespace.
        if cred.leader_cred.caps[0][0] & (1 << 21) == 0 && cred.leader_cred.caps[1][0] & (1 << 8) == 0 {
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
    if flags & (CLONE_INTO_CGROUP | CLONE_NEWTIME | CLONE_NEWNS | CLONE_NEWUSER | CLONE_NEWPID) != 0
    {
        return Err(Errno::EOPNOTSUPP);
    }
    clone_task(flags, stack, args.parent_tid as usize, args.tls as usize,
               args.child_tid as usize, args.exit_signal as usize, requested_tid)
}

/// clone(220) 的线程语义：CLONE_VM|CLONE_THREAD 时创建同进程内的新线程。
/// musl 的 __clone 在子线程里需要：sp = stack 参数、tp = tls 参数、a0 = 0。
pub fn sys_clone_thread(flags: usize, stack: usize, ptid: usize, tls: usize, ctid: usize) -> SysResult {
    let exit_signal = flags & 0xff;
    let flags = flags & !0xff;
    const CLEAR_SIGHAND: usize = 1 << 32;
    // Legacy clone: reject unknown high/low bits and ABI-multiplexing conflicts
    // before looking at any resource. Known but unsupported sharing bits are
    // classified as EOPNOTSUPP in clone_task below (matching Linux).
    if flags & !(0xffff_ff00usize | CLEAR_SIGHAND) != 0
        || flags & 0x1000usize != 0 && flags & CLONE_PARENT_SETTID != 0
        || exit_signal > 64
        || flags & CLONE_THREAD != 0 && flags & (0x10000000usize | 0x20000000usize) != 0
        || flags & CLONE_FS != 0 && flags & (0x20000usize | 0x10000000usize) != 0
        || flags & 0x0800_0000usize != 0 && flags & 0x40000usize != 0
        || flags & 0x2000_0000usize != 0 && flags & 0x8000usize != 0
        || flags & 0x1000usize != 0 && flags & 0x40_0000usize != 0
        || flags & CLONE_THREAD != 0 && (exit_signal != 0 || flags & CLONE_SIGHAND == 0)
        || flags & CLONE_SIGHAND != 0 && flags & (CLONE_VM | CLEAR_SIGHAND) != CLONE_VM
    {
        return Err(Errno::EINVAL);
    }
    // clone's low byte is the requested exit notification for every path.
    // fork()/vfork() glue passes SIGCHLD explicitly; never overwrite a
    // caller-requested signal 0/10/64 with the historic default.
    clone_task(flags, stack, ptid, tls, ctid, exit_signal, None)
}

fn clone_task(
    flags: usize,
    stack: usize,
    ptid: usize,
    tls: usize,
    ctid: usize,
    exit_signal: usize,
    requested_tid: Option<usize>,
) -> SysResult {
    #[cfg(feature = "process_probe")]
    if crate::task::probe::fail(crate::task::probe::CONTEXT) {
        return Err(Errno::ENOMEM);
    }
    #[cfg(feature = "process_probe")]
    if flags & CLONE_THREAD == 0 && crate::task::probe::fail(crate::task::probe::PUBLISH) {
        return Err(Errno::ENOMEM);
    }
    const CLONE_FILES: usize = 0x400;
    const CLONE_SYSVSEM: usize = 0x40000;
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
    if (flags & CLONE_SIGHAND != 0 && flags & (CLONE_VM | CLONE_CLEAR_SIGHAND) != CLONE_VM)
        || (flags & CLONE_THREAD != 0 && flags & CLONE_SIGHAND == 0)
    {
        return Err(Errno::EINVAL);
    }
    if stack >= crate::mm::USER_END || flags & CLONE_VM != 0 && stack == 0 && flags & CLONE_VFORK == 0 {
        return Err(Errno::EINVAL);
    }
    if flags & 0x100_0000 != 0 {
        let token = current_task().unwrap().get_user_token();
        if crate::mm::prepare_user_write(token, ctid as *mut i32).is_none() {
            return Err(Errno::EFAULT);
        }
    }
    if flags & CLONE_THREAD == 0 {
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
        if flags & !FORK_ALLOWED != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let parent_tid = if flags & CLONE_PARENT_SETTID != 0 {
            // Validate before allocating/publishing.  The validated direct
            // write handle must not be reused after fork: the parent page is
            // then CoW-write-protected and sharing the old frame with the
            // child would leak the TID copyout into the child.  Re-resolve
            // the write after fork through the CoW fault path below.
            let token = current_task().unwrap().get_user_token();
            if crate::mm::prepare_user_write(token, ptid as *mut i32).is_none() {
                return Err(Errno::EFAULT);
            }
            Some(ptid as *mut i32)
        } else {
            None
        };
        let token = current_task().unwrap().get_user_token();
        let pid = requested_tid.map(crate::task::pid_alloc_exact).transpose()?;
        let (vfork_completion, vfork_wait) = if flags & CLONE_VFORK != 0 {
            let (completion, wait) = crate::task::VforkCompletion::register();
            (Some(completion), Some(wait))
        } else { (None, None) };
        let child_pid = crate::task::current_process().fork(
            stack,
            (flags & CLONE_SETTLS != 0).then_some(tls),
            exit_signal,
            flags & CLONE_CLEAR_SIGHAND != 0,
            flags & CLONE_SIGHAND != 0,
            flags & CLONE_FILES != 0,
            flags & CLONE_FS != 0,
            flags & CLONE_VM != 0,
            vfork_completion,
            (flags & CLONE_CHILD_SETTID != 0).then_some(ctid),
            (flags & CLONE_CHILD_CLEARTID != 0).then_some(ctid),
            pid,
        )?;
        if child_pid > 0 {
            if let Some(va) = parent_tid {
                // This runs after the CoW snapshot is installed. Fault the
                // parent page writable again so the child keeps its sentinel.
                if let Some(word) = crate::mm::prepare_user_write(token, va) {
                    word.write(child_pid as i32);
                }
            }
        }
        if let Some(wait) = vfork_wait {
            if wait.wait().is_err() {
                crate::task::exit_current_by_signal(9);
                return Err(Errno::EINTR);
            }
        }
        return Ok(child_pid);
    }
    if flags & !THREAD_FLAGS != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    if flags & GROUP != GROUP || stack == 0 || stack >= crate::mm::USER_END {
        return Err(Errno::EINVAL);
    }
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let token = task.get_user_token();
    let parent_tid = if flags & CLONE_PARENT_SETTID != 0 {
        match crate::mm::prepare_user_write(token, ptid as *mut i32) {
            Some(word) => Some(word),
            None => return Err(Errno::EFAULT),
        }
    } else {
        None
    };
    // 复制父线程的用户上下文
    let (parent_cx, signal_mask, cpu_affinity, sched, parent_group) = {
        let parent_inner = task.inner_exclusive_access();
        (*parent_inner.get_trap_cx(), parent_inner.signal_mask, parent_inner.cpu_affinity,
         parent_inner.sched.for_fork(), parent_inner.sched_group)
    };
    let tid = requested_tid.map(crate::task::pid_alloc_exact).transpose()?;
    let files = task.inherit_files(flags & CLONE_FILES != 0)?;
    let fs = task.inherit_fs_context(flags & CLONE_FS != 0);
    let new_task = match TaskControlBlock::try_thread(Arc::clone(&process), None, cpu_affinity, tid, files, fs) {
        Some(task) => Arc::new(task),
        None => return Err(Errno::ENOMEM),
    };
    let sched = crate::task::admit_inherited_deadline(&new_task, sched);
    let linux_tid = new_task.linux_tid();
    if let Some(word) = parent_tid {
        word.write(linux_tid as i32);
    }
    let mut new_task_inner = new_task.inner_exclusive_access();
    new_task_inner.signal_mask = signal_mask;
    new_task_inner.sched = sched;
    crate::task::apply_sched_change(&mut new_task_inner, &sched);
    new_task_inner.set_child_tid = (flags & CLONE_CHILD_SETTID != 0).then_some(ctid);
    let new_task_res = new_task_inner.res.as_ref().unwrap();
    let new_tid = new_task_res.tid;
    // CLONE_CHILD_CLEARTID：线程退出时由内核清零该地址（musl 的 pthread_join 依赖它）
    if flags & CLONE_CHILD_CLEARTID != 0 {
        new_task_inner.clear_child_tid = ctid;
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
    let _ = crate::task::group_join(&new_task, parent_group);
    {
        let mut process_inner = process.inner_exclusive_access();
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
