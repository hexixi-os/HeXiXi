//! SIGCHLD policy and parent/adoption races through the raw Linux ABI.
use super::{clone3, syscall, wait_events::{check_info, waitid}, wait_usage};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use user_lib::{close, exit, fork, get_monotonic_ms, getpid, pipe, read, sleep, thread_create, waittid, write, yield_};

const SIGCHLD: usize = 17;
const SIGUSR1: usize = 10;
const IGNORE: usize = 1;
const NOCLDWAIT: usize = 2;
const SIGINFO: usize = 4;
const WSTOPPED: usize = 2;
const WEXITED: usize = 4;
const WNOWAIT: usize = 0x0100_0000;
const WCLONE: usize = 0x8000_0000;
const ECHILD: isize = -10;
const ESRCH: isize = -3;

fn set_action(signal: usize, handler: usize, flags: usize) {
    let action = [handler, flags, 0];
    assert_eq!(syscall(134, [signal, action.as_ptr() as usize, 0, 8]), 0);
}

fn wait4(pid: isize, status: &mut i32, options: usize) -> isize {
    syscall(260, [pid as usize, status as *mut i32 as usize, options, 0])
}

fn kill0(pid: isize) -> isize {
    syscall(129, [pid as usize, 0, 0, 0])
}

fn no_exit(pid: isize) {
    let mut status = -1;
    assert_eq!(wait4(pid, &mut status, 0), ECHILD, "unexpected waitable exit for {}", pid);
    assert_eq!(status, -1);
}

fn child(exit_code: i32) -> isize {
    let pid = fork();
    if pid == 0 {
        exit(exit_code);
    }
    assert!(pid > 0);
    pid
}

