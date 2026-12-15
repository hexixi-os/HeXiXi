use super::{spawn_clone3, syscall};
use core::{arch::asm, convert::TryInto};
use core::sync::atomic::{AtomicI32, Ordering};
use user_lib::{close, exit, fork, get_monotonic_ms, getpid, pipe, read, thread_create, waittid, write, yield_};

const WNOHANG: usize = 1;
const WSTOPPED: usize = 2;
const WEXITED: usize = 4;
const WCONTINUED: usize = 8;
const WNOWAIT: usize = 0x0100_0000;
const WNOTHREAD: usize = 0x2000_0000;
const WALL: usize = 0x4000_0000;
const WCLONE: usize = 0x8000_0000;
const ECHILD: isize = -10;
const EFAULT: isize = -14;

fn wait4(pid: isize, status: usize, options: usize) -> isize {
    syscall(260, [pid as usize, status, options, 0])
}

pub(super) fn waitid(kind: usize, id: usize, info: &mut [u8; 128], options: usize, usage: usize) -> isize {
    waitid_raw(kind, id, info.as_mut_ptr(), options, usage)
}

fn waitid_raw(kind: usize, id: usize, info: *mut u8, options: usize, usage: usize) -> isize {
    syscall6(95, [kind, id, info as usize, options, usage, 0])
}

fn syscall6(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let ret;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => ret, in("a1") b,
            in("a2") c, in("a3") d, in("a4") e, in("a5") f);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => ret, in("$a1") b,
            in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f);
    }
    ret
}

pub(super) fn check_info(info: &[u8; 128], pid: isize, code: i32, status: i32) {
    let field = |offset| i32::from_ne_bytes(info[offset..offset + 4].try_into().unwrap());
    assert_eq!(field(0), 17);
    assert_eq!(field(8), code);
    assert_eq!(field(16), pid as i32);
    assert_eq!(field(24), status);
}

fn expect_wait4(selector: isize, options: usize, pid: isize, expected: i32) {
    let mut status = -1i32;
    assert_eq!(wait4(selector, &mut status as *mut i32 as usize, options), pid);
    assert_eq!(status, expected);
}

fn exited_child(status: i32) -> isize {
    let pid = fork();
    if pid == 0 {
        exit(status);
    }
    assert!(pid > 0);
    pid
}

