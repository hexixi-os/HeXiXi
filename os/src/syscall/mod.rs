mod user_abi;
use hx_abi::{Errno, SysResult};
const SYSCALL_SETXATTR: usize = 5;
const SYSCALL_FREMOVEXATTR: usize = 16;
const SYSCALL_EVENTFD2: usize = 19;
const SYSCALL_EPOLL_CREATE1: usize = 20;
const SYSCALL_EPOLL_CTL: usize = 21;
const SYSCALL_EPOLL_PWAIT: usize = 22;
const SYSCALL_EPOLL_PWAIT2: usize = 441;
const SYSCALL_GETCWD: usize = 17;
const SYSCALL_FLOCK: usize = 32;
const SYSCALL_MKNODAT: usize = 33;
const SYSCALL_UMOUNT2: usize = 39;
const SYSCALL_MOUNT: usize = 40;
const SYSCALL_GETDENTS64: usize = 61;
const SYSCALL_MKDIRAT: usize = 34;
const SYSCALL_UNLINKAT: usize = 35;
const SYSCALL_SYMLINKAT: usize = 36;
const SYSCALL_LINKAT: usize = 37;
const SYSCALL_READLINKAT: usize = 78;
const SYSCALL_CHDIR: usize = 49;
const SYSCALL_FCHDIR: usize = 50;
const SYSCALL_CHROOT: usize = 51;
const SYSCALL_FSTAT: usize = 80;
const SYSCALL_TRUNCATE: usize = 45;
const SYSCALL_FTRUNCATE: usize = 46;
const SYSCALL_FALLOCATE: usize = 47;
const SYSCALL_STATFS: usize = 43;
const SYSCALL_FSTATFS: usize = 44;
const SYSCALL_RENAMEAT: usize = 38;
const SYSCALL_FCNTL: usize = 25;
const SYSCALL_UTIMENSAT: usize = 88;
const SYSCALL_IOCTL: usize = 29;
const SYSCALL_SENDFILE: usize = 71;
const SYSCALL_LSEEK: usize = 62;
const SYSCALL_FUTEX: usize = 98;
const SYSCALL_SOCKET: usize = 198;
const SYSCALL_SOCKETPAIR: usize = 199;
const SYSCALL_BIND: usize = 200;
const SYSCALL_LISTEN: usize = 201;
const SYSCALL_ACCEPT: usize = 202;
const SYSCALL_CONNECT: usize = 203;
const SYSCALL_GETSOCKNAME: usize = 204;
const SYSCALL_GETPEERNAME: usize = 205;
const SYSCALL_SENDTO: usize = 206;
const SYSCALL_RECVFROM: usize = 207;
const SYSCALL_SETSOCKOPT: usize = 208;
const SYSCALL_GETSOCKOPT: usize = 209;
const SYSCALL_SHUTDOWN: usize = 210;
const SYSCALL_ACCEPT4: usize = 242;
const SYSCALL_CLONE: usize = 220;
const SYSCALL_CLONE3: usize = 435;
const SYSCALL_READV: usize = 65;
const SYSCALL_PREAD64: usize = 67;
const SYSCALL_PWRITE64: usize = 68;
const SYSCALL_PREADV: usize = 69;
const SYSCALL_PWRITEV: usize = 70;
const SYSCALL_PREADV2: usize = 286;
const SYSCALL_PWRITEV2: usize = 287;
const SYSCALL_RENAMEAT2: usize = 276;
const SYSCALL_PSELECT6: usize = 72;
const SYSCALL_PPOLL: usize = 73;
const SYSCALL_SIGNALFD4: usize = 74;
const SYSCALL_VMSPLICE: usize = 75;
const SYSCALL_SPLICE: usize = 76;
const SYSCALL_TEE: usize = 77;
const SYSCALL_SYNC_FILE_RANGE: usize = 84;
const SYSCALL_TIMERFD_CREATE: usize = 85;
const SYSCALL_TIMERFD_SETTIME: usize = 86;
const SYSCALL_TIMERFD_GETTIME: usize = 87;
const SYSCALL_ACCT: usize = 89;
const SYSCALL_WAITID: usize = 95;
const SYSCALL_SET_ROBUST_LIST: usize = 99;
const SYSCALL_GET_ROBUST_LIST: usize = 100;
const SYSCALL_CLOCK_SETTIME: usize = 112;
const SYSCALL_SIGALTSTACK: usize = 132;
const SYSCALL_REBOOT: usize = 142;
const SYSCALL_SETHOSTNAME: usize = 161;
const SYSCALL_SETDOMAINNAME: usize = 162;
const SYSCALL_GETRUSAGE: usize = 165;
const SYSCALL_MSGGET: usize = 186;
const SYSCALL_MSGCTL: usize = 187;
const SYSCALL_MSGRCV: usize = 188;
const SYSCALL_MSGSND: usize = 189;
const SYSCALL_SEMGET: usize = 190;
const SYSCALL_SEMCTL: usize = 191;
const SYSCALL_SEMTIMEDOP: usize = 192;
const SYSCALL_SEMOP: usize = 193;
const SYSCALL_SHMGET: usize = 194;
const SYSCALL_SHMCTL: usize = 195;
const SYSCALL_SHMAT: usize = 196;
const SYSCALL_SHMDT: usize = 197;
const SYSCALL_FADVISE64: usize = 223;
const SYSCALL_MPROTECT: usize = 226;
const SYSCALL_MSYNC: usize = 227;
const SYSCALL_MINCORE: usize = 232;
const SYSCALL_MADVISE: usize = 233;
const SYSCALL_GET_MEMPOLICY: usize = 236;
const SYSCALL_GETRANDOM: usize = 278;
const SYSCALL_MEMFD_CREATE: usize = 279;
pub(crate) const SYSCALL_EXECVEAT: usize = 281;
const SYSCALL_MLOCK2: usize = 284;
const SYSCALL_COPY_FILE_RANGE: usize = 285;
const SYSCALL_CLOSE_RANGE: usize = 436;
const SYSCALL_RT_SIGTIMEDWAIT: usize = 137;
const SYSCALL_RT_SIGPENDING: usize = 136;
pub(crate) const SYSCALL_RT_SIGSUSPEND: usize = 133;
const SYSCALL_GETRLIMIT: usize = 163;
const SYSCALL_SETRLIMIT: usize = 164;
const SYSCALL_PRLIMIT64: usize = 261;
const SYSCALL_UMASK: usize = 166;
const SYSCALL_PRCTL: usize = 167;
const SYSCALL_GETCPU: usize = 168;
const SYSCALL_FACCESSAT: usize = 48;
const SYSCALL_FACCESSAT2: usize = 439;
const SYSCALL_FCHMOD: usize = 52;
const SYSCALL_FCHMODAT: usize = 53;
const SYSCALL_FCHMODAT2: usize = 452;
const SYSCALL_FCHOWNAT: usize = 54;
const SYSCALL_FCHOWN: usize = 55;
const SYSCALL_SETSID: usize = 157;
const SYSCALL_GETGROUPS: usize = 158;
const SYSCALL_SETGROUPS: usize = 159;
const SYSCALL_SETPGID: usize = 154;
const SYSCALL_GETPGID: usize = 155;
const SYSCALL_GETSID: usize = 156;
const SYSCALL_TKILL: usize = 130;
const SYSCALL_TGKILL: usize = 131;
const SYSCALL_RT_TGSIGQUEUEINFO: usize = 240;
const SYSCALL_NEWFSTATAT: usize = 79;
const SYSCALL_STATX: usize = 291;
const SYSCALL_SYNC: usize = 81;
const SYSCALL_FSYNC: usize = 82;
const SYSCALL_FDATASYNC: usize = 83;
const SYSCALL_SYNCFS: usize = 267;
const SYSCALL_CAPGET: usize = 90;
const SYSCALL_CAPSET: usize = 91;
const SYSCALL_PERSONALITY: usize = 92;
const SYSCALL_SIGACTION: usize = 134;
const SYSCALL_SIGPROCMASK: usize = 135;
const SYSCALL_GETPRIORITY: usize = 140;
const SYSCALL_SETPRIORITY: usize = 141;
const SYSCALL_SETREGID: usize = 143;
const SYSCALL_SETGID: usize = 144;
const SYSCALL_SETREUID: usize = 145;
const SYSCALL_SETUID: usize = 146;
const SYSCALL_SETRESUID: usize = 147;
const SYSCALL_GETRESUID: usize = 148;
const SYSCALL_SETRESGID: usize = 149;
const SYSCALL_GETRESGID: usize = 150;
const SYSCALL_SETFSUID: usize = 151;
const SYSCALL_SETFSGID: usize = 152;
const SYSCALL_GETUID: usize = 174;
const SYSCALL_GETEUID: usize = 175;
const SYSCALL_GETGID: usize = 176;
const SYSCALL_GETEGID: usize = 177;
const SYSCALL_GETTID_LINUX: usize = 178;
const SYSCALL_SYSINFO: usize = 179;
const SYSCALL_DUP_LEGACY: usize = 23;
const SYSCALL_DUP: usize = 24;
const SYSCALL_OPEN: usize = 56;
const SYSCALL_CLOSE: usize = 57;
const SYSCALL_PIPE: usize = 59;
const SYSCALL_WRITEV: usize = 66;
const SYSCALL_EXIT_GROUP: usize = 94;
const SYSCALL_SET_TID_ADDRESS: usize = 96;
const SYSCALL_READ: usize = 63;
const SYSCALL_WRITE: usize = 64;
const SYSCALL_EXIT: usize = 93;
const SYSCALL_SLEEP: usize = 101;
const SYSCALL_GETITIMER: usize = 102;
const SYSCALL_SYSLOG: usize = 116;
const SYSCALL_SETITIMER: usize = 103;
pub(crate) const SYSCALL_RT_SIGRETURN: usize = 139;
const SYSCALL_CLOCK_GETTIME: usize = 113;
const SYSCALL_CLOCK_GETRES: usize = 114;
const SYSCALL_CLOCK_NANOSLEEP: usize = 115;
const SYSCALL_TIMES: usize = 153;
const SYSCALL_UNAME: usize = 160;
const SYSCALL_YIELD: usize = 124;
const SYSCALL_SCHED_SETATTR: usize = 274;
const SYSCALL_SCHED_GETATTR: usize = 275;
const SYSCALL_SCHED_SETPARAM: usize = 118;
const SYSCALL_SCHED_SETSCHEDULER: usize = 119;
const SYSCALL_SCHED_GETSCHEDULER: usize = 120;
const SYSCALL_SCHED_GETPARAM: usize = 121;
const SYSCALL_SCHED_SETAFFINITY: usize = 122;
const SYSCALL_SCHED_GETAFFINITY: usize = 123;
const SYSCALL_SCHED_PRIO_MAX: usize = 125;
const SYSCALL_SCHED_PRIO_MIN: usize = 126;
const SYSCALL_SCHED_RR_INTERVAL: usize = 127;
const SYSCALL_MLOCK: usize = 228;
const SYSCALL_MUNLOCK: usize = 229;
const SYSCALL_MLOCKALL: usize = 230;
const SYSCALL_MUNLOCKALL: usize = 231;
const SYSCALL_KILL: usize = 129;
const SYSCALL_GET_TIME: usize = 169;
const SYSCALL_BRK: usize = 214;
const SYSCALL_MUNMAP: usize = 215;
const SYSCALL_MREMAP: usize = 216;
const SYSCALL_MMAP: usize = 222;
const SYSCALL_GETPID: usize = 172;
const SYSCALL_GETPPID: usize = 173;
pub(crate) const SYSCALL_EXEC: usize = 221;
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
const SYSCALL_SCHED_GROUP: usize = 1050;