fn check_ignore() {
    set_action(SIGCHLD, 0, 0);
    let existing = child(35);
    let mut info = [0u8; 128];
    assert_eq!(waitid(1, existing as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
    check_info(&info, existing, 1, 35);
    set_action(SIGCHLD, IGNORE, 0);
    let pid = child(36);
    no_exit(pid);
    assert_eq!(kill0(pid), ESRCH);
    assert_eq!(waitid(1, pid as usize, &mut info, WEXITED, 0), ECHILD);
    let mut status = -1;
    // Changing disposition doesn't reap an already published zombie.
    assert_eq!(wait4(existing, &mut status, 0), existing);
    assert_eq!(status, 35 << 8);
    set_action(SIGUSR1, IGNORE, 0);
    for signal in [0, SIGUSR1] {
        for use_clone3 in [false, true] {
            let pid = if use_clone3 {
                let mut args = [0u64; 11];
                args[4] = signal as u64;
                clone3(&args)
            } else {
                syscall(220, [signal, 0, 0, 0])
            };
            if pid == 0 {
                exit(37);
            }
            assert!(pid > 0);
            no_exit(pid); // ordinary wait must not select this clone child
            assert_eq!(wait4(pid, &mut status, WCLONE), pid);
            assert_eq!(status, 37 << 8);
        }
    }
    set_action(SIGUSR1, 0, 0);
    println!("wait-reap-ignore-and-clone-ok");
}

static DELIVERED: AtomicI32 = AtomicI32::new(0);
extern "C" fn handler(signo: usize, info: *const [u8; 128], _: usize) {
    assert_eq!(signo, SIGCHLD);
    let info = unsafe { &*info };
    let pid = i32::from_ne_bytes([info[16], info[17], info[18], info[19]]);
    check_info(info, pid as isize, 1, 38);
    DELIVERED.store(pid, Ordering::Release);
}

fn check_nocldwait() {
    set_action(SIGCHLD, handler as *const () as usize, NOCLDWAIT | SIGINFO);
    let before = wait_usage::usage(-1);
    let pid = fork();
    if pid == 0 {
        wait_usage::burn();
        exit(38);
    }
    assert!(pid > 0);
    no_exit(pid);
    assert_eq!(kill0(pid), ESRCH);
    assert_eq!(DELIVERED.load(Ordering::Acquire), pid as i32);
    assert_eq!(wait_usage::usage(-1), before, "automatic reap charged RUSAGE_CHILDREN");
    set_action(SIGCHLD, 0, NOCLDWAIT);
    let pid = child(39);
    no_exit(pid);
    assert_eq!(kill0(pid), ESRCH);
    println!("wait-reap-nocldwait-signal-usage-ok");
}

static READY: AtomicU32 = AtomicU32::new(0);
extern "C" fn wait4_worker(pid: usize) -> ! {
    READY.fetch_add(1, Ordering::Release);
    no_exit(pid as isize);
    exit(0);
}

extern "C" fn waitid_worker(pid: usize) -> ! {
    let mut info = [0xabu8; 128];
    READY.fetch_add(1, Ordering::Release);
    assert_eq!(waitid(1, pid, &mut info, WEXITED, 0), ECHILD);
    assert_eq!(info, [0xabu8; 128]);
    exit(0);
}

fn check_concurrent_waiters() {
    set_action(SIGCHLD, IGNORE, 0);
    let [input, output] = make_pipe();
    let pid = fork();
    if pid == 0 {
        assert_eq!(close(output), 0);
        let mut byte = [0];
        assert_eq!(read(input, &mut byte), 1);
        exit(0);
    }
    assert!(pid > 0);
    assert_eq!(close(input), 0);
    let a = thread_create(wait4_worker as *const () as usize, pid as usize);
    let b = thread_create(waitid_worker as *const () as usize, pid as usize);
    assert!(a > 0 && b > 0);
    let deadline = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
    while READY.load(Ordering::Acquire) != 2 {
        assert!(get_monotonic_ms() < deadline);
        yield_();
    }
    // The child cannot exit until both waiters have had a chance to park.
    sleep(50);
    assert_eq!(write(output, &[1]), 1);
    assert_eq!(close(output), 0);
    assert_eq!(waittid(a as usize), 0);
    assert_eq!(waittid(b as usize), 0);
    assert_eq!(kill0(pid), ESRCH);
    set_action(SIGCHLD, 0, 0);
    println!("wait-reap-concurrent-waiters-ok");
}

extern "C" fn stop_waiter(pid: usize) -> ! {
    let mut status = -1;
    READY.store(1, Ordering::Release);
    let result = wait4(pid as isize, &mut status, WSTOPPED);
    if result == pid as isize {
        assert_eq!(status, (19 << 8) | 0x7f);
    } else {
        assert_eq!(result, ECHILD);
        assert_eq!(status, -1);
    }
    exit(0);
}

fn check_stop_race() {
    set_action(SIGCHLD, IGNORE, 0);
    for _ in 0..16 {
        let pid = fork();
        if pid == 0 {
            loop { yield_(); }
        }
        assert!(pid > 0);
        assert_eq!(syscall(129, [pid as usize, 19, 0, 0]), 0); // SIGSTOP
        READY.store(0, Ordering::Relaxed);
        let tid = thread_create(stop_waiter as *const () as usize, pid as usize);
        assert!(tid > 0);
        let deadline = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
        while READY.load(Ordering::Acquire) == 0 {
            assert!(get_monotonic_ms() < deadline);
            yield_();
        }
        // The old stop report can race with SIGKILL and removal of the
        // relation during copyout, but an exit report must never escape.
        assert_eq!(syscall(129, [pid as usize, 9, 0, 0]), 0);
        no_exit(pid);
        assert_eq!(waittid(tid as usize), 0);
        assert_eq!(kill0(pid), ESRCH);
    }
    set_action(SIGCHLD, 0, 0);
    println!("wait-reap-stop-race-ok");
}

fn make_pipe() -> [usize; 2] {
    let mut fds = [-1i32; 2];
    assert_eq!(pipe(&mut fds), 0);
    [fds[0] as usize, fds[1] as usize]
}

pub(super) fn run() {
    check_ignore();
    check_nocldwait();
    check_concurrent_waiters();
    check_stop_race();
}

/// Boot the test program itself as PID 0 to control the reaper disposition.
pub(super) fn run_as_init() {
    set_action(SIGCHLD, IGNORE, 0);
    for case in 0..18 {
        let [input, output] = make_pipe();
        // Exit signal 0 makes the intermediate parent waitable even under
        // SIG_IGN; the absence checks below are specifically about adoption.
        let parent = clone3(&[0; 11]);
        if parent == 0 {
            assert_eq!(close(input), 0);
            let original_parent = getpid();
            if case % 3 != 2 {
                set_action(SIGCHLD, 0, 0);
            }
            let orphan = fork();
            if orphan == 0 {
                if case == 1 {
                    // Force adoption of a live child before it exits.
                    let deadline = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
                    while syscall(173, [0; 4]) == original_parent {
                        assert!(get_monotonic_ms() < deadline);
                        yield_();
                    }
                    assert_eq!(syscall(173, [0; 4]), 0);
                }
                exit(40);
            }
            assert!(orphan > 0);
            if case == 0 {
                // Force adoption of an already published zombie.
                let mut info = [0u8; 128];
                assert_eq!(waitid(1, orphan as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
                check_info(&info, orphan, 1, 40);
            }
            // In the other iterations both processes can exit in either
            // order, with the old parent keeping or ignoring SIGCHLD.
            assert_eq!(write(output, &(orphan as i32).to_ne_bytes()), 4);
            exit(0);
        }
        assert!(parent > 0);
        assert_eq!(close(output), 0);
        let mut bytes = [0u8; 4];
        assert_eq!(read(input, &mut bytes), 4);
        assert_eq!(close(input), 0);
        let orphan = i32::from_ne_bytes(bytes) as isize;
        assert!(orphan > 0 && orphan != parent);
        let mut status = -1;
        assert_eq!(wait4(parent, &mut status, WCLONE), parent);
        assert_eq!(status, 0);
        no_exit(-1);
        assert_eq!(kill0(parent), ESRCH);
        assert_eq!(kill0(orphan), ESRCH, "adopted child leaked in PID registry");
    }
    println!("wait-reap-init-adoption-ok");
}
