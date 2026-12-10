use super::{syscall, wait_events::{check_info, waitid}};
use core::sync::atomic::{AtomicBool, Ordering};
use user_lib::{exec, exit, fork, get_monotonic_ms, getpid, sleep, thread_create, waittid, yield_};

const WSTOPPED: usize = 2;
const WEXITED: usize = 4;
const WNOWAIT: usize = 0x0100_0000;
const USER_MIN: i64 = 20_000;
const SYSTEM_MIN: i64 = 2_000;
const SELF: isize = 0;
const CHILDREN: isize = -1;
const THREAD: isize = 1;

type Usage = [i64; 18];

fn micros(usage: &Usage) -> [i64; 2] {
    assert!(usage[0] >= 0 && (0..1_000_000).contains(&usage[1]));
    assert!(usage[2] >= 0 && (0..1_000_000).contains(&usage[3]));
    [usage[0] * 1_000_000 + usage[1], usage[2] * 1_000_000 + usage[3]]
}

pub(super) fn usage(who: isize) -> Usage {
    let mut result = [-1i64; 18];
    assert_eq!(syscall(165, [who as usize, result.as_mut_ptr() as usize, 0, 0]), 0);
    result
}

fn times() -> [i64; 4] {
    let mut result = [-1i64; 4];
    assert!(syscall(153, [result.as_mut_ptr() as usize, 0, 0, 0]) > 0);
    result
}

fn check_increment(after: &Usage, before: &Usage, event: &Usage) {
    let a = micros(after);
    let b = micros(before);
    let e = micros(event);
    for index in 0..2 {
        let charged = a[index] - b[index];
        // Group totals merge unrounded native ticks, not rounded timeval fields.
        assert!((charged - e[index]).abs() <= 1, "charged {} vs delivered {}", charged, e[index]);
    }
}

fn wait4_usage(pid: isize, options: usize, status: i32) -> Usage {
    let mut output = [-1i64; 18];
    let mut got = -1i32;
    let args = [pid as usize, &mut got as *mut i32 as usize, options, output.as_mut_ptr() as usize];
    assert_eq!(syscall(260, args), pid);
    assert_eq!(got, status);
    output
}

