use core::arch::asm;

const SYSCALL_DUP: usize = 23;
const SYSCALL_MKDIRAT: usize = 34;
const SYSCALL_UNLINKAT: usize = 35;
const SYSCALL_SYMLINKAT: usize = 36;
const SYSCALL_CHDIR: usize = 49;
const SYSCALL_OPEN: usize = 56;
const SYSCALL_CLOSE: usize = 57;
const SYSCALL_PIPE: usize = 59;
const SYSCALL_READ: usize = 63;
const SYSCALL_WRITE: usize = 64;
const SYSCALL_EXIT: usize = 93;
const SYSCALL_SLEEP: usize = 101;
const SYSCALL_CLOCK_GETTIME: usize = 113;
const SYSCALL_YIELD: usize = 124;
const SYSCALL_KILL: usize = 129;
const SYSCALL_SETPGID: usize = 154;
const SYSCALL_GET_TIME: usize = 169;
const SYSCALL_GETPID: usize = 172;
const SYSCALL_CLONE: usize = 220;
const SYSCALL_EXEC: usize = 221;
const SYSCALL_WAITPID: usize = 260;
const SYSCALL_THREAD_CREATE: usize = 1000;
const SYSCALL_GETTID: usize = 1001;
const SYSCALL_WAITTID: usize = 1002;
const SYSCALL_MUTEX_CREATE: usize = 1010;
const SYSCALL_MUTEX_LOCK: usize = 1011;
const SYSCALL_MUTEX_UNLOCK: usize = 1012;
const SYSCALL_SEMAPHORE_CREATE: usize = 1020;
const SYSCALL_SEMAPHORE_UP: usize = 1021;
const SYSCALL_SEMAPHORE_DOWN: usize = 1022;
const SYSCALL_CONDVAR_CREATE: usize = 1030;
const SYSCALL_CONDVAR_SIGNAL: usize = 1031;
const SYSCALL_CONDVAR_WAIT: usize = 1032;

/// # Safety
/// The caller must satisfy the syscall's memory and register requirements.
#[inline]
pub unsafe fn syscall6(id: usize, args: [usize; 6]) -> isize {
    let ret;
    #[cfg(target_arch = "riscv64")]
    asm!(
        "ecall", in("a7") id, inlateout("a0") args[0] => ret,
        in("a1") args[1], in("a2") args[2], in("a3") args[3],
        in("a4") args[4], in("a5") args[5],
    );
    #[cfg(target_arch = "loongarch64")]
    asm!(
        "syscall 0", in("$a7") id, inlateout("$a0") args[0] => ret,
        in("$a1") args[1], in("$a2") args[2], in("$a3") args[3],
        in("$a4") args[4], in("$a5") args[5],
    );
    ret
}

fn syscall4(id: usize, [a, b, c, d]: [usize; 4]) -> isize {
    unsafe { syscall6(id, [a, b, c, d, 0, 0]) }
}

fn syscall(id: usize, args: [usize; 3]) -> isize {
    syscall4(id, [args[0], args[1], args[2], 0])
}

pub fn sys_dup(fd: usize) -> isize {
    syscall(SYSCALL_DUP, [fd, 0, 0])
}

pub fn sys_clock_monotonic(ts: *mut usize) -> isize {
    syscall(SYSCALL_CLOCK_GETTIME, [1, ts as usize, 0])
}

pub fn sys_chdir(path: &str) -> isize {
    syscall(SYSCALL_CHDIR, [path.as_ptr() as usize, 0, 0])
}

pub fn sys_open(path: &str, flags: u32) -> isize {
    // Linux 语义：openat(AT_FDCWD, path, flags, mode)
    syscall4(
        SYSCALL_OPEN,
        [
            (-100isize) as usize,
            path.as_ptr() as usize,
            flags as usize,
            0o666,
        ],
    )
}

pub fn sys_close(fd: usize) -> isize {
    syscall(SYSCALL_CLOSE, [fd, 0, 0])
}

pub fn sys_pipe(pipe: &mut [i32]) -> isize {
    syscall(SYSCALL_PIPE, [pipe.as_mut_ptr() as usize, 0, 0])
}

pub fn sys_read(fd: usize, buffer: &mut [u8]) -> isize {
    syscall(
        SYSCALL_READ,
        [fd, buffer.as_mut_ptr() as usize, buffer.len()],
    )
}

pub fn sys_write(fd: usize, buffer: &[u8]) -> isize {
    syscall(SYSCALL_WRITE, [fd, buffer.as_ptr() as usize, buffer.len()])
}

pub fn sys_exit(exit_code: i32) -> ! {
    syscall(SYSCALL_EXIT, [exit_code as usize, 0, 0]);
    panic!("sys_exit never returns!");
}