fn check_observe_and_fault() {
    let pid = exited_child(37);
    let mut info = [0xabu8; 128];
    for _ in 0..2 {
        assert_eq!(waitid(1, pid as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
        check_info(&info, pid, 1, 37);
    }
    assert_eq!(wait4(pid, 4, 0), EFAULT);
    info.fill(0xab);
    assert_eq!(waitid(1, pid as usize, &mut info, WEXITED, 4), EFAULT);
    assert_eq!(info, [0xabu8; 128], "failed two-record copyout changed siginfo");
    expect_wait4(pid, 0, pid, 37 << 8);
    assert_eq!(waitid(1, pid as usize, &mut info, WEXITED, 0), ECHILD);
    // Cross two untouched anonymous pages. The wait must fault them in
    // before claiming the event and then write both halves of the record.
    const PAGE: usize = 4096;
    let mapped = syscall6(222, [0, 2 * PAGE, 3, 0x22, usize::MAX, 0]); // MAP_PRIVATE | MAP_ANONYMOUS
    assert!(mapped > 0);
    let cross_page = (mapped as usize + PAGE - 16) as *mut u8;
    let pid = exited_child(38);
    assert_eq!(waitid_raw(1, pid as usize, cross_page, WEXITED, 0), 0);
    let info = unsafe { core::ptr::read(cross_page.cast::<[u8; 128]>()) };
    check_info(&info, pid, 1, 38);
    assert_eq!(syscall(215, [mapped as usize, 2 * PAGE, 0, 0]), 0);
    println!("wait-observe-and-retry-ok");
}

static READY: AtomicI32 = AtomicI32::new(0);
static GO: AtomicI32 = AtomicI32::new(0);
static WAITID_RESULT: AtomicI32 = AtomicI32::new(0);
static EXPECTED: AtomicI32 = AtomicI32::new(0);

extern "C" fn waitid_racer(pid: usize) -> ! {
    READY.store(1, Ordering::Release);
    let end = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
    while GO.load(Ordering::Acquire) == 0 {
        assert!(get_monotonic_ms() < end);
        yield_();
    }
    let mut info = [0xabu8; 128];
    let result = waitid(1, pid, &mut info, WEXITED, 0);
    if result == 0 {
        check_info(&info, pid as isize, 1, EXPECTED.load(Ordering::Acquire));
    } else {
        assert_eq!(result, ECHILD);
        assert_eq!(info, [0xabu8; 128]);
    }
    WAITID_RESULT.store(result as i32, Ordering::Release);
    exit(0);
}

fn check_mixed_waiters() {
    for expected in 41..57 {
        let pid = exited_child(expected);
        let other = exited_child(88);
        let mut info = [0u8; 128];
        assert_eq!(waitid(1, pid as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
        READY.store(0, Ordering::Relaxed);
        GO.store(0, Ordering::Relaxed);
        WAITID_RESULT.store(1, Ordering::Relaxed);
        EXPECTED.store(expected, Ordering::Release);
        let tid = thread_create(waitid_racer as *const () as usize, pid as usize);
        assert!(tid > 0);
        let end = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
        while READY.load(Ordering::Acquire) == 0 {
            assert!(get_monotonic_ms() < end);
            yield_();
        }
        GO.store(1, Ordering::Release);
        let mut status = -1i32;
        let result = wait4(pid, &mut status as *mut i32 as usize, 0);
        assert_eq!(waittid(tid as usize), 0);
        let peer = WAITID_RESULT.load(Ordering::Acquire) as isize;
        if result == pid {
            assert_eq!(status, expected << 8);
            assert_eq!(peer, ECHILD, "both waiters consumed one exit");
        } else {
            assert_eq!(result, ECHILD);
            assert_eq!(peer, 0);
            assert_eq!(status, -1);
        }
        expect_wait4(-1, 0, other, 88 << 8);
        assert_eq!(wait4(-1, 0, WNOHANG), ECHILD);
    }
    println!("wait-mixed-consumers-ok");
}

extern "C" fn check_creator(pid: usize) -> ! {
    let mut info = [0u8; 128];
    assert_eq!(waitid(1, pid, &mut info, WEXITED | WNOTHREAD, 0), ECHILD);
    assert_eq!(wait4(pid as isize, 0, WNOTHREAD), ECHILD);
    assert_eq!(waitid(1, pid, &mut info, WEXITED, 0), 0);
    check_info(&info, pid as isize, 1, 23);
    exit(0);
}

extern "C" fn exit_clone(_: usize) -> ! { exit(27); }

fn check_selectors() {
    let main_child = exited_child(23);
    let tid = thread_create(check_creator as *const () as usize, main_child as usize);
    assert!(tid > 0);
    assert_eq!(waittid(tid as usize), 0);
    assert_eq!(wait4(main_child, 0, 0), ECHILD);

    let clone = spawn_clone3(&mut [0u64; 11], 0, exit_clone, 0);
    assert!(clone > 0);
    assert_eq!(wait4(clone, 0, 0), ECHILD);
    let mut info = [0u8; 128];
    assert_eq!(waitid(1, clone as usize, &mut info, WEXITED | WCLONE | WNOWAIT, 0), 0);
    check_info(&info, clone, 1, 27);
    expect_wait4(-1, WALL, clone, 27 << 8);

    let own_group = exited_child(29);
    expect_wait4(0, WNOTHREAD, own_group, 29 << 8);
    let new_group = fork();
    if new_group == 0 {
        assert_eq!(syscall(154, [0; 4]), 0); // setpgid(0, 0)
        exit(31);
    }
    assert!(new_group > 0);
    assert_eq!(waitid(1, new_group as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
    assert_eq!(waitid(2, 0, &mut info, WEXITED, 0), ECHILD);
    assert_eq!(waitid(2, new_group as usize, &mut info, WEXITED | WNOWAIT, 0), 0);
    check_info(&info, new_group, 1, 31);
    expect_wait4(-new_group, 0, new_group, 31 << 8);
    println!("wait-selector-abi-ok");
}

fn check_job_events() {
    let pid = fork();
    if pid == 0 {
        loop { yield_(); }
    }
    assert!(pid > 0);
    let mut info = [0xabu8; 128];
    assert_eq!(wait4(pid, 4, WNOHANG), 0, "wait4 no event must not store status");
    assert_eq!(waitid(0, 0, &mut info, WEXITED | WNOHANG, 0), 0);
    assert_eq!(info, [0u8; 128]);
    assert_eq!(syscall(129, [pid as usize, 19, 0, 0]), 0); // SIGSTOP
    assert_eq!(waitid(1, pid as usize, &mut info, WSTOPPED | WNOWAIT, 0), 0);
    check_info(&info, pid, 5, 19);
    assert_eq!(wait4(pid, 4, WSTOPPED), EFAULT);
    assert_eq!(syscall(129, [pid as usize, 18, 0, 0]), 0); // SIGCONT supersedes the stop
    assert_eq!(wait4(pid, 0, WSTOPPED | WNOHANG), 0);
    assert_eq!(waitid(1, pid as usize, &mut info, WCONTINUED | WNOWAIT, 0), 0);
    check_info(&info, pid, 6, 18);
    expect_wait4(pid, WCONTINUED, pid, 0xffff);
    assert_eq!(wait4(pid, 0, WCONTINUED | WNOHANG), 0);
    assert_eq!(syscall(129, [pid as usize, 19, 0, 0]), 0);
    assert_eq!(syscall(129, [pid as usize, 9, 0, 0]), 0); // SIGKILL supersedes a pending stop
    assert_eq!(waitid(1, pid as usize, &mut info, WEXITED, 0), 0);
    check_info(&info, pid, 2, 9);
    assert_eq!(wait4(pid, 0, WSTOPPED | WNOHANG), ECHILD);
    println!("wait-job-events-ok");
}

fn check_adoption() {
    let init = syscall(173, [0; 4]); // The process_fork runner is launched by INITPROC.
    assert!(init >= 0); // HeXiXi permits INITPROC PID 0.
    let mut fds = [-1; 2];
    assert_eq!(pipe(&mut fds), 0);
    let [input, output] = [fds[0] as usize, fds[1] as usize];
    let parent = fork();
    if parent == 0 {
        assert_eq!(close(input), 0);
        let original_parent = getpid();
        let orphan = fork();
        if orphan == 0 {
            let end = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
            loop {
                let ppid = syscall(173, [0; 4]);
                if ppid != original_parent {
                    let bytes = (ppid as i32).to_ne_bytes();
                    assert_eq!(write(output, &bytes), bytes.len() as isize);
                    exit(0);
                }
                assert!(get_monotonic_ms() < end, "orphan not reparented");
                yield_();
            }
        }
        assert!(orphan > 0);
        exit(0);
    }
    assert!(parent > 0);
    assert_eq!(close(output), 0);
    expect_wait4(parent, 0, parent, 0);
    let mut bytes = [0u8; 4];
    assert_eq!(read(input, &mut bytes), bytes.len() as isize);
    assert_eq!(i32::from_ne_bytes(bytes) as isize, init);
    assert_eq!(close(input), 0);
    assert_eq!(wait4(-1, 0, WNOHANG), ECHILD);
    println!("wait-orphan-adoption-ok");
}

const STRIDE: usize = 64 * 4096;
static COLD_READY: AtomicI32 = AtomicI32::new(0);

extern "C" fn fault_copyout(base: usize) -> ! {
    COLD_READY.fetch_add(1, Ordering::Release);
    while COLD_READY.load(Ordering::Acquire) < 4 {
        yield_();
    }
    for offset in (0..STRIDE).step_by(4096) {
        assert_eq!(syscall(113, [1, base + offset, 0, 0]), 0, "cold copyout under Mm contention");
    }
    exit(0);
}

fn check_cold_copyout() {
    let base = syscall6(222, [0, 4 * STRIDE, 3, 0x22, usize::MAX, 0]);
    assert!(base > 0);
    let mut threads = [0; 4];
    for (i, tid) in threads.iter_mut().enumerate() {
        *tid = thread_create(fault_copyout as *const () as usize, base as usize + i * STRIDE);
        assert!(*tid > 0);
    }
    for tid in threads {
        assert_eq!(waittid(tid as usize), 0);
    }
    assert_eq!(syscall(215, [base as usize, 4 * STRIDE, 0, 0]), 0);
    assert_eq!(syscall(113, [1, base as usize, 0, 0]), EFAULT);
    println!("mm-concurrent-cold-copyout-ok");
}

pub(super) fn run() {
    check_cold_copyout();
    check_mixed_waiters();
    check_observe_and_fault();
    check_job_events();
    check_selectors();
    check_adoption();
}