pub(crate) mod epoll;
pub(crate) mod eventfd;
pub(crate) mod fs;
pub(crate) mod futex;
pub(crate) mod lock;
mod net;
mod process;
pub mod signal;
pub(crate) mod sync;
pub(crate) mod sysvipc;
mod thread;

use fs::*;
use process::*;
use sync::*;
use thread::*;

pub static LAST_SYSCALL: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// 缺失系统调用的打印次数限制（串口很慢，高频缺失会拖死测试）
static MISSING_PRINTS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 最近 8 条系统调用（panic 时裸打印，用于定位崩溃点）
pub static LAST_SYSCALLS: [core::sync::atomic::AtomicUsize; 8] = [
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
];
pub static LAST_SYSCALL_IDX: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

pub(crate) fn restartable_syscall(id: usize, args: [usize; 6]) -> bool {
    match id {
        SYSCALL_READ | SYSCALL_WRITE | SYSCALL_READV | SYSCALL_WRITEV | SYSCALL_WAITPID
        | SYSCALL_ACCEPT | SYSCALL_ACCEPT4 | SYSCALL_RT_SIGSUSPEND => true,
        SYSCALL_PREADV2 | SYSCALL_PWRITEV2 => args[3] == usize::MAX,
        // WAIT_BITSET uses an absolute deadline. Retrying a timed WAIT would extend it.
        SYSCALL_FUTEX => match args[1] & !(128 | 256) {
            0 => args[3] == 0,
            9 => true,
            _ => false,
        },
        _ => false,
    }
}