pub fn sys_sleep(sleep_ms: usize) -> isize {
    let ts: [u64; 2] = [
        (sleep_ms / 1000) as u64,
        ((sleep_ms % 1000) * 1_000_000) as u64,
    ];
    syscall(SYSCALL_SLEEP, [ts.as_ptr() as usize, 0, 0])
}

pub fn sys_yield() -> isize {
    syscall(SYSCALL_YIELD, [0, 0, 0])
}

pub fn sys_kill(pid: usize, signal: i32) -> isize {
    syscall(SYSCALL_KILL, [pid, signal as usize, 0])
}

pub fn sys_kill_raw(pid: isize, signal: i32) -> isize {
    syscall(SYSCALL_KILL, [pid as usize, signal as usize, 0])
}

pub fn sys_setpgid(pid: usize, pgid: usize) -> isize {
    syscall(SYSCALL_SETPGID, [pid, pgid, 0])
}

pub fn sys_mkdirat(dirfd: isize, path: *const u8, mode: u32) -> isize {
    syscall(SYSCALL_MKDIRAT, [dirfd as usize, path as usize, mode as usize])
}

pub fn sys_unlinkat(dirfd: isize, path: *const u8, flags: usize) -> isize {
    syscall(SYSCALL_UNLINKAT, [dirfd as usize, path as usize, flags])
}

pub fn sys_symlinkat(target: *const u8, dirfd: isize, link: *const u8) -> isize {
    syscall(SYSCALL_SYMLINKAT, [target as usize, dirfd as usize, link as usize])
}

pub fn sys_get_time(tv: *mut u8) -> isize {
    syscall(SYSCALL_GET_TIME, [tv as usize, 0, 0])
}

pub fn sys_getpid() -> isize {
    syscall(SYSCALL_GETPID, [0, 0, 0])
}

pub fn sys_fork() -> isize {
    const SIGCHLD: usize = 17;
    // fork has no sharing flags, but does have a SIGCHLD exit notification.
    syscall(SYSCALL_CLONE, [SIGCHLD, 0, 0])
}

pub fn sys_exec(path: &str, args: &[*const u8]) -> isize {
    syscall(
        SYSCALL_EXEC,
        [path.as_ptr() as usize, args.as_ptr() as usize, 0],
    )
}

pub fn sys_execve(path: *const u8, args: &[*const u8], envp: &[*const u8]) -> isize {
    syscall(
        SYSCALL_EXEC,
        [path as usize, args.as_ptr() as usize, envp.as_ptr() as usize],
    )
}

pub fn sys_waitpid(pid: isize, exit_code: *mut i32) -> isize {
    sys_waitpid_with_options(pid, exit_code, 0)
}

pub fn sys_waitpid_with_options(pid: isize, exit_code: *mut i32, options: usize) -> isize {
    syscall(SYSCALL_WAITPID, [pid as usize, exit_code as usize, options])
}

pub fn sys_thread_create(entry: usize, arg: usize) -> isize {
    syscall(SYSCALL_THREAD_CREATE, [entry, arg, 0])
}

pub fn sys_gettid() -> isize {
    syscall(SYSCALL_GETTID, [0; 3])
}

pub fn sys_waittid(tid: usize) -> isize {
    syscall(SYSCALL_WAITTID, [tid, 0, 0])
}

pub fn sys_mutex_create(blocking: bool) -> isize {
    syscall(SYSCALL_MUTEX_CREATE, [blocking as usize, 0, 0])
}

pub fn sys_mutex_lock(id: usize) -> isize {
    syscall(SYSCALL_MUTEX_LOCK, [id, 0, 0])
}

pub fn sys_mutex_unlock(id: usize) -> isize {
    syscall(SYSCALL_MUTEX_UNLOCK, [id, 0, 0])
}

pub fn sys_semaphore_create(res_count: usize) -> isize {
    syscall(SYSCALL_SEMAPHORE_CREATE, [res_count, 0, 0])
}

pub fn sys_semaphore_up(sem_id: usize) -> isize {
    syscall(SYSCALL_SEMAPHORE_UP, [sem_id, 0, 0])
}

pub fn sys_semaphore_down(sem_id: usize) -> isize {
    syscall(SYSCALL_SEMAPHORE_DOWN, [sem_id, 0, 0])
}

pub fn sys_condvar_create(_arg: usize) -> isize {
    syscall(SYSCALL_CONDVAR_CREATE, [_arg, 0, 0])
}

pub fn sys_condvar_signal(condvar_id: usize) -> isize {
    syscall(SYSCALL_CONDVAR_SIGNAL, [condvar_id, 0, 0])
}

pub fn sys_condvar_wait(condvar_id: usize, mutex_id: usize) -> isize {
    syscall(SYSCALL_CONDVAR_WAIT, [condvar_id, mutex_id, 0])
}
