//! Check the exit notification and wait class, not just the child return value.
use super::{clone3, spawn, spawn_clone3, syscall, wait_events::waitid};
use user_lib::{close, exec, exit, fork, pipe, read, sleep, write};

const CLONE_VM: usize = 0x100;
const CLONE_FILES: usize = 0x400;
const CLONE_SIGHAND: usize = 0x800;
const CLONE_THREAD: usize = 0x10000;
const SIGUSR1: usize = 10;
const SIGCHLD: usize = 17;
const SIGRTMAX: usize = 64;
const WNOHANG: usize = 1;
const WEXITED: usize = 4;
const WNOWAIT: usize = 0x0100_0000;
const WALL: usize = 0x4000_0000;
const WCLONE: usize = 0x8000_0000;
const ECHILD: isize = -10;
const EAGAIN: isize = -11;
const EINVAL: isize = -22;

fn wait4(pid: isize, status: &mut i32, options: usize) -> isize {
    syscall(260, [pid as usize, status as *mut i32 as usize, options, 0])
}

fn args(flags: usize, signal: u64) -> [u64; 11] {
    let mut args = [0; 11];
    args[0] = flags as u64;
    args[4] = signal;
    args
}

fn set_mask(mask: &u64) -> u64 {
    let mut previous = 0u64;
    assert_eq!(syscall(135, [2, mask as *const u64 as usize, &mut previous as *mut u64 as usize, 8]), 0);
    previous
}

fn take_signal(mask: &u64, info: &mut [u8; 128]) -> isize {
    let timeout = [0i64; 2];
    syscall(137, [mask as *const u64 as usize, info.as_mut_ptr() as usize, timeout.as_ptr() as usize, 8])
}

fn check_child(pid: isize, signal: usize, mask: &u64) {
    if pid == 0 {
        exit(42);
    }
    assert!(pid > 0);
    let selection = if signal == SIGCHLD { 0 } else { WCLONE };
    let mut status = -1;
    let mut info = [0u8; 128];
    assert_eq!(wait4(pid, &mut status, (selection ^ WCLONE) | WNOHANG), ECHILD,
        "wrong wait4 child class for requested signal {}", signal);
    assert_eq!(status, -1);
    assert_eq!(waitid(1, pid as usize, &mut info, selection | WEXITED | WNOWAIT, 0), 0);
    super::wait_events::check_info(&info, pid, 1, 42);
    assert_eq!(wait4(pid, &mut status, selection), pid);
    assert_eq!(status, 42 << 8);
    assert_eq!(wait4(pid, &mut status, WALL | WNOHANG), ECHILD);

    if signal != 0 {
        assert_eq!(take_signal(mask, &mut info), signal as isize);
        let field = |i| i32::from_ne_bytes([info[i], info[i + 1], info[i + 2], info[i + 3]]);
        assert_eq!((field(0), field(8), field(16), field(24)), (signal as i32, 1, pid as i32, 42));
    }
    // Zero means no delivery. Otherwise the selected signal was the only one.
    assert_eq!(take_signal(mask, &mut info), EAGAIN);
}

extern "C" fn unexpected(_: usize) -> ! {
    exit(91);
}

fn check_validation() {
    const EOPNOTSUPP: isize = -95;
    const NEWNS: usize = 0x20000;
    const NEWIPC: usize = 0x0800_0000;
    const NEWUSER: usize = 0x1000_0000;
    const NEWPID: usize = 0x2000_0000;
    const PIDFD: usize = 0x1000;
    const PARENT: usize = 0x8000;
    const FS: usize = 0x200;
    const SYSVSEM: usize = 0x40000;
    for flag in [NEWNS, NEWIPC, NEWUSER, NEWPID, PARENT, SYSVSEM] {
        assert_eq!(syscall(220, [flag, 0, 0, 0]), EOPNOTSUPP);
        assert_eq!(clone3(&args(flag, 0)), EOPNOTSUPP);
    }
    for flags in [NEWNS | FS, NEWUSER | FS, NEWIPC | SYSVSEM, NEWPID | PARENT, 1 << 40] {
        assert_eq!(syscall(220, [flags, 0, 0, 0]), EINVAL);
        assert_eq!(clone3(&args(flags, 0)), EINVAL);
    }
    assert_eq!(syscall(220, [PIDFD | 0x100000, 0, 0, 0]), EINVAL);
    assert_eq!(clone3(&args(PIDFD, 0)), -14);
    assert_eq!(syscall(220, [SIGCHLD, usize::MAX, 0, 0]), EINVAL);
    let mut bad_tid = args(0x1000000, SIGCHLD as u64);
    bad_tid[2] = 1;
    assert_eq!(clone3(&bad_tid), -14);
    for invalid in [65, 255] {
        assert_eq!(syscall(220, [invalid, 0, 0, 0]), EINVAL);
        assert_eq!(clone3(&args(0, invalid as u64)), EINVAL);
    }
    assert_eq!(clone3(&args(0, u64::MAX)), EINVAL);
    let thread = CLONE_VM | CLONE_SIGHAND | CLONE_THREAD;
    assert_eq!(spawn(thread | SIGCHLD, 0, unexpected, 0), EINVAL);
    assert_eq!(spawn_clone3(&mut args(thread, SIGCHLD as u64), 0, unexpected, 0), EINVAL);
    let mut untouched = -1;
    assert_eq!(wait4(-1, &mut untouched, WALL | WNOHANG), ECHILD);
    assert_eq!(untouched, -1);
    println!("clone-exit-validation-abi-ok");
}