pub fn syscall(syscall_id: usize, args: [usize; 6]) -> isize {
    #[cfg(feature = "elf_startup_stats")]
    crate::exec_stats::complete();
    // 已被 SIGKILL/SIGTERM 的进程不再服务任何系统调用（超时杀进程必死）
    crate::task::check_kill_current();
    LAST_SYSCALL.store(syscall_id, core::sync::atomic::Ordering::Relaxed);
    {
        let i = (LAST_SYSCALL_IDX.load(core::sync::atomic::Ordering::Relaxed) + 1) & 7;
        LAST_SYSCALL_IDX.store(i, core::sync::atomic::Ordering::Relaxed);
        LAST_SYSCALLS[i].store(syscall_id, core::sync::atomic::Ordering::Relaxed);
    }
    Errno::to_ret(dispatch(syscall_id, args))
}

fn dispatch(syscall_id: usize, args: [usize; 6]) -> SysResult {
    match syscall_id {
        SYSCALL_SETXATTR..=SYSCALL_FREMOVEXATTR => sys_xattr(syscall_id, args),
        SYSCALL_EVENTFD2 => eventfd::sys_eventfd2(args[0] as u32, args[1] as u32),
        SYSCALL_EPOLL_CREATE1 => epoll::create(args),
        SYSCALL_EPOLL_CTL => epoll::ctl(args),
        SYSCALL_EPOLL_PWAIT | SYSCALL_EPOLL_PWAIT2 => epoll::wait(args, syscall_id == SYSCALL_EPOLL_PWAIT2),
        SYSCALL_FLOCK => lock::sys_flock(args[0], args[1]),
        SYSCALL_MKNODAT => sys_mknodat(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3]),
        SYSCALL_LINKAT => sys_linkat(
            args[0] as isize,
            args[1] as *const u8,
            args[2] as isize,
            args[3] as *const u8,
            args[4],
        ),
        SYSCALL_FCNTL => sys_fcntl(args[0], args[1], args[2]),
        SYSCALL_UTIMENSAT => sys_utimensat(
            args[0] as isize,
            args[1] as *const u8,
            args[2] as *const u8,
            args[3],
        ),
        SYSCALL_RENAMEAT | SYSCALL_RENAMEAT2 => sys_renameat(
            args[0] as isize, args[1] as *const u8, args[2] as isize, args[3] as *const u8,
            if syscall_id == SYSCALL_RENAMEAT2 { args[4] } else { 0 },
        ),
        SYSCALL_STATFS => sys_statfs(args[0] as *const u8, args[1] as *mut u8),
        SYSCALL_FSTATFS => sys_fstatfs(args[0], args[1] as *mut u8),
        SYSCALL_FTRUNCATE => sys_ftruncate(args[0], args[1] as isize),
        SYSCALL_TRUNCATE => sys_truncate(args[0] as *const u8, args[1] as isize),
        SYSCALL_FALLOCATE => sys_fallocate(args[0], args[1] as u32, args[2] as isize, args[3] as isize),
        SYSCALL_IOCTL => sys_ioctl(args[0], args[1], args[2]),
        SYSCALL_LSEEK => sys_lseek(args[0], args[1] as isize, args[2]),
        SYSCALL_FUTEX => futex::sys_futex(args),
        SYSCALL_CLONE3 => sys_clone3(args[0] as *const u8, args[1]),
        SYSCALL_CLONE => {
            let (tls, child_tid) = if crate::arch::CLONE_CHILD_TID_FIRST {
                (args[4], args[3])
            } else {
                (args[3], args[4])
            };
            sys_clone_thread(args[0], args[1], args[2], tls, child_tid)
        }
        SYSCALL_READV => sys_readv(args[0], args[1] as *const u8, args[2]),
        SYSCALL_PREAD64 | SYSCALL_PWRITE64 => sys_positioned_io(
            args, syscall_id == SYSCALL_PWRITE64, false, false,
        ),
        SYSCALL_PREADV | SYSCALL_PWRITEV | SYSCALL_PREADV2 | SYSCALL_PWRITEV2 => sys_positioned_io(
            args, matches!(syscall_id, SYSCALL_PWRITEV | SYSCALL_PWRITEV2),
            true, matches!(syscall_id, SYSCALL_PREADV2 | SYSCALL_PWRITEV2),
        ),
        SYSCALL_PSELECT6 => sys_pselect6(
            args[0],
            args[1] as *mut u8,
            args[2] as *mut u8,
            args[3] as *mut u8,
            args[4] as *const u8,
            args[5],
        ),
        SYSCALL_PPOLL => sys_ppoll(args),
        SYSCALL_SIGNALFD4 => eventfd::sys_signalfd4(args[0] as isize, args[1], args[2], args[3] as u32),
        SYSCALL_VMSPLICE => sys_vmsplice(args[0], args[1] as *const u8, args[2], args[3] as u32),
        SYSCALL_SPLICE => sys_splice(
            args[0],
            args[1] as *mut i64,
            args[2],
            args[3] as *mut i64,
            args[4],
            args[5] as u32,
        ),
        SYSCALL_TEE => sys_tee(args[0], args[1], args[2], args[3] as u32),
        SYSCALL_SYNC_FILE_RANGE => sys_sync_file_range(args[0], args[1] as i64, args[2] as i64, args[3] as u32),
        SYSCALL_TIMERFD_CREATE => eventfd::sys_timerfd_create(args[0] as i32, args[1] as u32),
        SYSCALL_TIMERFD_SETTIME => eventfd::sys_timerfd_settime(args[0], args[1] as u32, args[2], args[3]),
        SYSCALL_TIMERFD_GETTIME => eventfd::sys_timerfd_gettime(args[0], args[1]),
        SYSCALL_ACCT => if crate::task::current_process().inner_exclusive_access().euid != 0 { Err(Errno::EPERM) } else { Err(Errno::ENOSYS) },
        SYSCALL_WAITID => sys_waitid(args[0], args[1], args[2], args[3], args[4]),
        SYSCALL_MSGGET => sysvipc::sys_msgget(args[0] as i32, args[1]),
        SYSCALL_MSGCTL => sysvipc::sys_msgctl(args[0] as i32, args[1] as i32, args[2]),
        SYSCALL_MSGRCV => sysvipc::sys_msgrcv(args[0] as i32, args[1], args[2], args[3] as isize, args[4]),
        SYSCALL_MSGSND => sysvipc::sys_msgsnd(args[0] as i32, args[1], args[2], args[3]),
        SYSCALL_SEMGET => sysvipc::sys_semget(args[0] as i32, args[1] as i32, args[2]),
        SYSCALL_SEMCTL => sysvipc::sys_semctl(args[0] as i32, args[1] as i32, args[2] as i32, args[3]),
        SYSCALL_SEMTIMEDOP => sysvipc::sys_semtimedop(args[0] as i32, args[1], args[2], args[3]),
        SYSCALL_SEMOP => sysvipc::sys_semtimedop(args[0] as i32, args[1], args[2], 0),
        SYSCALL_SHMGET => sysvipc::sys_shmget(args[0] as i32, args[1], args[2]),
        SYSCALL_SHMCTL => sysvipc::sys_shmctl(args[0] as i32, args[1] as i32, args[2]),
        SYSCALL_SHMAT => sysvipc::sys_shmat(args[0] as i32, args[1], args[2]),
        SYSCALL_SHMDT => sysvipc::sys_shmdt(args[0]),
        SYSCALL_FADVISE64 => sys_fadvise64(args[0], args[1] as i64, args[2] as i64, args[3]),
        SYSCALL_MINCORE => sys_mincore(args[0], args[1], args[2] as *mut u8),
        SYSCALL_GET_MEMPOLICY | 171 | 266 => Err(Errno::ENOSYS),
        SYSCALL_MEMFD_CREATE => eventfd::sys_memfd_create(args[0] as *const u8, args[1] as u32),
        SYSCALL_EXECVEAT => sys_execveat(
            args[0] as isize,
            args[1] as *const u8,
            args[2] as *const usize,
            args[3] as *const usize,
            args[4],
        ),
        SYSCALL_COPY_FILE_RANGE => sys_copy_file_range(
            args[0],
            args[1] as *mut i64,
            args[2],
            args[3] as *mut i64,
            args[4],
            args[5] as u32,
        ),
        SYSCALL_CLOSE_RANGE => sys_close_range(args[0] as u32, args[1] as u32, args[2] as u32),
        SYSCALL_SOCKET => net::socket(args),
        SYSCALL_SOCKETPAIR => net::socketpair(args),
        SYSCALL_BIND => net::bind(args),
        SYSCALL_LISTEN => net::listen(args),
        SYSCALL_ACCEPT => net::accept([args[0], args[1], args[2], 0, 0, 0]),
        SYSCALL_ACCEPT4 => net::accept(args),
        SYSCALL_CONNECT => net::connect(args),
        SYSCALL_GETSOCKNAME => net::get_name(args, false),
        SYSCALL_GETPEERNAME => net::get_name(args, true),
        SYSCALL_SENDTO => net::send_to(args),
        SYSCALL_RECVFROM => net::receive_from(args),
        SYSCALL_SETSOCKOPT => net::set_option(args),
        SYSCALL_GETSOCKOPT => net::get_option(args),
        SYSCALL_SHUTDOWN => net::shutdown(args),
        SYSCALL_MADVISE => sys_madvise(args[0], args[1], args[2] as i32),
        SYSCALL_CAPGET => sys_capget(args[0] as *mut u32, args[1] as *mut u32),
        SYSCALL_CAPSET => sys_capset(args[0] as *mut u32, args[1] as *const u32),
        SYSCALL_PERSONALITY => {
            let p = args[0] as u32;
            if p == u32::MAX || (p & 0xff) == 0 || (p & 0xff) == 8 { Ok(0) } else { Err(Errno::EINVAL) }
        }
        SYSCALL_SET_ROBUST_LIST => futex::sys_set_robust_list(args[0], args[1]),
        SYSCALL_SIGALTSTACK => signal::sys_sigaltstack(args[0], args[1]),
        SYSCALL_GET_ROBUST_LIST => futex::sys_get_robust_list(args[0] as i32, args[1], args[2]),
        SYSCALL_REBOOT => if crate::task::current_process().inner_exclusive_access().euid != 0 { Err(Errno::EPERM) } else { Err(Errno::EINVAL) },
        SYSCALL_SETHOSTNAME => sys_sethostname(args[0] as *const u8, args[1]),
        SYSCALL_SETDOMAINNAME => sys_setdomainname(args[0] as *const u8, args[1]),
        SYSCALL_GETRUSAGE => sys_getrusage(args[0] as i32, args[1] as *mut u8),
        SYSCALL_GETRANDOM => sys_getrandom(args[0] as *mut u8, args[1], args[2] as u32),
        SYSCALL_MPROTECT => sys_mprotect(args[0], args[1], args[2]),
        SYSCALL_MSYNC => sys_msync(args[0], args[1], args[2]),
        SYSCALL_RT_SIGTIMEDWAIT => sys_rt_sigtimedwait(
            args[0] as *const u8,
            args[1] as *mut u8,
            args[2] as *const u8,
            args[3],
        ),
        SYSCALL_GETRLIMIT => sys_getrlimit(args[0], args[1] as *mut u8),
        SYSCALL_SETRLIMIT => sys_setrlimit(args[0], args[1] as *const u8),
        SYSCALL_PRLIMIT64 => {
            sys_prlimit64(args[0] as i32, args[1], args[2] as *const u8, args[3] as *mut u8)
        }
        SYSCALL_GETCPU => {
            let token = crate::task::current_user_token();
            let cpu = args[0] as *mut u32;
            let node = args[1] as *mut u32;
            let cpu = cpu.is_null()
                || crate::mm::try_write_user(token, cpu, crate::arch::hart_id() as u32).is_some();
            let node = node.is_null()
                || crate::mm::try_write_user(token, node, 0u32).is_some();
            if cpu && node { Ok(0) } else { Err(Errno::EFAULT) }
        }
        SYSCALL_UMASK => sys_umask(args[0] as u32),
        SYSCALL_PRCTL => sys_prctl(args[0], args[1], args[2], args[3], args[4]),
        SYSCALL_FCHMOD => sys_fchmod(args[0], args[1] as u32),
        SYSCALL_FCHMODAT => sys_fchmodat(args[0] as isize, args[1] as *const u8, args[2] as u32, 0),
        SYSCALL_FCHMODAT2 => sys_fchmodat(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3]),
        SYSCALL_FCHOWN => sys_fchown(args[0], args[1] as u32, args[2] as u32),
        SYSCALL_FCHOWNAT => sys_fchownat(
            args[0] as isize,
            args[1] as *const u8,
            args[2] as u32,
            args[3] as u32,
            args[4],
        ),
        SYSCALL_FACCESSAT | SYSCALL_FACCESSAT2 => sys_faccessat(
            args[0] as isize,
            args[1] as *const u8,
            args[2],
            if syscall_id == SYSCALL_FACCESSAT2 { args[3] } else { 0 },
        ),
        SYSCALL_SETSID => sys_setsid(),
        SYSCALL_SETPGID => sys_setpgid(args[0] as i32, args[1] as i32),
        SYSCALL_GETPGID => sys_getpgid(args[0] as i32),
        SYSCALL_GETSID => sys_getsid(args[0] as i32),
        SYSCALL_TKILL => signal::sys_thread_kill(None, args[0] as i32, args[1] as u32),
        SYSCALL_TGKILL => signal::sys_thread_kill(Some(args[0] as i32), args[1] as i32, args[2] as u32),
        SYSCALL_RT_TGSIGQUEUEINFO => Err(Errno::ENOSYS), // Queued siginfo delivery is not supported.
        SYSCALL_SENDFILE => sys_sendfile(args[0], args[1], args[2] as *mut i64, args[3]),
        SYSCALL_NEWFSTATAT => sys_newfstatat(
            args[0] as isize,
            args[1] as *const u8,
            args[2] as *mut u8,
            args[3],
        ),
        SYSCALL_STATX => sys_statx(
            args[0] as isize, args[1] as *const u8, args[2], args[3] as u32, args[4] as *mut u8,
        ),
        SYSCALL_SYNC => crate::fs::sync_mounts().map(|()| 0),
        SYSCALL_FSYNC | SYSCALL_FDATASYNC | SYSCALL_SYNCFS => {
            sys_fsync(args[0], syscall_id == SYSCALL_SYNCFS)
        }
        SYSCALL_SIGACTION => signal::sys_rt_sigaction(args[0], args[1], args[2], args[3]),
        SYSCALL_SIGPROCMASK => signal::sys_rt_sigprocmask(args[0], args[1], args[2], args[3]),
        SYSCALL_RT_SIGPENDING => signal::sys_rt_sigpending(args[0], args[1]),
        SYSCALL_RT_SIGSUSPEND => signal::sys_rt_sigsuspend(args[0], args[1]),
        SYSCALL_GETPRIORITY => sys_getpriority(args[0], args[1] as i32),
        SYSCALL_SETPRIORITY => sys_setpriority(args[0], args[1] as i32, args[2] as i32),
        SYSCALL_SETREGID => sys_setregid(args[0] as u32, args[1] as u32),
        SYSCALL_SETGID => sys_setgid(args[0] as u32),
        SYSCALL_SETREUID => sys_setreuid(args[0] as u32, args[1] as u32),
        SYSCALL_SETUID => sys_setuid(args[0] as u32),
        SYSCALL_SETRESUID => sys_setresuid(args[0] as u32, args[1] as u32, args[2] as u32),
        SYSCALL_GETRESUID => sys_getresuid(args[0] as *mut u32, args[1] as *mut u32, args[2] as *mut u32),
        SYSCALL_SETRESGID => sys_setresgid(args[0] as u32, args[1] as u32, args[2] as u32),
        SYSCALL_GETRESGID => sys_getresgid(args[0] as *mut u32, args[1] as *mut u32, args[2] as *mut u32),
        SYSCALL_SETFSUID => sys_setfsuid(args[0] as u32),
        SYSCALL_SETFSGID => sys_setfsgid(args[0] as u32),
        SYSCALL_GETGROUPS => sys_getgroups(args[0] as isize, args[1] as *mut u32),
        SYSCALL_SETGROUPS => sys_setgroups(args[0], args[1] as *const u32),
        SYSCALL_GETUID => sys_getuid(),
        SYSCALL_GETEUID => sys_geteuid(),
        SYSCALL_GETGID => sys_getgid(),
        SYSCALL_GETEGID => sys_getegid(),
        SYSCALL_GETTID_LINUX => Ok(crate::task::current_task().unwrap().linux_tid()),
        SYSCALL_SYSINFO => sys_sysinfo(args[0] as *mut u8),
        SYSCALL_DUP_LEGACY => sys_dup(args[0]),
        SYSCALL_DUP => sys_dup3(args[0], args[1], args[2] as u32),
        SYSCALL_GETCWD => sys_getcwd(args[0] as *mut u8, args[1]),
        SYSCALL_MOUNT => sys_mount(
            args[0] as *const u8,
            args[1] as *const u8,
            args[2] as *const u8,
            args[3],
        ),
        SYSCALL_UMOUNT2 => sys_umount2(args[0] as *const u8, args[1]),
        SYSCALL_GETDENTS64 => sys_getdents64(args[0], args[1] as *mut u8, args[2]),
        SYSCALL_MKDIRAT => sys_mkdirat(args[0] as isize, args[1] as *const u8, args[2] as u32),
        SYSCALL_UNLINKAT => sys_unlinkat(args[0] as isize, args[1] as *const u8, args[2]),
        SYSCALL_SYMLINKAT => sys_symlinkat(args[0] as *const u8, args[1] as isize, args[2] as *const u8),
        SYSCALL_READLINKAT => sys_readlinkat(args[0] as isize, args[1] as *const u8, args[2] as *mut u8, args[3]),
        SYSCALL_CHDIR => sys_chdir(args[0] as *const u8),
        SYSCALL_FCHDIR => sys_fchdir(args[0]),
        SYSCALL_CHROOT => sys_chroot(args[0] as *const u8),
        SYSCALL_FSTAT => sys_fstat(args[0], args[1] as *mut u8),
        SYSCALL_OPEN => sys_openat(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3] as u32),
        SYSCALL_CLOSE => sys_close(args[0]),
        SYSCALL_PIPE => sys_pipe(args[0] as *mut usize, args[1] as u32),
        SYSCALL_READ => sys_read(args[0], args[1] as *const u8, args[2]),
        SYSCALL_WRITEV => sys_writev(args[0], args[1] as *const u8, args[2]),
        SYSCALL_WRITE => sys_write(args[0], args[1] as *const u8, args[2]),
        SYSCALL_EXIT => sys_exit(args[0] as i32),
        SYSCALL_EXIT_GROUP => sys_exit_group(args[0] as i32),
        SYSCALL_SET_TID_ADDRESS => sys_set_tid_address(args[0]),
        SYSCALL_SLEEP => sys_nanosleep(args[0], args[1]),
        SYSCALL_GETITIMER => signal::sys_getitimer(args[0], args[1] as *mut u8),
        SYSCALL_SYSLOG => Ok(0),
        SYSCALL_SETITIMER => signal::sys_setitimer(args[0], args[1] as *const u8, args[2] as *mut u8),
        SYSCALL_RT_SIGRETURN => signal::sys_rt_sigreturn(),
        SYSCALL_CLOCK_SETTIME => sys_clock_settime(args[0] as i32, args[1] as *const u8),
        SYSCALL_CLOCK_GETTIME => sys_clock_gettime(args[0] as i32, args[1] as *mut u8),
        SYSCALL_CLOCK_GETRES => sys_clock_getres(args[0] as i32, args[1] as *mut u8),
        SYSCALL_CLOCK_NANOSLEEP => sys_clock_nanosleep(args[0] as i32, args[1], args[2] as *const u8, args[3]),
        SYSCALL_TIMES => sys_times(args[0] as *mut u8),
        SYSCALL_UNAME => sys_uname(args[0] as *mut u8),
        SYSCALL_YIELD => sys_yield(),
        SYSCALL_KILL => sys_kill(args[0], args[1] as u32),
        SYSCALL_SCHED_SETATTR => sys_sched_setattr(args[0] as i32, args[1] as *mut u8, args[2] as u32),
        SYSCALL_SCHED_GETATTR => sys_sched_getattr(args[0] as i32, args[1] as *mut u8, args[2] as u32, args[3] as u32),
        SYSCALL_SCHED_SETPARAM => sys_sched_setparam(args[0] as i32, args[1] as *const u8),
        SYSCALL_SCHED_SETSCHEDULER => sys_sched_setscheduler(args[0] as i32, args[1] as i32, args[2] as *const u8),
        SYSCALL_SCHED_GETSCHEDULER => sys_sched_getscheduler(args[0] as i32),
        SYSCALL_SCHED_SETAFFINITY => sys_sched_setaffinity(args[0] as i32, args[1], args[2] as *const u8),
        SYSCALL_SCHED_GETAFFINITY => sys_sched_getaffinity(args[0] as i32, args[1], args[2] as *mut u8),
        SYSCALL_SCHED_GETPARAM => sys_sched_getparam(args[0] as i32, args[1] as *mut u8),
        SYSCALL_SCHED_PRIO_MAX => sys_sched_get_priority_max(args[0] as i32),
        SYSCALL_SCHED_PRIO_MIN => sys_sched_get_priority_min(args[0] as i32),
        SYSCALL_SCHED_RR_INTERVAL => sys_sched_rr_get_interval(args[0] as i32, args[1] as *mut u8),
        SYSCALL_MLOCK => sys_mlock2(args[0], args[1], 0),
        SYSCALL_MLOCK2 => sys_mlock2(args[0], args[1], args[2] as u32),
        SYSCALL_MUNLOCK => sys_munlock(args[0], args[1]),
        SYSCALL_MLOCKALL => sys_mlockall(args[0] as u32),
        SYSCALL_MUNLOCKALL => sys_munlockall(),
        SYSCALL_GET_TIME => sys_gettimeofday(args[0] as *mut u8, args[1] as *mut u8),
        SYSCALL_BRK => sys_brk(args[0]),
        SYSCALL_MMAP => sys_mmap(args[0], args[1], args[2], args[3], args[4], args[5]),
        SYSCALL_MUNMAP => sys_munmap(args[0], args[1]),
        SYSCALL_MREMAP => sys_mremap(args[0], args[1], args[2], args[3], args[4]),
        SYSCALL_GETPID => sys_getpid(),
        SYSCALL_GETPPID => sys_getppid(),
        SYSCALL_EXEC => {
            let path = args[0] as *const u8;
            let load = || sys_exec(path, args[1] as *const usize, args[2] as *const usize);
            #[cfg(feature = "elf_startup_stats")]
            return crate::exec_stats::measure(path, load);
            #[cfg(not(feature = "elf_startup_stats"))]
            load()
        }
        SYSCALL_WAITPID => sys_waitpid(args[0] as isize, args[1] as *mut i32, args[2], args[3]),
        #[cfg(feature = "process_probe")]
        1099 => crate::task::probe::control(args[0], args[1]),
        SYSCALL_THREAD_CREATE => sys_thread_create(args[0], args[1]),
        SYSCALL_GETTID => sys_gettid(),
        SYSCALL_WAITTID => Ok(sys_waittid(args[0]) as isize as usize),
        SYSCALL_MUTEX_CREATE => sys_mutex_create(args[0] == 1),
        SYSCALL_MUTEX_LOCK => sys_mutex_lock(args[0]),
        SYSCALL_MUTEX_UNLOCK => sys_mutex_unlock(args[0]),
        SYSCALL_SEMAPHORE_CREATE => sys_semaphore_create(args[0]),
        SYSCALL_SEMAPHORE_UP => sys_semaphore_up(args[0]),
        SYSCALL_SEMAPHORE_DOWN => sys_semaphore_down(args[0]),
        SYSCALL_CONDVAR_CREATE => sys_condvar_create(args[0]),
        SYSCALL_CONDVAR_SIGNAL => sys_condvar_signal(args[0]),
        SYSCALL_CONDVAR_WAIT => sys_condvar_wait(args[0], args[1]),
        SYSCALL_SCHED_GROUP => sys_sched_group(args[0], args[1], args[2]),
        _ => {
            // 串口 115200 波特下每行约 6ms，高频缺失会拖慢测试，只打印前 40 条
            let n = MISSING_PRINTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if n < 40 {
                println!(
                    "[kernel] unsupported syscall {} (args [{:#x}, {:#x}, {:#x}]) -> ENOSYS",
                    syscall_id, args[0], args[1], args[2]
                );
            }
            Err(Errno::ENOSYS)
        }
    }
}