pub(super) fn burn() {
    let baseline = micros(&usage(THREAD));
    let deadline = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
    let mut state = 42u64;
    loop {
        for _ in 0..16_384 {
            unsafe {
                let value = core::ptr::read_volatile(&state);
                core::ptr::write_volatile(&mut state, value.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
        }
        for _ in 0..64 {
            assert!(getpid() > 0);
        }
        let [user, system] = micros(&usage(THREAD));
        if user - baseline[0] >= USER_MIN && system - baseline[1] >= SYSTEM_MIN {
            return;
        }
        assert!(get_monotonic_ms() < deadline, "CPU work not accounted: user={}/system={} us", user, system);
    }
}

fn check_sleep_not_charged() {
    let before_wall = get_monotonic_ms();
    let before = micros(&usage(THREAD));
    sleep(160);
    let after = micros(&usage(THREAD));
    let elapsed_us = (get_monotonic_ms() - before_wall) as i64 * 1000;
    let charged_us = after[0] + after[1] - before[0] - before[1];
    assert!(elapsed_us >= 150_000, "test sleep did not block: {} us", elapsed_us);
    assert!(charged_us >= 0 && charged_us + 80_000 < elapsed_us,
        "off-CPU sleep affected CPU total: charged {} of {} us", charged_us, elapsed_us);
    println!("usage-sleep-not-charged-ok");
}

static WORKER_DONE: AtomicBool = AtomicBool::new(false);
static WORKER_EXIT: AtomicBool = AtomicBool::new(false);

fn await_flag(flag: &AtomicBool) {
    let deadline = get_monotonic_ms() + super::STATE_TIMEOUT_MS;
    while !flag.load(Ordering::Acquire) {
        assert!(get_monotonic_ms() < deadline, "CPU accounting handshake timed out");
        yield_();
    }
}

extern "C" fn worker(_: usize) -> ! {
    burn();
    WORKER_DONE.store(true, Ordering::Release);
    await_flag(&WORKER_EXIT);
    exit(0);
}

fn check_thread_contribution() {
    let thread = micros(&usage(THREAD));
    let group = micros(&usage(SELF));
    assert!(group[0] - thread[0] >= USER_MIN, "sibling thread user time lost");
    assert!(group[1] - thread[1] >= SYSTEM_MIN, "sibling thread system time lost");
}

fn child() -> ! {
    assert_eq!(usage(CHILDREN), [0; 18], "fork inherited child accounting");
    let tid = thread_create(worker as *const () as usize, 0);
    assert!(tid > 0);
    await_flag(&WORKER_DONE);
    check_thread_contribution(); // live sibling
    WORKER_EXIT.store(true, Ordering::Release);
    assert_eq!(waittid(tid as usize), 0);
    check_thread_contribution(); // now folded into the group
    let grandchild = fork();
    if grandchild == 0 {
        burn();
        exit(7);
    }
    assert!(grandchild > 0);
    let collected = wait4_usage(grandchild, 0, 7 << 8);
    let [user, system] = micros(&collected);
    assert!(user >= USER_MIN && system >= SYSTEM_MIN);
    assert_eq!(usage(CHILDREN), collected);
    let path = "/process_fork_abi\0";
    let args = [path.as_ptr(), "wait-usage-exec\0".as_ptr(), core::ptr::null()];
    let error = exec(path, &args);
    panic!("exec for CPU usage test returned {}", error);
}

pub(super) fn check_new_image() -> ! {
    check_thread_contribution();
    let [user, system] = micros(&usage(CHILDREN));
    assert!(user >= USER_MIN && system >= SYSTEM_MIN, "exec lost collected child usage");
    exit(47);
}

fn check_exit_usage() {
    let baseline = usage(CHILDREN);
    let before_times = times();
    let pid = fork();
    if pid == 0 { child(); }
    assert!(pid > 0);
    let mut info = [0u8; 128];
    let mut peek = [-1i64; 18];
    for _ in 0..2 {
        let mut output = [-1i64; 18];
        assert_eq!(waitid(1, pid as usize, &mut info, WEXITED | WNOWAIT, output.as_mut_ptr() as usize), 0);
        check_info(&info, pid, 1, 47);
        if peek[0] != -1 {
            assert_eq!(peek, output, "exit usage changed after publication");
        }
        peek = output;
        assert_eq!(usage(CHILDREN), baseline, "WNOWAIT charged child usage");
    }
    let [user, system] = micros(&peek);
    assert!(user >= USER_MIN * 2 && system >= SYSTEM_MIN * 2, "child usage lost a thread or descendant");
    let mut status = -1i32;
    assert_eq!(syscall(260, [pid as usize, &mut status as *mut i32 as usize, 0, 4]), -14);
    assert_eq!(status, -1, "failed rusage copy wrote wait status");
    assert_eq!(usage(CHILDREN), baseline, "failed copyout charged child usage");
    assert_eq!(wait4_usage(pid, 0, 47 << 8), peek);
    check_increment(&usage(CHILDREN), &baseline, &peek);
    let after_times = times();
    assert!((after_times[2] - before_times[2] - user / 10_000).abs() <= 1);
    assert!((after_times[3] - before_times[3] - system / 10_000).abs() <= 1);
    assert_eq!(syscall(260, [pid as usize, 0, 0, 0]), -10);
    println!("usage-exit-snapshot-once-ok");
}

fn check_job_usage() {
    let baseline = usage(CHILDREN);
    let pid = fork();
    if pid == 0 {
        burn();
        assert_eq!(syscall(129, [getpid() as usize, 19, 0, 0]), 0); // SIGSTOP
        exit(0);
    }
    assert!(pid > 0);
    let mut info = [0u8; 128];
    let mut peek = [-1i64; 18];
    assert_eq!(waitid(1, pid as usize, &mut info, WSTOPPED | WNOWAIT, peek.as_mut_ptr() as usize), 0);
    check_info(&info, pid, 5, 19);
    let [user, system] = micros(&peek);
    assert!(user >= USER_MIN && system >= SYSTEM_MIN, "missing usage at stop");
    assert_eq!(wait4_usage(pid, WSTOPPED, 19 << 8 | 0x7f), peek);
    assert_eq!(usage(CHILDREN), baseline, "stop incorrectly charged child usage");
    assert_eq!(syscall(129, [pid as usize, 18, 0, 0]), 0); // SIGCONT
    let mut output = [-1i64; 18];
    assert_eq!(waitid(1, pid as usize, &mut info, WEXITED, output.as_mut_ptr() as usize), 0);
    check_info(&info, pid, 1, 0);
    let [user_exit, system_exit] = micros(&output);
    assert!(user_exit >= user && system_exit >= system);
    check_increment(&usage(CHILDREN), &baseline, &output);
    println!("usage-stop-not-reaped-ok");
}

pub(super) fn run() {
    burn(); // Establish that a live thread accumulates both clocks before testing sleep.
    check_sleep_not_charged();
    check_exit_usage();
    check_job_usage();
}