const ELF: &str = "/process_fork_abi\0";
const GATE: usize = 57;

pub(super) fn new_image() -> ! {
    // The parent releases us only after its clone-class wait has returned.
    assert_eq!(read(GATE, &mut [0]), 1);
    exit(42);
}

fn check_exec(mask: &u64) {
    let failed = clone3(&args(0, SIGUSR1 as u64));
    if failed == 0 {
        assert_eq!(exec("/bad-exec-image\0", &[ELF.as_ptr(), core::ptr::null()]), -8);
        exit(42);
    }
    check_child(failed, SIGUSR1, mask);

    for signal in [0, SIGUSR1] {
        let mut fds = [-1; 2];
        assert_eq!(pipe(&mut fds), 0);
        let [input, output] = [fds[0] as usize, fds[1] as usize];
        let pid = if signal == 0 { syscall(220, [0; 4]) } else { clone3(&args(0, signal as u64)) };
        if pid == 0 {
            assert_eq!(close(output), 0);
            assert_eq!(syscall(24, [input, GATE, 0, 0]), GATE as isize);
            assert_eq!(read(input, &mut [0]), 1);
            sleep(30);
            let argv = [ELF.as_ptr(), b"clone-new-image\0".as_ptr(), core::ptr::null()];
            panic!("exec returned {}", exec(ELF, &argv));
        }
        assert!(pid > 0);
        assert_eq!(close(input), 0);
        let mut status = -1;
        assert_eq!(wait4(pid, &mut status, WNOHANG), ECHILD);
        assert_eq!(wait4(pid, &mut status, WNOHANG | WCLONE), 0);
        assert_eq!(write(output, &[1]), 1);
        if signal == 0 {
            // Bounded negative control on kernels that retain the old class.
            let end = user_lib::get_monotonic_ms() + super::STATE_TIMEOUT_MS;
            while wait4(pid, &mut status, WNOHANG | WCLONE) == 0 {
                assert!(user_lib::get_monotonic_ms() < end, "exec retained clone wait class");
                sleep(2);
            }
        }
        assert_eq!(wait4(pid, &mut status, WCLONE), ECHILD);
        assert_eq!(wait4(pid, &mut status, WNOHANG), 0);
        assert_eq!(status, -1);
        assert_eq!(write(output, &[2]), 1);
        assert_eq!(close(output), 0);
        check_child(pid, SIGCHLD, mask);
    }
    println!("clone-exec-wait-class-ok");
}

pub(super) fn run() {
    let mask = (1u64 << (SIGUSR1 - 1)) | (1u64 << (SIGCHLD - 1)) | (1u64 << (SIGRTMAX - 1));
    let previous = set_mask(&mask);
    check_child(fork(), SIGCHLD, &mask);
    for flags in [0, CLONE_FILES] {
        for signal in [0, SIGUSR1, SIGCHLD, SIGRTMAX] {
            check_child(syscall(220, [flags | signal, 0, 0, 0]), signal, &mask);
            check_child(clone3(&args(flags, signal as u64)), signal, &mask);
        }
    }
    check_exec(&mask);
    set_mask(&previous);
    println!("clone-exit-signal-abi-ok");
    check_validation();
}
