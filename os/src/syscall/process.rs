use hx_abi::SysResult;
use super::user_abi::{abi_bytes, read_abi, write_abi};
use hx_abi::{AtFlags, Errno, Rusage, SysInfo, Timespec, Timeval, UtsName, AT_FDCWD, MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MAP_LOCKED, MAP_NONBLOCK, MAP_POPULATE, MAP_PRIVATE, MAP_SHARED, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::config::{PAGE_SIZE, USER_STACK_SIZE};
use crate::mm::{LockMode, MapPermission, VirtPageNum, VmaBacking, USER_END};
use core::ops::Range;
use crate::fs::{open_dentry_executable, Executable};
use crate::mm::{
    read_user, translated_byte_buffer, translated_c_bytes, translated_path, try_read_user,
    try_write_user, write_user, UserBuffer,
};
use crate::task::cpu_usage::{scale_ticks, CpuUsage};
use crate::task::family::{
    wait_for_child, wake_parent, ChildEventKind, ChildSelector, WALL, WCLONE, WCONTINUED,
    WEXITED, WNOHANG, WNOTHREAD, WNOWAIT, WSTOPPED,
};
use crate::task::{current_credentials, update_credentials, 
    current_files,
    current_process, current_task, current_user_token, exit_current_and_run_next, pid2process,
    migrate_current_if_disallowed, process_ids, set_task_affinity,
    task_affinity, tid2task, ProcessControlBlock, TaskControlBlock,
};
use alloc::sync::Arc;
use alloc::vec::Vec;

pub fn sys_exit(exit_code: i32) -> ! {
    exit_current_and_run_next(exit_code);
    panic!("Unreachable in sys_exit!");
}

fn group_privileged() -> bool {
    let process = current_process();
    let c = current_credentials();
    c.euid == 0 || c.caps[0][0] & (1 << 23) != 0
}

fn group_target(tid: usize) -> SysResult<Arc<TaskControlBlock>> {
    if tid == 0 {
        Ok(current_task().unwrap())
    } else {
        tid2task(tid).ok_or(Errno::ESRCH)
    }
}

/// Custom scheduler-group control (see `os/src/task/groups.rs`).
pub fn sys_sched_group(op: usize, a: usize, b: usize) -> SysResult {
    match op {
        0 => {
            if !group_privileged() { return Err(Errno::EPERM); }
            Ok(crate::task::group_create(a as u32)? as usize)
        }
        1 => {
            if !group_privileged() { return Err(Errno::EPERM); }
            let task = group_target(a)?;
            crate::task::group_join(&task, b as u64)?;
            Ok(0)
        }
        2 => {
            if !group_privileged() { return Err(Errno::EPERM); }
            crate::task::group_set_weight(a as u64, b as u32)?;
            Ok(0)
        }
        3 => {
            if !group_privileged() { return Err(Errno::EPERM); }
            crate::task::group_destroy(a as u64)?;
            Ok(0)
        }
        4 => {
            let task = group_target(a)?;
            Ok(crate::task::group_of(&task) as usize)
        }
        5 => {
            if !group_privileged() { return Err(Errno::EPERM); }
            let task = group_target(a)?;
            crate::task::group_join(&task, 0)?;
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

pub fn sys_yield() -> SysResult {
    crate::task::yield_current();
    Ok(0)
}

pub fn sys_getpid() -> SysResult {
    Ok(current_task().unwrap().process.upgrade().unwrap().getpid() as usize)
}

fn open_executable_path(path: &str) -> SysResult<(Executable, alloc::string::String)> {
    let dentry = crate::fs::resolve_path(path)?;
    open_dentry_executable(&dentry).map(|source| {
        (source, alloc::string::String::from(dentry.full_path().trim_start_matches('/')))
    })
}

fn open_busybox() -> SysResult<(Executable, alloc::string::String)> {
    // 评测脚本可能已进入 basic 等子目录，继续查找根目录和官方盘的 musl 目录。
    open_executable_path("busybox")
        .or_else(|_| open_executable_path("/busybox"))
        .or_else(|_| open_executable_path("/musl/busybox"))
}

pub fn sys_exec(path: *const u8, args: *const usize, envp: *const usize) -> SysResult {
    let token = current_user_token();
    let raw_path = match translated_path(token, path) {
        Ok(path) => path,
        Err(errno) => return Err(errno),
    };
    let args = match exec_arguments(token, args) {
        Ok(args) => args,
        Err(errno) => return Err(errno),
    };
    let envs = match exec_arguments(token, envp) {
        Ok(envs) => envs,
        Err(errno) => return Err(errno),
    };
    let (source, path) = match open_executable_path(&raw_path).or_else(|errno| {
        if errno == Errno::ENOENT
            && crate::config::legacy_oscomp_image()
            && (raw_path.rsplit('/').next() == Some("busybox") || raw_path == "/bin/sh")
        {
            open_busybox()
        } else {
            Err(errno)
        }
    }) {
        Ok(source) => source,
        Err(errno) => return Err(errno),
    };
    let mut prefix = [0; 256];
    let prefix_len = source.read_at(0, &mut prefix);
    let prefix = &prefix[..prefix_len];
    let (source, args, path) = if prefix.starts_with(b"#!") {
        match script_interpreter(prefix, prefix_len < source.len(), &raw_path, args) {
            Ok(interpreter) => interpreter,
            Err(errno) => return Err(errno),
        }
    } else {
        (source, args, path)
    };
    match current_process().exec(source, &path, &raw_path, args, envs) {
        Ok(()) => Ok(0),
        Err(errno) => Err(errno),
    }
}

fn exec_arguments(token: usize, args: *const usize) -> SysResult<Vec<Vec<u8>>> {
    const WORD: usize = core::mem::size_of::<usize>();
    let mut result = Vec::new();
    if args.is_null() {
        return Ok(result);
    }
    let mut address = args as usize;
    let mut remaining = USER_STACK_SIZE;
    loop {
        let buffers = translated_byte_buffer(token, address as *const u8, WORD, MapPermission::R)
            .ok_or(Errno::EFAULT)?;
        let mut bytes = [0; WORD];
        for (byte, user) in bytes.iter_mut().zip(UserBuffer::new(buffers)) {
            *byte = user.read();
        }
        let pointer = usize::from_ne_bytes(bytes);
        if pointer == 0 {
            return Ok(result);
        }
        let arg = translated_c_bytes(token, pointer as *const u8)
            .map_err(|errno| if errno == Errno::ENAMETOOLONG { Errno::E2BIG } else { errno })?;
        remaining = remaining.checked_sub(arg.len() + 1 + WORD).ok_or(Errno::E2BIG)?;
        result.push(arg);
        address = address.checked_add(WORD).ok_or(Errno::EFAULT)?;
    }
}

fn script_interpreter(
    prefix: &[u8],
    more_data: bool,
    path: &str,
    args: Vec<Vec<u8>>,
) -> SysResult<(Executable, Vec<Vec<u8>>, alloc::string::String)> {
    let newline = prefix.iter().position(|&byte| byte == b'\n');
    let end = newline.unwrap_or(prefix.len());
    let line = core::str::from_utf8(&prefix[2..end]).map_err(|_| Errno::ENOEXEC)?.trim_start();
    let mut tokens = line.split_whitespace();
    let interpreter = tokens.next().ok_or(Errno::ENOEXEC)?;
    if more_data && newline.is_none() && interpreter.len() == line.len() {
        return Err(Errno::ENOEXEC); // The window ended inside the interpreter name.
    }
    let argument = tokens.next();
    let (program, argument, (source, interpreter_path)) = match open_executable_path(interpreter) {
        Ok(resolved) => (interpreter, argument, resolved),
        Err(Errno::ENOENT) if crate::config::legacy_oscomp_image() => {
            ("busybox", argument.or(Some("sh")), open_busybox()?)
        }
        Err(errno) => return Err(errno),
    };
    let mut new_args = Vec::with_capacity(args.len() + 3);
    new_args.push(program.as_bytes().to_vec());
    if let Some(argument) = argument {
        new_args.push(argument.as_bytes().to_vec());
    }
    new_args.push(path.as_bytes().to_vec());
    new_args.extend(args.into_iter().skip(1));
    Ok((source, new_args, interpreter_path))
}

pub fn sys_execveat(
    dirfd: isize,
    path: *const u8,
    args: *const usize,
    envp: *const usize,
    flags: usize,
) -> SysResult {
    let allowed = AtFlags::SYMLINK_NOFOLLOW | AtFlags::EMPTY_PATH;
    let Some(flags) = AtFlags::from_user_bits(flags, allowed) else {
        return Err(Errno::EINVAL);
    };
    let token = current_user_token();
    let raw_path = match translated_path(token, path) {
        Ok(p) => p,
        Err(e) => return Err(e),
    };
    let args = match exec_arguments(token, args) {
        Ok(a) => a,
        Err(e) => return Err(e),
    };
    let envs = match exec_arguments(token, envp) {
        Ok(e) => e,
        Err(e) => return Err(e),
    };
    let follow = !flags.contains(AtFlags::SYMLINK_NOFOLLOW);
    let (source, resolved, exec_name, fd_script) = if raw_path.is_empty() && flags.contains(AtFlags::EMPTY_PATH) {
        if dirfd == AT_FDCWD {
            return Err(Errno::EACCES);
        }
        let (file, close_on_exec, root) = {
            let files = crate::task::current_files();
            let file = files.lookup(dirfd as usize).ok_or(Errno::EBADF)?;
            let close_on_exec = files
                .fd_flags(dirfd as usize, None, false)
                .map_or(false, |flags| flags != 0);
            let root = crate::task::current_fs_context().root();
            (file, close_on_exec, root)
        };
        let inode = file.inode().ok_or(Errno::EACCES)?;
        let meta = inode.metadata()?;
        if !follow && meta.kind == hx_vfs_core::FileType::Symlink {
            return Err(Errno::ELOOP);
        }
        super::fs::check_dentry_access(meta, 1)?;
        let exec_name = alloc::format!("/dev/fd/{}", dirfd);
        let dentry = file.dentry();
        let resolved = dentry.as_ref().map_or_else(|| exec_name.clone(), |entry| entry.full_path());
        (crate::fs::open_inode_executable(inode)?, resolved, exec_name, Some((dentry, close_on_exec, root)))
    } else {
        let dentry = super::fs::resolve_at_with(dirfd, &raw_path, follow)?;
        if !follow && crate::fs::metadata(&dentry)?.kind == hx_vfs_core::FileType::Symlink {
            return Err(Errno::ELOOP);
        }
        let resolved = alloc::string::String::from(dentry.full_path().trim_start_matches('/'));
        (open_dentry_executable(&dentry)?, resolved, raw_path, None)
    };
    let mut prefix = [0; 256];
    let prefix_len = source.read_at(0, &mut prefix);
    let prefix = &prefix[..prefix_len];
    let (source, args, final_path) = if prefix.starts_with(b"#!") {
        let script_path = match fd_script {
            Some((_, true, _)) => return Err(Errno::ENOENT),
            Some((dentry, false, root)) => {
                dentry.and_then(|entry| entry.path_from(&root)).ok_or(Errno::ENOENT)?
            }
            None => exec_name.clone(),
        };
        match script_interpreter(prefix, prefix_len < source.len(), &script_path, args) {
            Ok(interp) => interp,
            Err(e) => return Err(e),
        }
    } else {
        (source, args, resolved)
    };
    match current_process().exec(source, final_path.trim_start_matches('/'), &exec_name, args, envs) {
        Ok(()) => Ok(0),
        Err(e) => Err(e),
    }
}

const RUSAGE_SIZE: usize = core::mem::size_of::<Rusage>();

fn cpu_rusage(usage: CpuUsage) -> Rusage {
    let hz = crate::arch::timer_frequency() as u64;
    let timeval = |ticks| Timeval::from_micros(scale_ticks(ticks, hz, 1_000_000));
    Rusage {
        ru_utime: timeval(usage.user),
        ru_stime: timeval(usage.system),
        // RSS, fault/I/O, IPC, signal and context-switch counters are untracked.
        ..Rusage::default()
    }
}

pub fn sys_waitid(idtype: usize, id: usize, infop: usize, options: usize, rusage: usize) -> SysResult {
    const EVENT_FLAGS: usize = WEXITED | WSTOPPED | WCONTINUED;
    const SIGINFO_SIZE: usize = 128;
    if options & EVENT_FLAGS == 0
        || options & !(EVENT_FLAGS | WNOHANG | WNOWAIT | WNOTHREAD | WALL | WCLONE) != 0
    {
        return Err(Errno::EINVAL);
    }
    let selector = match idtype {
        0 => ChildSelector::Any, // P_ALL
        1 if id as isize > 0 => ChildSelector::Pid(id), // P_PID
        2 if id == 0 => ChildSelector::CurrentGroup, // P_PGID
        2 if id as isize > 0 => ChildSelector::Group(id),
        _ => return Err(Errno::EINVAL),
    };
    wait_for_child(
        selector,
        options,
        |_| {
            if infop == 0 && rusage == 0 {
                return Ok(());
            }
            let process = current_process();
            crate::mm::prepare_copyout(&process, &[
                (infop, if infop != 0 { SIGINFO_SIZE } else { 0 }),
                (rusage, if rusage != 0 { RUSAGE_SIZE } else { 0 }),
            ])
        },
        |event| {
            if infop == 0 && rusage == 0 {
                return Ok(());
            }
            let mut si = [0u8; SIGINFO_SIZE];
            if let Some(event) = event {
                let ws = event.status;
                let (code, status): (i32, i32) = match event.kind {
                    ChildEventKind::Exit if ws & 0x7f == 0 => (1, (ws >> 8) & 0xff), // CLD_EXITED
                    ChildEventKind::Exit => (2, ws & 0x7f), // CLD_KILLED
                    ChildEventKind::Stop => (5, (ws >> 8) & 0xff), // CLD_STOPPED
                    ChildEventKind::Continue => (6, 18), // CLD_CONTINUED, SIGCONT
                };
                si[0..4].copy_from_slice(&17i32.to_ne_bytes()); // SIGCHLD
                si[8..12].copy_from_slice(&code.to_ne_bytes());
                si[16..20].copy_from_slice(&(event.pid as i32).to_ne_bytes());
                si[20..24].copy_from_slice(&event.uid.to_ne_bytes());
                si[24..28].copy_from_slice(&status.to_ne_bytes());
            }
            let usage = if rusage != 0 {
                event.map_or_else(Rusage::default, |event| cpu_rusage(event.usage))
            } else {
                Rusage::default()
            };
            let process = current_process();
            crate::mm::copyout_resident(&process, &[
                (infop, if infop != 0 { &si[..] } else { &[] }),
                (rusage, if rusage != 0 { abi_bytes(&usage) } else { &[] }),
            ])
        },
    )
    .map(|_| 0)
}

pub fn sys_waitpid(pid: isize, exit_code_ptr: *mut i32, options: usize, rusage: usize) -> SysResult {
    if options & !(WNOHANG | WSTOPPED | WCONTINUED | WNOTHREAD | WALL | WCLONE) != 0 {
        return Err(Errno::EINVAL);
    }
    let selector = match pid as i32 {
        i32::MIN => return Err(Errno::ESRCH),
        -1 => ChildSelector::Any,
        0 => ChildSelector::CurrentGroup,
        p if p < -1 => ChildSelector::Group(p.unsigned_abs() as usize),
        p => ChildSelector::Pid(p as usize),
    };
    let addr = exit_code_ptr as usize;
    wait_for_child(
        selector,
        options | WEXITED,
        |has_event| {
            if !has_event || (addr == 0 && rusage == 0) {
                return Ok(());
            }
            if addr % core::mem::align_of::<i32>() != 0 {
                return Err(Errno::EFAULT);
            }
            let process = current_process();
            crate::mm::prepare_copyout(&process, &[
                (addr, if addr != 0 { core::mem::size_of::<i32>() } else { 0 }),
                (rusage, if rusage != 0 { RUSAGE_SIZE } else { 0 }),
            ])
        },
        |event| {
            let Some(event) = event else { return Ok(()); };
            if addr == 0 && rusage == 0 {
                return Ok(());
            }
            let status = event.status.to_ne_bytes();
            let usage = if rusage != 0 { cpu_rusage(event.usage) } else { Rusage::default() };
            let process = current_process();
            crate::mm::copyout_resident(&process, &[
                (addr, if addr != 0 { &status[..] } else { &[] }),
                (rusage, if rusage != 0 { abi_bytes(&usage) } else { &[] }),
            ])
        },
    )
    .map(|event| event.map_or(0, |event| event.pid))
}

pub fn sys_getppid() -> SysResult {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    match &inner.parent {
        Some(p) => Ok(p.upgrade().map_or(0, |p| p.getpid())),
        None => Ok(0),
    }
}

fn process_by_pid_or_self(pid: i32) -> Option<Arc<ProcessControlBlock>> {
    if pid == 0 { Some(current_process()) } else { pid2process(pid as usize) }
}

pub fn sys_getpgid(pid: i32) -> SysResult {
    process_by_pid_or_self(pid).map(|p| p.inner_exclusive_access().pgid.0).ok_or(Errno::ESRCH)
}

pub fn sys_getsid(pid: i32) -> SysResult {
    process_by_pid_or_self(pid).map(|p| p.inner_exclusive_access().sid.0).ok_or(Errno::ESRCH)
}

pub fn sys_setpgid(pid: i32, pgid: i32) -> SysResult {
    if pgid < 0 {
        return Err(Errno::EINVAL);
    }
    let caller = current_process();
    let target = match process_by_pid_or_self(pid) {
        Some(process) => process,
        None => return Err(Errno::ESRCH),
    };
    let sid = caller.inner_exclusive_access().sid.0;
    {
        let inner = target.inner_exclusive_access();
        if !Arc::ptr_eq(&target, &caller) {
            let parent = inner.parent.as_ref().and_then(|p| p.upgrade());
            if !parent.map_or(false, |p| Arc::ptr_eq(&caller, &p)) {
                return Err(Errno::ESRCH); // Only a direct child can be moved.
            }
            if inner.sid.0 != sid {
                return Err(Errno::EPERM); // EPERM
            }
            if inner.execed {
                return Err(Errno::EACCES); // EACCES
            }
        }
        if target.getpid() == inner.sid.0 {
            return Err(Errno::EPERM);
        }
    }
    let group = if pgid == 0 || pgid as usize == target.getpid() {
        target.pid.clone()
    } else {
        match ProcessControlBlock::group_in_session(pgid as usize, sid) {
            Ok(group) => group,
            Err(_) => return Err(Errno::EPERM),
        }
    };
    let (parent, waiters) = {
        let mut inner = target.inner_exclusive_access();
        if inner.pgid.0 == group.0 {
            return Ok(0);
        }
        inner.pgid = group;
        (inner.parent.as_ref().and_then(|parent| parent.upgrade()), inner.child_waiters.clone())
    };
    waiters.wake_all(crate::sync::PollEvents::all());
    wake_parent(parent);
    Ok(0)
}

pub fn sys_setsid() -> SysResult {
    let caller = current_process();
    if caller.getpid() == crate::task::IDLE_PID {
        return Err(Errno::EPERM);
    }
    let (sid, is_leader) = {
        let inner = caller.inner_exclusive_access();
        (inner.sid.0, inner.pgid.0 == caller.getpid() || inner.sid.0 == caller.getpid())
    };
    if is_leader || ProcessControlBlock::group_in_session(caller.getpid(), sid).is_ok() {
        return Err(Errno::EPERM); // EPERM, including when other members still occupy that group.
    }
    let mut inner = caller.inner_exclusive_access();
    inner.sid = caller.pid.clone();
    inner.pgid = caller.pid.clone();
    let parent = inner.parent.as_ref().and_then(|parent| parent.upgrade());
    let waiters = inner.child_waiters.clone();
    drop(inner);
    waiters.wake_all(crate::sync::PollEvents::all());
    wake_parent(parent);
    Ok(caller.getpid() as usize)
}

pub fn sys_umask(mask: u32) -> SysResult {
    Ok(crate::task::current_fs_context().set_umask(mask) as usize)
}

struct UtsNames {
    nodename: [u8; 65],
    nodename_len: usize,
    domainname: [u8; 65],
    domainname_len: usize,
}

lazy_static::lazy_static! {
    static ref UTS_NAMES: crate::sync::IrqSpinLock<UtsNames> = {
        let mut nodename = [0u8; 65];
        nodename[..5].copy_from_slice(b"rcore");
        let mut domainname = [0u8; 65];
        domainname[..11].copy_from_slice(b"localdomain");
        crate::sync::IrqSpinLock::new(UtsNames {
                nodename,
                nodename_len: 5,
                domainname,
                domainname_len: 11,
            })
    };
}

/// uname(160)：填 6 个 65 字节字段，非法指针返回 EFAULT
pub fn sys_uname(buf: *mut u8) -> SysResult {
    let mut name = UtsName::default();
    {
        let uts = UTS_NAMES.lock();
        for (out, field) in [
            (&mut name.sysname, b"Linux".as_slice()),
            (&mut name.nodename, &uts.nodename[..uts.nodename_len]),
            (&mut name.release, b"6.0.0-rcore".as_slice()),
            (&mut name.version, b"#1 rCore-Tutorial".as_slice()),
            (&mut name.machine, crate::arch::NAME.as_bytes()),
            (&mut name.domainname, &uts.domainname[..uts.domainname_len]),
        ] {
            let len = field.len().min(out.len() - 1);
            out[..len].copy_from_slice(&field[..len]);
        }
    }
    write_abi(current_user_token(), buf, &name).map(|()| 0)
}

pub fn sys_sethostname(name: *const u8, len: usize) -> SysResult {
    let proc = current_process();
    let inner = proc.inner_exclusive_access();
    if current_credentials().euid != 0 && (current_credentials().caps[0][0] & (1 << 21)) == 0 {
        return Err(Errno::EPERM); // EPERM (CAP_SYS_ADMIN)
    }
    drop(inner);
    if (len as isize) < 0 || len > 64 {
        return Err(Errno::EINVAL); // EINVAL
    }
    let mut tmp = [0u8; 65];
    if len > 0 {
        if name.is_null() {
            return Err(Errno::EFAULT);
        }
        let Some(bufs) = translated_byte_buffer(current_user_token(), name, len, MapPermission::R) else {
            return Err(Errno::EFAULT);
        };
        for (d, s) in tmp[..len].iter_mut().zip(UserBuffer::new(bufs)) {
            *d = s.read();
        }
    }
    let mut uts = UTS_NAMES.lock();
    uts.nodename = tmp;
    uts.nodename_len = len;
    Ok(0)
}

pub fn sys_setdomainname(name: *const u8, len: usize) -> SysResult {
    let proc = current_process();
    let inner = proc.inner_exclusive_access();
    if current_credentials().euid != 0 && (current_credentials().caps[0][0] & (1 << 21)) == 0 {
        return Err(Errno::EPERM); // EPERM (CAP_SYS_ADMIN)
    }
    drop(inner);
    if (len as isize) < 0 || len > 64 {
        return Err(Errno::EINVAL); // EINVAL
    }
    let mut tmp = [0u8; 65];
    if len > 0 {
        if name.is_null() {
            return Err(Errno::EFAULT);
        }
        let Some(bufs) = translated_byte_buffer(current_user_token(), name, len, MapPermission::R) else {
            return Err(Errno::EFAULT);
        };
        for (d, s) in tmp[..len].iter_mut().zip(UserBuffer::new(bufs)) {
            *d = s.read();
        }
    }
    let mut uts = UTS_NAMES.lock();
    uts.domainname = tmp;
    uts.domainname_len = len;
    Ok(0)
}

/// times(153)：返回 100Hz 的时钟滴答数；buf == NULL 合法，非法非空指针返回 EFAULT
pub fn sys_times(buf: *mut u8) -> SysResult {
    if !buf.is_null() {
        let (own, children) = {
            let process = current_process();
            let inner = process.inner_exclusive_access();
            (inner.self_cpu_usage(), inner.waited_children_cpu)
        };
        let hz = crate::arch::timer_frequency() as u64;
        let mut bytes = [0u8; 32];
        for (word, ticks) in bytes.chunks_exact_mut(8).zip([own.user, own.system, children.user, children.system]) {
            let value = scale_ticks(ticks, hz, 100).min(i64::MAX as u64) as i64;
            word.copy_from_slice(&value.to_ne_bytes());
        }
        super::user_abi::write_user_bytes(current_user_token(), buf, &bytes)?;
    }
    Ok((crate::timer::get_time_ms() / 10).max(1) as usize)
}

pub fn sys_sysinfo(buf: *mut u8) -> SysResult {
    let info = SysInfo {
        uptime: (crate::timer::get_time_ms() / 1000) as i64,
        totalram: crate::mm::ram_end().saturating_sub(crate::arch::RAM_BASE) as u64,
        freeram: (crate::mm::free_frame_count() * PAGE_SIZE) as u64,
        procs: process_ids().len().min(u16::MAX as usize) as u16,
        mem_unit: 1,
        ..SysInfo::default()
    };
    write_abi(current_user_token(), buf, &info).map(|()| 0)
}

pub fn sys_kill(pid: usize, signal: u32) -> SysResult {
    if signal > 64 {
        return Err(Errno::EINVAL);
    }
    let selector = pid as i32;
    let caller = current_process();
    let sender = caller.getpid();
    let caller_cred = current_credentials();
    let (caller_uid, caller_euid, caller_sid) = {
        (caller_cred.uid, caller_cred.euid, caller.inner_exclusive_access().sid.0)
    };
    let can_signal = |target: &Arc<ProcessControlBlock>| -> bool {
        if caller_euid == 0 || target.getpid() == sender {
            return true;
        }
        let inner = target.inner_exclusive_access();
        if signal == 18 && inner.sid.0 == caller_sid {
            return true;
        }
        let target_cred = inner.leader_cred.clone();
        caller_uid == target_cred.uid
            || caller_uid == target_cred.suid
            || caller_euid == target_cred.uid
            || caller_euid == target_cred.suid
    };
    let send = |target: &Arc<ProcessControlBlock>| {
        if signal != 0 && !target.inner_exclusive_access().is_zombie {
            super::signal::send_process_signal(target, signal as usize, sender, caller_uid);
        }
    };
    if selector > 0 {
        let target = pid2process(selector as usize).ok_or(Errno::ESRCH)?;
        if !can_signal(&target) {
            return Err(Errno::EPERM);
        }
        send(&target);
        return Ok(0);
    }
    let group = if selector == 0 {
        caller.inner_exclusive_access().pgid.0
    } else {
        selector.unsigned_abs() as usize
    };
    let mut found = false;
    let mut permitted = false;
    for target in process_ids().into_iter().filter_map(pid2process) {
        if selector == -1 {
            if target.getpid() == crate::task::IDLE_PID || target.getpid() == sender {
                continue;
            }
        } else if target.inner_exclusive_access().pgid.0 != group {
            continue;
        }
        found = true;
        if can_signal(&target) {
            permitted = true;
            send(&target);
        }
    }
    if !found { Err(Errno::ESRCH) } else if !permitted { Err(Errno::EPERM) } else { Ok(0) }
}

pub fn sys_exit_group(exit_code: i32) -> ! {
    crate::task::exit_current_group(exit_code);
    unreachable!("exited thread resumed")
}

pub fn sys_set_tid_address(tidptr: usize) -> SysResult {
    let task = current_task().unwrap();
    task.inner_exclusive_access().clear_child_tid = tidptr;
    Ok(task.linux_tid() as usize)
}

/// gettimeofday(169)：填 struct timeval { long sec; long usec; }，返回 0
pub fn sys_gettimeofday(tv: *mut u8, tz: *mut u8) -> SysResult {
    let token = current_user_token();
    if !tv.is_null() {
        let tv_value = Timeval::from_micros(crate::timer::get_realtime_ns() / 1_000);
        if let Err(err) = write_abi(token, tv, &tv_value) {
            return Err(err);
        }
    }
    if !tz.is_null() {
        let Some(buffers) = translated_byte_buffer(token, tz, 8, MapPermission::W) else {
            return Err(Errno::EFAULT);
        };
        UserBuffer::new(buffers).fill_zero();
    }
    Ok(0)
}

/// brk(214): grow or shrink the anonymous heap without overlapping another mapping.
pub fn sys_brk(addr: usize) -> SysResult {
    let process = current_process();
    let (mut memory, limit) = process.memory_for_mapping();
    let old = memory.brk;
    if addr == 0 || addr < memory.brk_base || addr >= USER_END {
        return Ok(old as usize);
    }
    let old_end = VirtPageNum((old + PAGE_SIZE - 1) / PAGE_SIZE);
    let new_end = VirtPageNum((addr + PAGE_SIZE - 1) / PAGE_SIZE);
    if new_end > old_end {
        let range = old_end..new_end;
        if !memory.space.vacant(&range) {
            return Ok(old as usize);
        }
        let perms = MapPermission::U | MapPermission::R | MapPermission::W;
        let backing = VmaBacking::Anonymous;
        let Ok((mut guard, pages)) = process.prepare_mapping(memory, limit, &range, perms, &backing) else {
            return Ok(process.memory_exclusive_access().brk);
        };
        let lock = guard.space.future_lock;
        if guard.brk != old || guard.space.map_new(range, perms, backing, pages, false, lock).is_err() {
            return Ok(guard.brk);
        }
        memory = guard;
    } else if new_end < old_end && memory.space.munmap(new_end..old_end).is_err() {
        return Ok(old as usize);
    }
    memory.brk = addr;
    Ok(addr as usize)
}

fn page_range(addr: usize, size: usize) -> Option<Range<VirtPageNum>> {
    let end = addr.checked_add(size)?;
    if addr % PAGE_SIZE != 0 || end > USER_END {
        return None;
    }
    Some(VirtPageNum(addr / PAGE_SIZE)..VirtPageNum(end / PAGE_SIZE))
}

fn round_mapping_size(len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    len.checked_add(PAGE_SIZE - 1).map(|n| n & !(PAGE_SIZE - 1))
}

pub fn sys_mmap(
    addr: usize,
    len: usize,
    prot: usize,
    flags: usize,
    fd: usize,
    offset: usize,
) -> SysResult {
    let size = match round_mapping_size(len) {
        Some(size) if size <= USER_END => size,
        _ => return Err(Errno::EINVAL),
    };
    let permissions = match prot_to_perm(prot) {
        Some(permissions) => permissions,
        None => return Err(Errno::EINVAL),
    };
    let shared = match flags & 0xf {
        MAP_SHARED => true,
        MAP_PRIVATE => false,
        _ => return Err(Errno::EINVAL),
    };
    if offset % PAGE_SIZE != 0
        || offset.checked_add(size).map_or(true, |end| end > isize::MAX as usize)
    {
        return Err(Errno::EINVAL);
    }

    let process = current_process();
    let locked = flags & MAP_LOCKED != 0;
    let (backing, memory, limit) = if flags & MAP_ANONYMOUS != 0 {
        let (memory, limit) = if locked {
            let inner = process.inner_exclusive_access();
            (process.memory_exclusive_access(), inner.memlock_limit())
        } else {
            process.memory_for_mapping()
        };
        (VmaBacking::anonymous(shared), memory, limit)
    } else {
        let file = current_files().lookup(fd).ok_or(Errno::EBADF)?;
        if !file.readable() {
            return Err(Errno::EACCES);
        }
        let backing = if crate::fs::is_zero_device(file.as_ref()) {
            VmaBacking::anonymous(shared)
        } else {
            if crate::fs::mapping_size(file.as_ref()).is_none() {
                return Err(Errno::ENODEV);
            }
            VmaBacking::file(file.clone(), offset, shared)
        };
        if !backing.allows(permissions) {
            return Err(Errno::EACCES);
        }
        if !current_files().contains_description(fd, &file) {
            return Err(Errno::EBADF);
        }
        let inner = process.inner_exclusive_access();
        (backing, process.memory_exclusive_access(), inner.memlock_limit())
    };
    let mut advance_top = false;
    let replace = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) == MAP_FIXED;
    let range = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
        let range = match page_range(addr, size) {
            Some(range) if addr >= PAGE_SIZE => range,
            _ => return Err(Errno::EINVAL),
        };
        if !replace && !memory.space.vacant(&range) {
            return Err(Errno::EEXIST);
        }
        range
    } else {
        const MMAP_BASE: usize = 0x1000_0000;
        let hint = addr & !(PAGE_SIZE - 1);
        if let Some(range) = page_range(hint, size)
            .filter(|range| hint >= PAGE_SIZE && memory.space.vacant(range))
        {
            range
        } else {
            let pages = size / PAGE_SIZE;
            let start = VirtPageNum(memory.mmap_top.max(MMAP_BASE) / PAGE_SIZE);
            match memory
                .space
                .find_vacant(start, pages)
                .or_else(|| memory.space.find_vacant(VirtPageNum(MMAP_BASE / PAGE_SIZE), pages))
            {
                Some(range) => {
                    advance_top = true;
                    range
                }
                None => return Err(Errno::ENOMEM),
            }
        }
    };
    let start = range.start.0 * PAGE_SIZE;
    let mut lock = memory.space.future_lock;
    let (mut memory, pages) = if locked {
        if limit == Some(0) {
            return Err(Errno::EPERM);
        }
        memory.space.check_locked_mapping(&range, limit)?;
        if lock == LockMode::Unlocked {
            lock = LockMode::Eager;
        }
        (memory, Vec::new())
    } else {
        process.prepare_mapping(memory, limit, &range, permissions, &backing)?
    };
    let populate = flags & (MAP_POPULATE | MAP_NONBLOCK) == MAP_POPULATE;
    let prefault_after_map = match lock {
        LockMode::Unlocked => populate,
        LockMode::Eager => locked, // FUTURE alone already populated in prepare_mapping.
        LockMode::OnFault => false,
    };
    let prefault = (prefault_after_map && permissions.intersects(MapPermission::R | MapPermission::X))
        .then(|| backing.clone());
    memory.space.map_new(range.clone(), permissions, backing, pages, replace, lock)?;
    if replace {
        memory.forget_shm_range(&range, process.getpid());
    }
    if advance_top {
        memory.mmap_top = range.end.0 * PAGE_SIZE;
    }
    // Once mapped, MAP_POPULATE and MAP_LOCKED prefault only on a best-effort basis.
    if let Some(backing) = prefault {
        let version = memory.space.mapping_version();
        drop(memory);
        let access = if populate && !shared && permissions.contains(MapPermission::W) {
            MapPermission::W
        } else if permissions.contains(MapPermission::R) {
            MapPermission::R
        } else {
            MapPermission::X
        };
        let _ = crate::mm::populate_ranges(&process, version, [(range, backing, access)]);
    }
    Ok(start as usize)
}

pub fn sys_munmap(addr: usize, len: usize) -> SysResult {
    const MMAP_BASE: usize = 0x1000_0000;
    let range = match round_mapping_size(len).and_then(|size| page_range(addr, size)) {
        Some(range) => range,
        None => return Err(Errno::EINVAL),
    };
    let process = current_process();
    let mut memory = process.memory_exclusive_access();
    match memory.unmap(range.clone(), process.getpid()) {
        Ok(()) => {
            if memory.mmap_top == range.end.0 * PAGE_SIZE {
                memory.mmap_top = (range.start.0 * PAGE_SIZE).max(MMAP_BASE);
            }
            Ok(0)
        }
        Err(errno) => Err(errno),
    }
}

pub fn sys_mremap(
    old_addr: usize,
    old_size: usize,
    new_size: usize,
    flags: usize,
    new_addr: usize,
) -> SysResult {
    const MREMAP_MAYMOVE: usize = 1;
    const MREMAP_FIXED: usize = 2;
    const MMAP_BASE: usize = 0x1000_0000;

    if flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0
        || (flags & MREMAP_FIXED != 0 && flags & MREMAP_MAYMOVE == 0)
        || old_addr % PAGE_SIZE != 0
        || old_addr == 0
    {
        return Err(Errno::EINVAL);
    }
    let Some(aligned_new) = round_mapping_size(new_size) else {
        return Err(Errno::EINVAL);
    };
    if aligned_new > USER_END {
        return Err(Errno::ENOMEM);
    }
    let aligned_old = if old_size == 0 {
        0
    } else {
        match round_mapping_size(old_size) {
            Some(size) => size,
            None => return Err(Errno::EINVAL),
        }
    };
    let Some(old_end) = old_addr.checked_add(aligned_old) else {
        return Err(Errno::EINVAL);
    };
    if old_end > USER_END {
        return Err(Errno::EINVAL);
    }
    let old_range = VirtPageNum(old_addr / PAGE_SIZE)..VirtPageNum(old_end / PAGE_SIZE);
    let new_pages = aligned_new / PAGE_SIZE;

    let fixed_dest = if flags & MREMAP_FIXED != 0 {
        let Some(new_end) = new_addr.checked_add(aligned_new) else {
            return Err(Errno::EINVAL);
        };
        if new_addr % PAGE_SIZE != 0
            || new_addr < PAGE_SIZE
            || new_end > USER_END
            || (old_addr < new_end && new_addr < old_end.max(old_addr + PAGE_SIZE))
        {
            return Err(Errno::EINVAL);
        }
        Some(VirtPageNum(new_addr / PAGE_SIZE))
    } else {
        None
    };

    let process = current_process();
    let inner = process.inner_exclusive_access();
    let mut limit = inner.memlock_limit();
    let mut memory = process.memory_exclusive_access();
    drop(inner);
    let source = old_range.start..old_range.end.max(VirtPageNum(old_range.start.0 + 1));
    if memory.shm_attachments.iter().any(|attachment| attachment.overlaps(&source)) {
        return Err(Errno::EINVAL); // SysV attachments retain their shmat address for shmdt.
    }
    let may_move = flags & MREMAP_MAYMOVE != 0;
    let old_pages = aligned_old / PAGE_SIZE;
    let mut pages = Vec::new();
    if new_pages > old_pages {
        if let Some(backing) = memory.space.remap_population(&old_range, new_pages, fixed_dest, may_move, limit)? {
            let version = memory.space.mapping_version();
            drop(memory);
            pages = backing.populate(new_pages - old_pages)?;
            let inner = process.inner_exclusive_access();
            limit = inner.memlock_limit();
            memory = process.memory_exclusive_access();
            if memory.space.mapping_version() != version {
                return Err(Errno::EAGAIN);
            }
        }
    }
    let mmap_base = VirtPageNum(MMAP_BASE / PAGE_SIZE);
    match memory.space.mremap(
        old_range,
        new_pages,
        fixed_dest,
        may_move,
        mmap_base,
        limit,
        pages,
    ) {
        Ok(start) => {
            if let Some(dest) = fixed_dest {
                memory.forget_shm_range(&(dest..VirtPageNum(dest.0 + new_pages)), process.getpid());
            }
            let end_va = (start.0 + new_pages) * PAGE_SIZE;
            if end_va > memory.mmap_top {
                memory.mmap_top = end_va;
            }
            Ok((start.0 * PAGE_SIZE) as usize)
        }
        Err(errno) => Err(errno),
    }
}

pub fn sys_msync(addr: usize, len: usize, flags: usize) -> SysResult {
    const MS_ASYNC: usize = 1;
    const MS_INVALIDATE: usize = 2;
    const MS_SYNC: usize = 4;
    if flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & (MS_ASYNC | MS_SYNC) == (MS_ASYNC | MS_SYNC)
    {
        return Err(Errno::EINVAL);
    }
    let size = if len == 0 { Some(0) } else { round_mapping_size(len) };
    let range = match size.and_then(|size| page_range(addr, size)) {
        Some(range) => range,
        None => return Err(Errno::EINVAL),
    };
    let files = {
        let process = current_process();
        let memory = process.memory_exclusive_access();
        memory.space.check_user_range(&range, MapPermission::empty())?;
        if flags & MS_SYNC != 0 && range.start < range.end {
            memory.space.mapped_file_ranges(&range)
        } else {
            Vec::new()
        }
    };
    for (file, offset, len) in files {
        if let Some(inode) = file.inode() {
            inode.sync_range(offset, len)?;
        }
    }
    Ok(0)
}

pub fn sys_sched_get_priority_max(policy: i32) -> SysResult {
    match policy {
        1 | 2 => Ok(99),
        0 | 3 | 5 | 6 => Ok(0),
        _ => Err(Errno::EINVAL),
    }
}

pub fn sys_sched_get_priority_min(policy: i32) -> SysResult {
    match policy {
        1 | 2 => Ok(1),
        0 | 3 | 5 | 6 => Ok(0),
        _ => Err(Errno::EINVAL),
    }
}

const SCHED_RESET_ON_FORK: u64 = 1;
const SCHED_DEADLINE_FLAGS: u64 = 2 | 4;
const SCHED_KEEP_POLICY: u64 = 8;
const SCHED_KEEP_PARAMS: u64 = 16;
const SCHED_UTIL_FLAGS: u64 = 0x20 | 0x40;
const SCHED_LATENCY_NICE_FLAG: u64 = 0x80;
const SCHED_ATTR_V0: usize = 48;
const SCHED_ATTR_VER1: usize = 56;
const SCHED_ATTR_VER2: usize = 60;
const MIN_NICE: i32 = -20;
const MAX_NICE: i32 = 19;
const MIN_LATENCY_NICE: i32 = -20;
const MAX_LATENCY_NICE: i32 = 19;
const FAIR_SLICE_MIN_NS: u64 = 100_000;
const FAIR_SLICE_MAX_NS: u64 = 100_000_000;
const SCHED_ATTR_SIZE: usize = core::mem::size_of::<crate::task::SchedAttr>();

unsafe impl super::user_abi::AbiValue for crate::task::SchedAttr {}

fn sched_task(pid: i32) -> SysResult<Arc<TaskControlBlock>> {
    let task = affinity_target(pid)?;
    if task.inner_exclusive_access().exit_code.is_some() {
        return Err(Errno::ESRCH);
    }
    Ok(task)
}

fn set_sched(
    target: &Arc<TaskControlBlock>,
    attr: crate::task::SchedAttr,
    keep_policy: bool,
) -> SysResult {
    let caller = current_process();
    let (euid, privileged) = {
        let creds = current_credentials();
        (creds.euid, creds.caps[0][0] & (1 << 23) != 0)
    };
    let process = target.process.upgrade().ok_or(Errno::ESRCH)?;
    let creds = ();
    let mut thread = target.inner_exclusive_access();
    if thread.exit_code.is_some() {
        return Err(Errno::ESRCH);
    }
    let old = thread.sched;
    let mut next = attr;
    if keep_policy {
        next = crate::task::SchedAttr { priority: attr.priority, ..old };
    } else {
        if attr.flags & SCHED_KEEP_POLICY != 0 {
            next.policy = old.policy;
        }
        if attr.flags & SCHED_KEEP_PARAMS != 0 {
            next = crate::task::SchedAttr { policy: next.policy, flags: attr.flags, ..old };
        }
    }

    let fair_policy = |policy: u32| matches!(policy, 0 | 3 | 5);
    let maximum = sys_sched_get_priority_max(next.policy as i32)? as u32;
    let minimum = sys_sched_get_priority_min(next.policy as i32)? as u32;
    if !(minimum..=maximum).contains(&next.priority) || next.flags & !0xff != 0 {
        return Err(Errno::EINVAL);
    }
    if next.flags & SCHED_UTIL_FLAGS != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    if next.flags & SCHED_LATENCY_NICE_FLAG != 0 {
        if !(MIN_LATENCY_NICE..=MAX_LATENCY_NICE).contains(&next.latency_nice) {
            return Err(Errno::EINVAL);
        }
    }
    if !fair_policy(next.policy) {
        // Latency hints and fair custom slices are only meaningful for the
        // fair class. RT/DEADLINE are latency-sensitive by policy.
        next.latency_nice = old.latency_nice;
        if next.policy == 6 {
            if next.period == 0 {
                next.period = next.deadline;
            }
            if next.runtime < 1024 || next.runtime > next.deadline || next.deadline > next.period
                || next.period > i64::MAX as u64
            {
                return Err(Errno::EINVAL);
            }
            next.nice = old.nice;
        } else {
            next.runtime = 0;
            next.deadline = 0;
            next.period = 0;
            next.nice = old.nice;
        }
    } else {
        next.flags &= !SCHED_DEADLINE_FLAGS;
        next.deadline = 0;
        next.period = 0;
        next.nice = next.nice.clamp(MIN_NICE, MAX_NICE);
        if next.flags & SCHED_LATENCY_NICE_FLAG == 0 {
            next.latency_nice = old.latency_nice;
        }
        if next.runtime != 0 {
            next.runtime = next.runtime.clamp(FAIR_SLICE_MIN_NS, FAIR_SLICE_MAX_NS);
        }
    }
    if !privileged && (euid != process.inner_exclusive_access().leader_cred.uid && euid != process.inner_exclusive_access().leader_cred.euid
        || next.policy == 6 || maximum != 0 && (next.policy != old.policy || next.priority > old.priority)
        || next.nice < old.nice || old.flags & SCHED_RESET_ON_FORK & !next.flags != 0)
    {
        return Err(Errno::EPERM);
    }
    next.flags &= SCHED_RESET_ON_FORK | SCHED_DEADLINE_FLAGS;
    crate::task::update_deadline_admission(target, &next)?;
    crate::task::apply_sched_change(&mut thread, &next);
    thread.sched = next;
    drop(thread);
    crate::task::reschedule_task(target);
    Ok(0)
}

pub fn sys_sched_setattr(pid: i32, ptr: *mut u8, flags: u32) -> SysResult {
    if pid < 0 || ptr.is_null() || flags != 0 {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let size = try_read_user(token, ptr.cast::<u32>()).ok_or(Errno::EFAULT)? as usize;
    let size = if size == 0 { SCHED_ATTR_V0 } else { size };
    let result = if (SCHED_ATTR_V0..=PAGE_SIZE).contains(&size) {
        super::user_abi::read_sized_abi::<crate::task::SchedAttr>(token, ptr, size)
    } else {
        Err(Errno::E2BIG)
    };
    let attr = match result {
        Err(Errno::E2BIG) => {
            try_write_user(token, ptr.cast::<u32>(), SCHED_ATTR_SIZE as u32).ok_or(Errno::EFAULT)?;
            return Err(Errno::E2BIG);
        }
        other => other?,
    };
    if attr.policy > i32::MAX as u32
        || attr.flags & SCHED_UTIL_FLAGS != 0 && size < SCHED_ATTR_VER1
        || attr.flags & SCHED_LATENCY_NICE_FLAG != 0 && size < SCHED_ATTR_VER2
    {
        return Err(Errno::EINVAL);
    }
    set_sched(&sched_task(pid)?, attr, false)
}

pub fn sys_sched_getattr(pid: i32, ptr: *mut u8, size: u32, flags: u32) -> SysResult {
    let size = size as usize;
    if pid < 0 || ptr.is_null() || flags != 0 || !(SCHED_ATTR_V0..=PAGE_SIZE).contains(&size) {
        return Err(Errno::EINVAL);
    }
    let target = sched_task(pid)?;
    let mut attr = target.inner_exclusive_access().sched;
    if (ptr as usize).checked_add(size).map_or(true, |end| end > USER_END) {
        return Err(Errno::EFAULT);
    }
    let copied = size.min(SCHED_ATTR_SIZE);
    attr.size = copied as u32;
    attr.util_min = 0;
    attr.util_max = 1024;
    super::user_abi::write_user_bytes(current_user_token(), ptr, &super::user_abi::abi_bytes(&attr)[..copied])?;
    Ok(0)
}

pub fn sys_sched_getscheduler(pid: i32) -> SysResult {
    let target = sched_task(pid)?;
    let attr = target.inner_exclusive_access().sched;
    Ok(attr.policy as usize | if attr.flags & SCHED_RESET_ON_FORK != 0 { 0x4000_0000 } else { 0 })
}

pub fn sys_sched_setscheduler(pid: i32, policy: i32, param: *const u8) -> SysResult {
    let base = policy & !0x4000_0000;
    if pid < 0 || param.is_null() || !matches!(base, 0 | 1 | 2 | 3 | 5) {
        return Err(Errno::EINVAL);
    }
    let priority = try_read_user(current_user_token(), param.cast::<u32>()).ok_or(Errno::EFAULT)?;
    let target = sched_task(pid)?;
    let nice = target.inner_exclusive_access().sched.nice;
    set_sched(&target, crate::task::SchedAttr {
        policy: base as u32,
        flags: if policy & 0x4000_0000 != 0 { SCHED_RESET_ON_FORK } else { 0 },
        nice,
        priority,
        ..Default::default()
    }, false)
}

pub fn sys_sched_setparam(pid: i32, param: *const u8) -> SysResult {
    if pid < 0 || param.is_null() {
        return Err(Errno::EINVAL);
    }
    let priority = try_read_user(current_user_token(), param.cast::<u32>()).ok_or(Errno::EFAULT)?;
    let target = sched_task(pid)?;
    set_sched(&target, crate::task::SchedAttr { priority, ..Default::default() }, true)
}

pub fn sys_sched_getparam(pid: i32, param: *mut u8) -> SysResult {
    if pid < 0 || param.is_null() {
        return Err(Errno::EINVAL);
    }
    let priority = sched_task(pid)?.inner_exclusive_access().sched.priority;
    try_write_user(current_user_token(), param.cast::<u32>(), priority).ok_or(Errno::EFAULT)?;
    Ok(0)
}

pub fn sys_sched_rr_get_interval(pid: i32, tp: *mut u8) -> SysResult {
    if pid < 0 {
        return Err(Errno::EINVAL);
    }
    let target = sched_task(pid)?;
    // Linux reports zero for policies without a round-robin quantum, the RR
    // quantum for SCHED_RR (we use 100 ms), and the requested runtime for
    // SCHED_DEADLINE.
    let nanos = {
        let sched = target.inner_exclusive_access().sched;
        match sched.policy {
            2 => 100_000_000u64,
            6 => sched.runtime,
            _ => 0,
        }
    };
    if !tp.is_null() {
        if let Err(err) =
            write_abi(current_user_token(), tp, &Timespec::from_nanos(nanos))
        {
            return Err(err);
        }
    }
    Ok(0)
}

fn affinity_target(tid: i32) -> SysResult<Arc<TaskControlBlock>> {
    if tid < 0 {
        return Err(Errno::EINVAL);
    }
    if tid == 0 {
        return Ok(current_task().unwrap());
    }
    tid2task(tid as usize).ok_or(Errno::ESRCH)
}

pub fn sys_sched_setaffinity(tid: i32, size: usize, mask: *const u8) -> SysResult {
    if size == 0 {
        return Err(Errno::EINVAL);
    }
    let task = affinity_target(tid)?;
    let caller = current_process();
    let target = task.process.upgrade().ok_or(Errno::ESRCH)?;
    if !Arc::ptr_eq(&caller, &target) {
        let (euid, privileged) = {
            let inner = current_credentials();
            (inner.euid, inner.euid == 0 || inner.caps[0][0] & (1 << 23) != 0)
        };
        let tcred = target.inner_exclusive_access().leader_cred.clone();
        if !privileged && euid != tcred.euid && euid != tcred.uid {
            return Err(Errno::EPERM);
        }
    }

    let mut raw = [0; core::mem::size_of::<usize>()];
    let check_len = size.min(raw.len());
    if mask.is_null() {
        return Err(Errno::EFAULT);
    }
    let buffers = translated_byte_buffer(current_user_token(), mask, check_len, MapPermission::R)
        .ok_or(Errno::EFAULT)?;
    for (output, input) in raw.iter_mut().zip(UserBuffer::new(buffers)) {
        *output = input.read();
    }
    let effective = usize::from_le_bytes(raw) & crate::arch::online_hart_mask();
    if effective == 0 {
        return Err(Errno::EINVAL);
    }

    set_task_affinity(&task, effective)?;
    let is_current = Arc::ptr_eq(&task, &current_task().unwrap());
    drop((task, caller, target));
    if is_current {
        migrate_current_if_disallowed();
    }
    Ok(0)
}

pub fn sys_sched_getaffinity(tid: i32, size: usize, mask: *mut u8) -> SysResult {
    let word = core::mem::size_of::<usize>();
    if size < word || size % word != 0 {
        return Err(Errno::EINVAL);
    }
    let cpuset = task_affinity(affinity_target(tid)?.as_ref())?.to_le_bytes();
    if mask.is_null() {
        return Err(Errno::EFAULT);
    }
    let buffers = translated_byte_buffer(current_user_token(), mask, word, MapPermission::W)
        .ok_or(Errno::EFAULT)?;
    for (output, byte) in UserBuffer::new(buffers).into_iter().zip(cpuset) {
        output.write(byte);
    }
    Ok(word)
}

/// pselect6(72)：按真实 fd 就绪状态轮询。
/// - nfds == 0（或三组 fd 集全为 NULL）：按 timeout 睡眠（lmbench 用它做精确延时）；
/// - 有 fd 集：用 OpenFile::poll_readable/poll_writable 探测，超时前每 10ms 重扫一次。
///   lmbench 的 benchmp 用 select(0) 轮询管道做父子同步，必须反映真实就绪状态，
///   否则子进程会在 read(尚未写入的 start_signal) 上永久阻塞，父子互等死锁。
fn read_fdset(token: usize, ptr: *mut u8, bytes: usize) -> alloc::vec::Vec<u8> {
    let mut v = alloc::vec![0u8; bytes];
    for (i, slot) in v.iter_mut().enumerate() {
        *slot = read_user(token, (ptr as usize + i) as *const u8);
    }
    v
}

fn write_fdset(token: usize, ptr: *mut u8, v: &[u8]) {
    for (i, b) in v.iter().enumerate() {
        write_user(token, (ptr as usize + i) as *mut u8, *b);
    }
}

fn fdset_get(v: &[u8], fd: usize) -> bool {
    (v[fd / 8] >> (fd % 8)) & 1 == 1
}

pub fn sys_pselect6(
    nfds: usize,
    readfds: *mut u8,
    writefds: *mut u8,
    exceptfds: *mut u8,
    timeout: *const u8,
    sigmask_arg: usize,
) -> SysResult {
    let limit = current_process().inner_exclusive_access().nofile_limit();
    if nfds > limit {
        return Err(Errno::EINVAL);
    }
    let deadline = match super::fs::poll_deadline(timeout as usize) {
        Ok(deadline) => deadline,
        Err(error) => return Err(error),
    };
    let token = current_user_token();
    let (mask_ptr, mask_size) = if sigmask_arg == 0 {
        (0, 0)
    } else {
        let Some(ss) = try_read_user(token, sigmask_arg as *const usize) else {
            return Err(Errno::EFAULT);
        };
        let Some(ss_len) = sigmask_arg
            .checked_add(core::mem::size_of::<usize>())
            .and_then(|p| try_read_user(token, p as *const usize))
        else {
            return Err(Errno::EFAULT);
        };
        (ss, ss_len)
    };
    let bytes = (nfds + 7) / 8;
    let sleep_only =
        bytes == 0 || (readfds.is_null() && writefds.is_null() && exceptfds.is_null());
    if sleep_only {
        return match super::signal::with_signal_mask(mask_ptr, mask_size, || {
            super::fs::poll_wait(deadline, |_| Ok(0))
        }) {
            Ok(_) => Ok(0),
            Err(error) => Err(error),
        };
    }
    let req_r = if readfds.is_null() {
        None
    } else {
        Some(read_fdset(token, readfds, bytes))
    };
    let req_w = if writefds.is_null() {
        None
    } else {
        Some(read_fdset(token, writefds, bytes))
    };
    let req_e = if exceptfds.is_null() {
        None
    } else {
        Some(read_fdset(token, exceptfds, bytes))
    };
    let mut final_r = alloc::vec![0u8; bytes];
    let mut final_w = alloc::vec![0u8; bytes];
    let mut final_e = alloc::vec![0u8; bytes];
    let result = super::signal::with_signal_mask(mask_ptr, mask_size, || {
        super::fs::poll_wait(deadline, |registrations| {
            final_r.fill(0);
            final_w.fill(0);
            final_e.fill(0);
            let files: alloc::vec::Vec<Option<alloc::sync::Arc<dyn crate::fs::OpenFile>>> = {
                current_files().select_files(nfds, |fd| {
                    req_r.as_ref().map_or(false, |r| fdset_get(r, fd))
                        || req_w.as_ref().map_or(false, |w| fdset_get(w, fd))
                        || req_e.as_ref().map_or(false, |e| fdset_get(e, fd))
                })
            };
            let mut nready = 0usize;
            for fd in 0..nfds {
                let want_r = req_r.as_ref().map_or(false, |r| fdset_get(r, fd));
                let want_w = req_w.as_ref().map_or(false, |w| fdset_get(w, fd));
                let want_e = req_e.as_ref().map_or(false, |e| fdset_get(e, fd));
                if !want_r && !want_w && !want_e {
                    continue;
                }
                let Some(file) = &files[fd] else {
                    return Err(Errno::EBADF); // EBADF
                };
                let requested = u16::from(want_r) | (u16::from(want_w) << 2)
                    | (u16::from(want_e) << 1);
                let events = super::fs::poll_file(file.as_ref(), requested, Some(registrations));
                if want_r && (events & (1 | 8 | 16) != 0) {
                    final_r[fd / 8] |= 1 << (fd % 8);
                    nready += 1;
                }
                if want_w && (events & (4 | 8 | 16) != 0) {
                    final_w[fd / 8] |= 1 << (fd % 8);
                    nready += 1;
                }
                if want_e && (events & 2 != 0) {
                    final_e[fd / 8] |= 1 << (fd % 8);
                    nready += 1;
                }
            }
            Ok(nready)
        })
    });
    match result {
        Ok(nready) => {
            if !readfds.is_null() {
                write_fdset(token, readfds, &final_r);
            }
            if !writefds.is_null() {
                write_fdset(token, writefds, &final_w);
            }
            if !exceptfds.is_null() {
                write_fdset(token, exceptfds, &final_e);
            }
            Ok(nready as usize)
        }
        Err(error) => Err(error),
    }
}

/// getrusage(165)：返回全 0 的 struct rusage（144 字节）。
pub fn sys_getrusage(who: i32, buf: *mut u8) -> SysResult {
    if !matches!(who, 0 | -1 | 1) {
        return Err(Errno::EINVAL);
    }
    if buf.is_null() {
        return Err(Errno::EFAULT);
    }
    let usage = match who {
        0 => current_process().inner_exclusive_access().self_cpu_usage(),
        -1 => current_process().inner_exclusive_access().waited_children_cpu,
        _ => {
            let task = current_task().unwrap();
            let inner = task.inner_exclusive_access();
            inner.cpu_usage.snapshot(crate::arch::read_ticks() as u64)
        }
    };
    write_abi(current_user_token(), buf, &cpu_rusage(usage)).map(|()| 0)
}

/// getrandom(278)：校验标志位与用户缓冲区，输出与 /dev/{random,urandom} 同源的随机流
pub fn sys_getrandom(buf: *mut u8, len: usize, flags: u32) -> SysResult {
    const GRND_VALID: u32 = 0x7; // GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE
    if flags & !GRND_VALID != 0 {
        return Err(Errno::EINVAL); // EINVAL
    }
    if len == 0 {
        return Ok(0);
    }
    let count = len.min(0x01ff_ffff);
    let token = current_user_token();
    match translated_byte_buffer(token, buf, count, MapPermission::W) {
        Some(buffers) => Ok(crate::fs::random::fill_random(&UserBuffer::new(buffers)) as usize),
        None => Err(Errno::EFAULT), // EFAULT
    }
}

/// rt_sigtimedwait(137)：简化版——有挂起信号就取走并返回信号号，
/// 否则睡眠等待（每 5ms 查一次），超时返回 -EAGAIN。
/// libc-test 的 runtest 用它等 SIGCHLD（子进程退出），是 5s 看门狗的核心。
pub fn sys_rt_sigtimedwait(set: *const u8, info: *mut u8, timeout: *const u8, size: usize) -> SysResult {
    if size != core::mem::size_of::<u64>() {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let setbits = match try_read_user(token, set as *const u64) {
        Some(set) => set & !((1 << (9 - 1)) | (1 << (19 - 1))),
        None => return Err(Errno::EFAULT),
    };
    let deadline = if timeout.is_null() {
        usize::MAX
    } else {
        let Timespec { tv_sec, tv_nsec } = match read_abi(token, timeout) {
            Ok(value) => value,
            Err(err) => return Err(err),
        };
        if tv_sec < 0 || !(0..1_000_000_000).contains(&tv_nsec) {
            return Err(Errno::EINVAL);
        }
        let timeout_ms = (tv_sec as usize).saturating_mul(1000)
            .saturating_add((tv_nsec as usize + 999_999) / 1_000_000);
        crate::timer::get_time_ms().saturating_add(timeout_ms)
    };
    loop {
        if let Some(pending) = super::signal::take_pending_info(setbits) {
            if !info.is_null() && pending.write_to(token, info as usize).is_none() {
                return Err(Errno::EFAULT);
            }
            return Ok(pending.signo as usize);
        }
        if crate::timer::get_time_ms() >= deadline {
            return Err(Errno::EAGAIN); // EAGAIN
        }
        if super::signal::current_wait_interrupted() {
            return Err(Errno::EINTR);
        }
        crate::syscall::sync::sys_sleep(5)?;
    }
}

/// 把 Linux 的 prot 位翻译成 MapPermission
fn prot_to_perm(prot: usize) -> Option<MapPermission> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return None;
    }
    let mut permissions = MapPermission::U;
    if prot & (PROT_READ | PROT_WRITE) != 0 {
        // Sv39 reserves leaf entries with W=1 and R=0.
        permissions |= MapPermission::R;
    }
    if prot & PROT_WRITE != 0 {
        permissions |= MapPermission::W;
        if prot & PROT_READ == 0 {
            permissions |= MapPermission::IMPLICIT_READ;
        }
    }
    if prot & PROT_EXEC != 0 {
        permissions |= MapPermission::X;
    }
    Some(permissions)
}

pub fn sys_mprotect(addr: usize, len: usize, prot: usize) -> SysResult {
    if addr % PAGE_SIZE != 0 {
        return Err(Errno::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let (range, permissions) = match (
        round_mapping_size(len).and_then(|size| page_range(addr, size)),
        prot_to_perm(prot),
    ) {
        (Some(range), Some(permissions)) => (range, permissions),
        _ => return Err(Errno::EINVAL),
    };
    let process = current_process();
    let result = process.memory_exclusive_access().space.mprotect(range, permissions);
    result.map(|_| 0)
}

pub fn sys_madvise(addr: usize, len: usize, advice: i32) -> SysResult {
    const MADV_REMOVE: i32 = 9;
    const MADV_POPULATE_READ: i32 = 22;
    const MADV_POPULATE_WRITE: i32 = 23;
    if addr % PAGE_SIZE != 0 {
        return Err(Errno::EINVAL);
    }
    if !matches!(advice, 0..=4 | 8..=11 | 14..=21 | MADV_POPULATE_READ | MADV_POPULATE_WRITE) {
        return Err(Errno::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let size = round_mapping_size(len).ok_or(Errno::EINVAL)?;
    addr.checked_add(size).ok_or(Errno::EINVAL)?;
    let range = page_range(addr, size).ok_or(Errno::ENOMEM)?;
    let process = current_process();
    if matches!(advice, MADV_POPULATE_READ | MADV_POPULATE_WRITE) {
        let access = if advice == MADV_POPULATE_READ { MapPermission::R } else { MapPermission::W };
        return crate::mm::populate_advice(&process, range, access).map(|_| 0);
    }
    if advice == MADV_REMOVE {
        let (files, covered) = {
            let memory = process.memory_exclusive_access();
            memory.space.check_remove_mappings(&range)?;
            let covered = memory.space.check_user_range(&range, MapPermission::U);
            (memory.space.mapped_file_ranges(&range), covered)
        };
        // The filesystem may block or take its own locks. Pin the files, then release the VMA lock.
        for (file, offset, length) in files {
            super::fs::punch_file_hole(file.as_ref(), offset, length)?;
        }
        return covered.map(|()| 0);
    }
    let result = process.memory_exclusive_access().space.madvise(range, advice);
    result.map(|_| 0)
}

fn read_cap_header(token: usize, hdrp: *mut u32, probe_null_datap: bool) -> SysResult<Option<(usize, i32)>> {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    if hdrp.is_null() {
        return Err(Errno::EFAULT);
    }
    let version = try_read_user(token, hdrp as *const u32).ok_or(Errno::EFAULT)?;
    let pid_ptr = (hdrp as usize).checked_add(4).ok_or(Errno::EFAULT)?;
    let pid = try_read_user(token, pid_ptr as *const i32).ok_or(Errno::EFAULT)?;
    let words = match version {
        CAP_V1 => 1usize,
        CAP_V2 | CAP_V3 => 2usize,
        _ => {
            try_write_user(token, hdrp, CAP_V3).ok_or(Errno::EFAULT)?;
            return if probe_null_datap { Ok(None) } else { Err(Errno::EINVAL) };
        }
    };
    Ok(Some((words, pid)))
}

pub fn sys_capget(hdrp: *mut u32, datap: *mut u32) -> SysResult {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    if hdrp.is_null() {
        return Err(Errno::EFAULT);
    }
    let token = current_user_token();
    let Some(version) = try_read_user(token, hdrp as *const u32) else {
        return Err(Errno::EFAULT);
    };
    let Some(pid_ptr) = (hdrp as usize).checked_add(4) else {
        return Err(Errno::EFAULT);
    };
    let Some(pid) = try_read_user(token, pid_ptr as *const i32) else {
        return Err(Errno::EFAULT);
    };
    let words = match version {
        CAP_V1 => 1usize,
        CAP_V2 | CAP_V3 => 2usize,
        _ => {
            if try_write_user(token, hdrp, CAP_V3).is_none() {
                return Err(Errno::EFAULT);
            }
            return if datap.is_null() { Ok(0) } else { Err(Errno::EINVAL) };
        }
    };
    if pid < 0 {
        return Err(Errno::EINVAL);
    }
    let caps = if pid == 0 {
        current_credentials().caps
    } else {
        let task = crate::task::tid2task(pid as usize).ok_or(Errno::ESRCH)?;
        if task.inner_exclusive_access().exit_code.is_some() {
            return Err(Errno::ESRCH);
        }
        task.credentials().caps
    };
    if datap.is_null() {
        return Ok(0);
    }
    for w in 0..words {
        for (slot, val) in caps[w].into_iter().enumerate() {
            let Some(off) = (datap as usize).checked_add((w * 3 + slot) * 4) else {
                return Err(Errno::EFAULT);
            };
            if try_write_user(token, off as *mut u32, val).is_none() {
                return Err(Errno::EFAULT);
            }
        }
    }
    Ok(0)
}

pub fn sys_capset(hdrp: *mut u32, datap: *const u32) -> SysResult {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    if hdrp.is_null() {
        return Err(Errno::EFAULT);
    }
    let token = current_user_token();
    let Some(version) = try_read_user(token, hdrp as *const u32) else {
        return Err(Errno::EFAULT);
    };
    let Some(pid_ptr) = (hdrp as usize).checked_add(4) else {
        return Err(Errno::EFAULT);
    };
    let Some(pid) = try_read_user(token, pid_ptr as *const i32) else {
        return Err(Errno::EFAULT);
    };
    let words = match version {
        CAP_V1 => 1usize,
        CAP_V2 | CAP_V3 => 2usize,
        _ => {
            if try_write_user(token, hdrp, CAP_V3).is_none() {
                return Err(Errno::EFAULT);
            }
            return Err(Errno::EINVAL);
        }
    };
    if datap.is_null() {
        return Err(Errno::EFAULT);
    }
    let self_tid = current_task().unwrap().linux_tid() as i32;
    if pid != 0 && pid != self_tid {
        return Err(Errno::EPERM); // EPERM (cannot modify another process's capabilities)
    }
    let mut next = [[0u32; 3]; 2];
    for w in 0..words {
        for slot in 0..3 {
            let Some(off) = (datap as usize).checked_add((w * 3 + slot) * 4) else {
                return Err(Errno::EFAULT);
            };
            let Some(val) = try_read_user(token, off as *const u32) else {
                return Err(Errno::EFAULT);
            };
            next[w][slot] = val;
        }
    }
    update_credentials(|inner| {
        let has_setpcap = (inner.caps[0][0] & (1 << 8)) != 0;
        for w in 0..words {
            let [ne, np, ni] = next[w];
            let [_oe, op, oi] = inner.caps[w];
            if (ne & !np) != 0 || (np & !op) != 0 {
                return Err(Errno::EPERM); // EPERM: eff must be subset of perm, perm cannot exceed old perm
            }
            if (ni & !(oi | inner.cap_bounding[w])) != 0
                || !has_setpcap && (ni & !(oi | op)) != 0
            {
                return Err(Errno::EPERM); // EPERM: inh cannot exceed old inh | old perm without CAP_SETPCAP
            }
        }
        for w in 0..words {
            inner.caps[w] = next[w];
        }
        if words == 1 {
            inner.caps[1] = [0; 3];
        }
        Ok(0)
    })
}

pub fn sys_prctl(option: usize, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> SysResult {
    let token = current_user_token();
    match option {
        1 => {
            // PR_SET_PDEATHSIG
            if arg2 > 64 {
                return Err(Errno::EINVAL);
            }
            current_process().inner_exclusive_access().pdeathsig = arg2 as u8;
            Ok(0)
        }
        2 => {
            // PR_GET_PDEATHSIG
            let sig = current_process().inner_exclusive_access().pdeathsig as i32;
            if arg2 == 0 || try_write_user(token, arg2 as *mut i32, sig).is_none() {
                Err(Errno::EFAULT)
            } else {
                Ok(0)
            }
        }
        3 => Ok(current_process().inner_exclusive_access().dumpable as usize), // PR_GET_DUMPABLE
        4 => {
            // PR_SET_DUMPABLE
            if arg2 > 1 {
                return Err(Errno::EINVAL);
            }
            current_process().inner_exclusive_access().dumpable = arg2 as u8;
            Ok(0)
        }
        7 => Ok(current_credentials().keepcaps as usize), // PR_GET_KEEPCAPS
        8 => {
            // PR_SET_KEEPCAPS
            if arg2 > 1 {
                return Err(Errno::EINVAL);
            }
            update_credentials(|cred| { cred.keepcaps = arg2 != 0; Ok(0) })?;
            Ok(0)
        }
        15 => {
            // PR_SET_NAME
            if arg2 == 0 {
                return Err(Errno::EFAULT);
            }
            let mut comm = [0u8; 16];
            for i in 0..15 {
                let Some(ptr) = arg2.checked_add(i) else {
                    return Err(Errno::EFAULT);
                };
                let Some(b) = try_read_user(token, ptr as *const u8) else {
                    if i == 0 {
                        return Err(Errno::EFAULT);
                    }
                    break;
                };
                if b == 0 {
                    break;
                }
                comm[i] = b;
            }
            current_task().unwrap().inner_exclusive_access().comm = comm;
            Ok(0)
        }
        16 => {
            // PR_GET_NAME
            if arg2 == 0 {
                return Err(Errno::EFAULT);
            }
            let comm = current_task().unwrap().inner_exclusive_access().comm;
            let Some(bufs) = translated_byte_buffer(token, arg2 as *const u8, 16, MapPermission::W) else {
                return Err(Errno::EFAULT);
            };
            UserBuffer::new(bufs).copy_from(&comm);
            Ok(0)
        }
        23 | 24 => {
            // PR_CAPBSET_READ / PR_CAPBSET_DROP
            if arg2 > 40 {
                return Err(Errno::EINVAL);
            }
            let proc = current_process();
            let mut inner = proc.inner_exclusive_access();
            let word = arg2 / 32;
            let mask = 1 << (arg2 % 32);
            if option == 23 {
                return Ok(usize::from(current_credentials().cap_bounding[word] & mask != 0));
            }
            if current_credentials().caps[0][0] & (1 << 8) == 0 {
                return Err(Errno::EPERM);
            }
            update_credentials(|cred| { cred.cap_bounding[word] &= !mask; Ok(0) })?;
            Ok(0)
        }
        29 => {
            // PR_SET_TIMERSLACK
            if (arg2 as isize) < 0 {
                return Err(Errno::EINVAL);
            }
            current_process().inner_exclusive_access().timerslack_ns =
                if arg2 == 0 { 50_000 } else { arg2 as u64 };
            Ok(0)
        }
        30 => Ok(current_process().inner_exclusive_access().timerslack_ns as usize), // PR_GET_TIMERSLACK
        38 => {
            // PR_SET_NO_NEW_PRIVS
            if arg2 != 1 || arg3 != 0 || arg4 != 0 || arg5 != 0 {
                return Err(Errno::EINVAL);
            }
            update_credentials(|cred| { cred.no_new_privs = true; Ok(0) })?;
            Ok(0)
        }
        39 => {
            // PR_GET_NO_NEW_PRIVS
            if arg2 != 0 || arg3 != 0 || arg4 != 0 || arg5 != 0 {
                return Err(Errno::EINVAL);
            }
            Ok(current_credentials().no_new_privs as usize)
        }
        41 | 42 => Ok(0), // PR_SET_THP_DISABLE / PR_GET_THP_DISABLE
        0x5356_4d41 => {
            // PR_SET_VMA (PR_SET_VMA_ANON_NAME = 0)
            if arg2 == 0 { Ok(0) } else { Err(Errno::EINVAL) }
        }
        _ => Err(Errno::EINVAL),
    }
}

fn collect_priority_targets(which: usize, who: i32) -> SysResult<Vec<Arc<ProcessControlBlock>>> {
    let caller = current_process();
    match which {
        0 => {
            // PRIO_PROCESS
            if who < 0 {
                return Err(Errno::ESRCH);
            }
            let target = if who == 0 {
                Some(caller)
            } else {
                pid2process(who as usize).or_else(|| {
                    crate::task::tid2task(who as usize).and_then(|t| t.process.upgrade())
                })
            };
            match target {
                Some(p) if !p.inner_exclusive_access().is_zombie => Ok(alloc::vec![p]),
                _ => Err(Errno::ESRCH),
            }
        }
        1 => {
            // PRIO_PGRP
            if who < 0 {
                return Err(Errno::ESRCH);
            }
            let pgid = if who == 0 {
                caller.inner_exclusive_access().pgid.0
            } else {
                who as usize
            };
            let list: Vec<_> = process_ids()
                .into_iter()
                .filter_map(pid2process)
                .filter(|p| {
                    let i = p.inner_exclusive_access();
                    !i.is_zombie && i.pgid.0 == pgid
                })
                .collect();
            if list.is_empty() { Err(Errno::ESRCH) } else { Ok(list) }
        }
        2 => {
            // PRIO_USER
            if who < 0 {
                return Err(Errno::ESRCH);
            }
            let uid = if who == 0 {
                current_credentials().uid
            } else {
                who as u32
            };
            let list: Vec<_> = process_ids()
                .into_iter()
                .filter_map(pid2process)
                .filter(|p| {
                    let i = p.inner_exclusive_access();
                    !i.is_zombie && i.leader_cred.uid == uid
                })
                .collect();
            if list.is_empty() { Err(Errno::ESRCH) } else { Ok(list) }
        }
        _ => Err(Errno::EINVAL),
    }
}

pub fn sys_getpriority(which: usize, who: i32) -> SysResult {
    let targets = match collect_priority_targets(which, who) {
        Ok(t) => t,
        Err(e) => return Err(e),
    };
    let mut best = 19;
    for p in targets {
        let n = p.inner_exclusive_access().get_task(0).inner_exclusive_access().sched.nice;
        if n < best {
            best = n;
        }
    }
    Ok((20 - best) as usize)
}

pub fn sys_setpriority(which: usize, who: i32, prio: i32) -> SysResult {
    let targets = match collect_priority_targets(which, who) {
        Ok(t) => t,
        Err(e) => return Err(e),
    };
    let clamped = prio.clamp(-20, 19);
    let (caller_uid, caller_euid, has_nice_cap) = {
        let ci = current_credentials();
        (ci.uid, ci.euid, ci.euid == 0 || (ci.caps[0][0] & (1 << 23)) != 0)
    };
    for p in &targets {
        let inner = p.inner_exclusive_access();
        if !has_nice_cap {
            let tc = &inner.leader_cred;
            if caller_euid != tc.uid && caller_euid != tc.euid && caller_uid != tc.uid {
                return Err(Errno::EPERM); // EPERM
            }
            if clamped < inner.get_task(0).inner_exclusive_access().sched.nice {
                return Err(Errno::EACCES); // EACCES when unprivileged tries to lower nice
            }
        }
    }
    for p in targets {
        p.inner_exclusive_access().get_task(0).inner_exclusive_access().sched.nice = clamped;
    }
    Ok(0)
}

pub fn sys_mincore(addr: usize, len: usize, vec: *mut u8) -> SysResult {
    if addr % PAGE_SIZE != 0 {
        return Err(Errno::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let Some(aligned) = round_mapping_size(len) else {
        return Err(Errno::ENOMEM);
    };
    let Some(end) = addr.checked_add(aligned) else {
        return Err(Errno::ENOMEM);
    };
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    if vec.is_null() {
        return Err(Errno::EFAULT);
    }
    let range = VirtPageNum(addr / PAGE_SIZE)..VirtPageNum(end / PAGE_SIZE);
    let out = {
        let proc = current_process();
        let memory = proc.memory_exclusive_access();
        match memory.space.mincore_vec(range) {
            Ok(v) => v,
            Err(e) => return Err(e),
        }
    };
    let Some(bufs) = translated_byte_buffer(current_user_token(), vec, out.len(), MapPermission::W) else {
        return Err(Errno::EFAULT);
    };
    UserBuffer::new(bufs).copy_from(&out);
    Ok(0)
}

pub fn sys_mlock2(addr: usize, len: usize, flags: u32) -> SysResult {
    if flags & !1 != 0 {
        return Err(Errno::EINVAL);
    }
    let start = addr & !(PAGE_SIZE - 1);
    let Some(end_raw) = addr.checked_add(len) else {
        return Err(Errno::EINVAL);
    };
    if len == 0 {
        return Ok(0);
    }
    let Some(end) = end_raw.checked_add(PAGE_SIZE - 1).map(|v| v & !(PAGE_SIZE - 1)) else {
        return Err(Errno::ENOMEM);
    };
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    let proc = current_process();
    let range = VirtPageNum(start / PAGE_SIZE)..VirtPageNum(end / PAGE_SIZE);
    if flags & 1 == 0 {
        {
            let inner = proc.inner_exclusive_access();
            proc.memory_exclusive_access().space.check_mlock(&range, inner.memlock_limit())?;
        }
        crate::mm::populate_process_range(&proc, range.clone())?;
    }
    // Permissions, limits and mappings may have changed while faulting pages in.
    let inner = proc.inner_exclusive_access();
    let lock = if flags == 0 { LockMode::Eager } else { LockMode::OnFault };
    proc.memory_exclusive_access().space.set_user_lock(range, lock, inner.memlock_limit())?;
    Ok(0)
}

pub fn sys_munlock(addr: usize, len: usize) -> SysResult {
    let start = addr & !(PAGE_SIZE - 1);
    let Some(end_raw) = addr.checked_add(len) else {
        return Err(Errno::EINVAL);
    };
    if len == 0 {
        return Ok(0);
    }
    let Some(end) = end_raw.checked_add(PAGE_SIZE - 1).map(|v| v & !(PAGE_SIZE - 1)) else {
        return Err(Errno::ENOMEM);
    };
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    let range = VirtPageNum(start / PAGE_SIZE)..VirtPageNum(end / PAGE_SIZE);
    current_process()
        .memory_exclusive_access()
        .space
        .set_user_lock(range, LockMode::Unlocked, None)
        .map(|_| 0)
}

pub fn sys_mlockall(flags: u32) -> SysResult {
    if flags & 3 == 0 || flags & !7 != 0 {
        return Err(Errno::EINVAL);
    }
    let proc = current_process();
    let current = flags & 1 != 0;
    let mode = if flags & 4 == 0 { LockMode::Eager } else { LockMode::OnFault };
    let mut inner = proc.inner_exclusive_access();
    let mut memory = proc.memory_exclusive_access();
    if inner.memlock_limit() == Some(0) {
        return Err(Errno::EPERM);
    }
    if current {
        memory.space.check_mlockall(inner.memlock_limit())?;
        let zeros = memory.space.zero_page_count();
        let mut private = Vec::new();
        if mode == LockMode::Eager || zeros != 0 {
            let version = memory.space.mapping_version();
            drop(memory);
            drop(inner);
            if mode == LockMode::Eager {
                crate::mm::populate_current(&proc, version)?;
            }
            private = VmaBacking::Anonymous.populate(zeros)?;
            inner = proc.inner_exclusive_access();
            memory = proc.memory_exclusive_access();
            if memory.space.mapping_version() != version {
                return Err(Errno::EAGAIN);
            }
            memory.space.check_mlockall(inner.memlock_limit())?;
        }
        memory.space.lock_current(mode, private)?;
    }
    memory.space.future_lock = if flags & 2 != 0 { mode } else { LockMode::Unlocked };
    Ok(0)
}

pub fn sys_munlockall() -> SysResult {
    current_process().memory_exclusive_access().space.unlock_all();
    Ok(0)
}

pub fn sys_getrlimit(resource: usize, ptr: *mut u8) -> SysResult {
    update_rlimit(0, resource, None, Some(ptr)).map(|_| 0)
}

pub fn sys_setrlimit(resource: usize, ptr: *const u8) -> SysResult {
    update_rlimit(0, resource, Some(ptr), None).map(|_| 0)
}

pub fn sys_prlimit64(pid: i32, resource: usize, new: *const u8, old: *mut u8) -> SysResult {
    update_rlimit(pid, resource, (!new.is_null()).then_some(new), (!old.is_null()).then_some(old))
        .map(|_| 0)
}

fn update_rlimit(
    pid: i32,
    resource: usize,
    new: Option<*const u8>,
    old: Option<*mut u8>,
) -> SysResult<()> {
    use crate::task::{MAX_OPEN_FILES, RLIMIT_NOFILE};

    let token = current_user_token();
    let new_limit = if let Some(ptr) = new {
        let buffers = translated_byte_buffer(token, ptr, 16, MapPermission::R).ok_or(Errno::EFAULT)?;
        let mut values = [[0; 8]; 2];
        for (dst, src) in values.iter_mut().flatten().zip(UserBuffer::new(buffers)) {
            *dst = src.read();
        }
        Some(values.map(usize::from_ne_bytes))
    } else {
        None
    };
    let process = process_by_pid_or_self(pid).or_else(|| {
        let task = crate::task::tid2task(pid as usize)?;
        if task.inner_exclusive_access().exit_code.is_some() {
            return None;
        }
        task.process.upgrade()
    }).ok_or(Errno::ESRCH)?;
    let caller_euid = current_credentials().euid;
    let mut arm_cpu = None;
    let previous = {
        let mut inner = process.inner_exclusive_access();
        if caller_euid != 0 && process.getpid() != current_process().getpid() && caller_euid != inner.leader_cred.uid {
            return Err(Errno::EPERM);
        }
        let limit = inner.resource_limits.get_mut(resource).ok_or(Errno::EINVAL)?;
        let previous = *limit;
        if let Some(new) = new_limit {
            if new[0] > new[1] {
                return Err(Errno::EINVAL);
            }
            if caller_euid != 0 && new[1] > previous[1] {
                return Err(Errno::EPERM);
            }
            if resource == RLIMIT_NOFILE && new[1] > MAX_OPEN_FILES {
                return Err(Errno::EPERM);
            }
            *limit = new;
            if resource == 0 {
                arm_cpu = Some((new[0], new[1]));
            }
        }
        previous
    };
    if let Some((cur, max)) = arm_cpu {
        super::signal::arm_cpu_limit(&process, cur, max);
    }
    if let Some(ptr) = old {
        let buffers = translated_byte_buffer(token, ptr, 16, MapPermission::W).ok_or(Errno::EFAULT)?;
        let values = previous.into_iter().flat_map(usize::to_ne_bytes);
        for (dst, value) in UserBuffer::new(buffers).into_iter().zip(values) {
            dst.write(value);
        }
    }
    Ok(())
}

pub fn sys_getuid() -> SysResult { Ok(current_credentials().uid as usize) }
pub fn sys_geteuid() -> SysResult { Ok(current_credentials().euid as usize) }
pub fn sys_getgid() -> SysResult { Ok(current_credentials().gid as usize) }
pub fn sys_getegid() -> SysResult { Ok(current_credentials().egid as usize) }

pub fn sys_setuid(uid: u32) -> SysResult {
    if uid == u32::MAX {
        return Err(Errno::EINVAL);
    }
    update_credentials(|inner| {
        if inner.euid == 0 {
            inner.update_uids(uid, uid, uid);
            Ok(0)
        } else if uid == inner.uid || uid == inner.suid {
            let (ruid, suid) = (inner.uid, inner.suid);
            inner.update_uids(ruid, uid, suid);
            Ok(0)
        } else {
            Err(Errno::EPERM)
        }
    })
}

pub fn sys_setgid(gid: u32) -> SysResult {
    if gid == u32::MAX {
        return Err(Errno::EINVAL);
    }
    update_credentials(|inner| {
        if inner.euid == 0 {
            inner.gid = gid;
            inner.egid = gid;
            inner.sgid = gid;
            inner.fsgid = gid;
            Ok(0)
        } else if gid == inner.gid || gid == inner.sgid {
            inner.egid = gid;
            inner.fsgid = gid;
            Ok(0)
        } else {
            Err(Errno::EPERM)
        }
    })
}

pub fn sys_setreuid(ruid: u32, euid: u32) -> SysResult {
    update_credentials(|inner| {
        if inner.euid != 0 {
            if ruid != u32::MAX && ruid != inner.uid && ruid != inner.euid {
                return Err(Errno::EPERM);
            }
            if euid != u32::MAX && euid != inner.uid && euid != inner.euid && euid != inner.suid {
                return Err(Errno::EPERM);
            }
        }
        let old_ruid = inner.uid;
        let new_ruid = if ruid == u32::MAX { inner.uid } else { ruid };
        let new_euid = if euid == u32::MAX { inner.euid } else { euid };
        let new_suid = if ruid != u32::MAX || (euid != u32::MAX && euid != old_ruid) {
            new_euid
        } else {
            inner.suid
        };
        inner.update_uids(new_ruid, new_euid, new_suid);
        Ok(0)
    })
}

pub fn sys_setregid(rgid: u32, egid: u32) -> SysResult {
    update_credentials(|inner| {
        if inner.euid != 0 {
            if rgid != u32::MAX && rgid != inner.gid && rgid != inner.egid {
                return Err(Errno::EPERM);
            }
            if egid != u32::MAX && egid != inner.gid && egid != inner.egid && egid != inner.sgid {
                return Err(Errno::EPERM);
            }
        }
        let old_rgid = inner.gid;
        let new_rgid = if rgid == u32::MAX { inner.gid } else { rgid };
        let new_egid = if egid == u32::MAX { inner.egid } else { egid };
        if rgid != u32::MAX || (egid != u32::MAX && egid != old_rgid) {
            inner.sgid = new_egid;
        }
        inner.gid = new_rgid;
        inner.egid = new_egid;
        inner.fsgid = new_egid;
        Ok(0)
    })
}

pub fn sys_setresuid(ruid: u32, euid: u32, suid: u32) -> SysResult {
    update_credentials(|inner| {
        if inner.euid != 0 {
            let allowed = [inner.uid, inner.euid, inner.suid];
            for candidate in [ruid, euid, suid] {
                if candidate != u32::MAX && !allowed.contains(&candidate) {
                    return Err(Errno::EPERM);
                }
            }
        }
        let ruid = if ruid == u32::MAX { inner.uid } else { ruid };
        let euid = if euid == u32::MAX { inner.euid } else { euid };
        let suid = if suid == u32::MAX { inner.suid } else { suid };
        inner.update_uids(ruid, euid, suid);
        Ok(0)
    })
}

pub fn sys_setresgid(rgid: u32, egid: u32, sgid: u32) -> SysResult {
    update_credentials(|inner| {
        if inner.euid != 0 {
            let allowed = [inner.gid, inner.egid, inner.sgid];
            for candidate in [rgid, egid, sgid] {
                if candidate != u32::MAX && !allowed.contains(&candidate) {
                    return Err(Errno::EPERM);
                }
            }
        }
        if rgid != u32::MAX { inner.gid = rgid; }
        if egid != u32::MAX { inner.egid = egid; }
        if sgid != u32::MAX { inner.sgid = sgid; }
        inner.fsgid = inner.egid;
        Ok(0)
    })
}

pub fn sys_getresuid(ruid: *mut u32, euid: *mut u32, suid: *mut u32) -> SysResult {
    let token = current_user_token();
    let (r, e, s) = {
        let inner = current_credentials();
        (inner.uid, inner.euid, inner.suid)
    };
    if ruid.is_null() || euid.is_null() || suid.is_null()
        || try_write_user(token, ruid, r).is_none()
        || try_write_user(token, euid, e).is_none()
        || try_write_user(token, suid, s).is_none()
    {
        return Err(Errno::EFAULT);
    }
    Ok(0)
}

pub fn sys_getresgid(rgid: *mut u32, egid: *mut u32, sgid: *mut u32) -> SysResult {
    let token = current_user_token();
    let (r, e, s) = {
        let inner = current_credentials();
        (inner.gid, inner.egid, inner.sgid)
    };
    if rgid.is_null() || egid.is_null() || sgid.is_null()
        || try_write_user(token, rgid, r).is_none()
        || try_write_user(token, egid, e).is_none()
        || try_write_user(token, sgid, s).is_none()
    {
        return Err(Errno::EFAULT);
    }
    Ok(0)
}

pub fn sys_setfsuid(uid: u32) -> SysResult {
    update_credentials(|inner| {
        let prev = inner.fsuid;
        if uid != u32::MAX && (inner.euid == 0 || uid == inner.uid || uid == inner.euid || uid == inner.suid) {
            inner.fsuid = uid;
        }
        Ok(prev as usize)
    })
}

pub fn sys_setfsgid(gid: u32) -> SysResult {
    update_credentials(|inner| {
        let prev = inner.fsgid;
        if gid != u32::MAX && (inner.euid == 0 || gid == inner.gid || gid == inner.egid || gid == inner.sgid) {
            inner.fsgid = gid;
        }
        Ok(prev as usize)
    })
}

pub fn sys_getgroups(size: isize, list: *mut u32) -> SysResult {
    if size < 0 {
        return Err(Errno::EINVAL);
    }
    let groups = current_credentials().groups.clone();
    if size == 0 {
        return Ok(groups.len() as usize);
    }
    if (size as usize) < groups.len() {
        return Err(Errno::EINVAL);
    }
    if groups.is_empty() {
        return Ok(0);
    }
    if list.is_null() {
        return Err(Errno::EFAULT);
    }
    let token = current_user_token();
    for (idx, &gid) in groups.iter().enumerate() {
        let Some(ptr) = (list as usize).checked_add(idx * 4) else {
            return Err(Errno::EFAULT);
        };
        if try_write_user(token, ptr as *mut u32, gid).is_none() {
            return Err(Errno::EFAULT);
        }
    }
    Ok(groups.len() as usize)
}

pub fn sys_setgroups(size: usize, list: *const u32) -> SysResult {
    if size > 65536 {
        return Err(Errno::EINVAL);
    }
    if current_credentials().euid != 0 {
        return Err(Errno::EPERM);
    }
    let mut next = Vec::with_capacity(size.min(256));
    let token = current_user_token();
    for idx in 0..size {
        if list.is_null() {
            return Err(Errno::EFAULT);
        }
        let Some(ptr) = (list as usize).checked_add(idx * 4) else {
            return Err(Errno::EFAULT);
        };
        let Some(gid) = try_read_user(token, ptr as *const u32) else {
            return Err(Errno::EFAULT);
        };
        next.push(gid);
    }
    update_credentials(|cred| { cred.groups = next; Ok(0) })
}
