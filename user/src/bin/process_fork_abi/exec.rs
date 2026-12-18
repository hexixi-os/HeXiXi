//! Exec preparation rollback, de-threading and PID/TID handoff.
use super::{assert_one_thread, check_child, fd_flags, open, spawn, syscall};
use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use user_lib::{
    close, exec, exit, fork, get_monotonic_ms, getpid, pipe, read, waitpid, write, yield_,
};

const ELF: &str = "/process_fork_abi\0";
const LEADER_FD: usize = 55;
const SURVIVES: usize = 61;
const CLOEXEC: usize = 62;
static READY: AtomicBool = AtomicBool::new(false);
static GO: AtomicBool = AtomicBool::new(false);
static COUNT: AtomicU32 = AtomicU32::new(0);
static CLEAR_TID: AtomicU32 = AtomicU32::new(17);
const THREAD: usize = 0x10000 | 0x100 | 0x200 | 0x800; // THREAD | VM | FS | SIGHAND
fn exec_at(argv: &[*const u8]) -> isize {
    let result;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") 281usize, inlateout("a0") (-100isize) => result,
            in("a1") ELF.as_ptr(), in("a2") argv.as_ptr(), in("a3") 0usize, in("a4") 0usize);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") 281usize, inlateout("$a0") (-100isize) => result,
            in("$a1") ELF.as_ptr(), in("$a2") argv.as_ptr(), in("$a3") 0usize, in("$a4") 0usize);
    }
    result
}

fn wait_until(mut test: impl FnMut() -> bool) {
    let deadline = get_monotonic_ms() + 4000;
    while !test() {
        assert!(get_monotonic_ms() < deadline, "exec handshake timed out");
        yield_();
    }
}

fn decimal(mut n: usize, buf: &mut [u8; 21]) -> *const u8 {
    let mut i = buf.len() - 1;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return buf[i..].as_ptr();
        }
    }
}

fn check_status(path: &str, uid_line: &[u8]) {
    let fd = open(path, 0);
    assert!(fd >= 0, "open {}: {}", path, fd);
    let mut buf = [0; 512];
    let n = read(fd as usize, &mut buf);
    assert!(n > 0);
    assert!(buf[..n as usize].windows(uid_line.len()).any(|line| line == uid_line));
    assert_eq!(close(fd as usize), 0);
}

fn check_caller_credentials() {
    assert_eq!(syscall(174, [0; 4]), 42);
    assert_eq!(syscall(175, [0; 4]), 0);
    assert_eq!(syscall(176, [0; 4]), 43);
    check_status("/proc/thread-self/status\0", b"Uid:\t42\t0\t0\t0\n");
}

extern "C" fn worker(mode: usize) -> ! {
    let pid = getpid() as usize;
    let old_tid = syscall(178, [0; 4]) as usize;
    assert_ne!(pid, old_tid);
    assert_eq!(syscall(24, [LEADER_FD, SURVIVES, 0, 0]), SURVIVES as isize);
    assert_eq!(
        syscall(24, [LEADER_FD, CLOEXEC, 0x80000, 0]),
        CLOEXEC as isize
    );
    assert_eq!(close(LEADER_FD), 0); // make the caller's table differ from the leader's
    let mut pid_buf = [0u8; 21];
    let mut tid_buf = [0u8; 21];
    let argv = [
        ELF.as_ptr(),
        b"exec-adopt-tgid\0".as_ptr(),
        decimal(pid, &mut pid_buf),
        decimal(old_tid, &mut tid_buf),
        ptr::null(),
    ];
    assert_eq!(
        exec("/bad-exec-image\0", &argv),
        -8,
        "bad ELF is reversible"
    );
    assert_eq!(getpid(), pid as isize);
    assert_eq!(syscall(178, [0; 4]), old_tid as isize);
    assert_eq!(syscall(131, [pid, old_tid, 0, 0]), 0);
    assert_eq!(fd_flags(CLOEXEC), 1, "failed exec closed the caller's fd");
    // Raw Linux set*id changes only this thread, not the live leader.
    // Retain euid 0 for the subsequent exact-TID clone3 check.
    assert_eq!(syscall(145, [42, 0, 0, 0]), 0);
    assert_eq!(syscall(144, [43, 0, 0, 0]), 0);
    check_caller_credentials();
    check_status("/proc/self/status\0", b"Uid:\t0\t0\t0\t0\n");
    let child = fork();
    if child == 0 {
        check_caller_credentials();
        assert_eq!(syscall(146, [44, 0, 0, 0]), 0);
        assert_eq!(syscall(146, [0; 4]), -1);
        exit(0);
    }
    check_child(child);
    check_caller_credentials();
    READY.store(true, Ordering::Release);
    if mode == 0 {
        wait_until(|| syscall(131, [pid, pid, 0, 0]) == -3);
        assert_eq!(open("/proc/self/fd/61\0", 0), -2);
        let local = open("/proc/thread-self/fd/61\0", 0);
        assert!(local >= 0);
        assert_eq!(close(local as usize), 0);
    } else {
        wait_until(|| GO.load(Ordering::Acquire));
    }
    let ret = if mode == 0 {
        exec(ELF, &argv)
    } else {
        exec_at(&argv)
    };
    panic!("nonleader exec returned {}", ret);
}

fn leader_exec(label: &[u8], first: usize, second: usize) -> ! {
    let mut first_buf = [0; 21];
    let mut second_buf = [0; 21];
    let argv = [
        ELF.as_ptr(),
        label.as_ptr(),
        decimal(first, &mut first_buf),
        decimal(second, &mut second_buf),
        ptr::null(),
    ];
    panic!("exec convergence returned {}", exec(ELF, &argv));
}

extern "C" fn blocked(arg: usize) -> ! {
    COUNT.fetch_add(1, Ordering::Release);
    if arg == usize::MAX {
        // FUTEX_WAIT on an unchanged word, without a timeout.
        syscall(98, [&CLEAR_TID as *const _ as usize, 128, 17, 0]);
    } else {
        // User-owned teaching semaphore without a producer.
        syscall(1022, [arg, 0, 0, 0]);
    }
    panic!("retired waiter returned to userspace");
}

extern "C" fn vfork_child(gate: usize) -> ! {
    READY.store(true, Ordering::Release);
    let mut buf = [0; 1];
    assert_eq!(read(gate, &mut buf), 1);
    assert_eq!(buf[0], b'g');
    assert_eq!(
        CLEAR_TID.load(Ordering::Acquire),
        0,
        "sibling did not complete exit cleanup"
    );
    exit(0);
}

extern "C" fn vfork_sibling(gate: usize) -> ! {
    syscall(96, [&CLEAR_TID as *const _ as usize, 0, 0, 0]); // set_tid_address
    let pid = spawn(0x4000 | 0x100 | 17, 1, vfork_child, gate);
    panic!("vfork sibling returned {}", pid);
}

extern "C" fn quick_thread(_: usize) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

extern "C" fn contender(mode: usize) -> ! {
    let tid = syscall(178, [0; 4]) as usize;
    READY.store(true, Ordering::Release);
    wait_until(|| GO.load(Ordering::Acquire));
    if mode == 1 {
        syscall(94, [27, 0, 0, 0]); // exit_group races exec acquisition/commit
        unreachable!();
    }
    if mode == 2 {
        // Clone may publish before exec acquires the membership lock. If it
        // does, that thread must also retire before exec can publish.
        assert!(spawn(THREAD, 1, quick_thread, 0) > 0);
        loop {
            core::hint::spin_loop();
        }
    }
    leader_exec(b"exec-contended\0", tid, 0);
}

extern "C" fn files_peer(gate: usize) -> ! {
    let mut buf = [0; 1];
    assert_eq!(read(gate, &mut buf), 1);
    assert_eq!(buf, *b"g");
    assert_eq!(fd_flags(CLOEXEC), 1, "exec changed another group's table");
    assert_eq!(fd_flags(SURVIVES), 0);
    assert_eq!(close(SURVIVES), 0);
    exit(0);
}

pub(super) fn run() {
    let child = fork();
    if child == 0 {
        let mut long = [b'x'; 4095];
        long[4094] = 0;
        // Five long arguments exceed the four initially warm stack pages.
        let arg = long.as_ptr();
        let argv = [ELF.as_ptr(), b"stack-pages\0".as_ptr(), b"\0".as_ptr(),
                    arg, arg, arg, arg, arg, b"last\0".as_ptr(), ptr::null()];
        panic!("cross-page exec returned {}", exec(ELF, &argv));
    }
    check_child(child);
    for mode in 0..2 {
        let pid = fork();
        if pid == 0 {
            let fd = open("/dev/null\0", 0);
            assert!(fd >= 0);
            assert_eq!(
                syscall(24, [fd as usize, LEADER_FD, 0, 0]),
                LEADER_FD as isize
            );
            assert!(spawn(THREAD, 0, worker, mode) > 0);
            wait_until(|| READY.load(Ordering::Acquire));
            assert_eq!(syscall(174, [0; 4]), 0);
            assert_eq!(syscall(176, [0; 4]), 0);
            assert_eq!(fd_flags(LEADER_FD), 0);
            assert_eq!(fd_flags(SURVIVES), -9);
            if mode == 0 {
                exit(0); // This case starts exec after the original leader exits.
            }
            GO.store(true, Ordering::Release);
            loop {
                core::hint::spin_loop();
            }
        }
        check_child(pid);
        // Both modes had to pass the rollback checks to release the handshake
        // and reach the successful exec. Report from the joined parent so a
        // discarded sibling's print cannot silently lose this marker.
        let marker = b"exec-prepare-rollback-abi-ok\n";
        assert_eq!(write(1, marker), marker.len() as isize);
    }
    println!("exec-tgid-handoff-abi-ok");

    let pid = fork();
    if pid == 0 {
        let sem = syscall(1020, [0; 4]);
        assert!(sem >= 0);
        let futex_tid = spawn(THREAD, 0, blocked, usize::MAX);
        let sem_tid = spawn(THREAD, 1, blocked, sem as usize);
        assert!(futex_tid > 0 && sem_tid > 0);
        wait_until(|| COUNT.load(Ordering::Acquire) == 2);
        let end = get_monotonic_ms() + 20;
        while get_monotonic_ms() < end {
            yield_();
        }
        leader_exec(b"exec-blocked\0", futex_tid as usize, sem_tid as usize);
    }
    check_child(pid);

    let pid = fork();
    if pid == 0 {
        let mut fds = [-1; 2];
        assert_eq!(pipe(&mut fds), 0);
        let tid = spawn(THREAD, 0, vfork_sibling, fds[0] as usize);
        assert!(tid > 0);
        wait_until(|| READY.load(Ordering::Acquire));
        leader_exec(b"exec-vfork-sibling\0", tid as usize, fds[1] as usize);
    }
    check_child(pid);

    let pid = fork();
    if pid == 0 {
        let null = open("/dev/null\0", 0);
        assert!(null >= 0);
        assert_eq!(
            syscall(24, [null as usize, SURVIVES, 0, 0]),
            SURVIVES as isize
        );
        assert_eq!(
            syscall(24, [null as usize, CLOEXEC, 0x80000, 0]),
            CLOEXEC as isize
        );
        let mut gate = [-1; 2];
        assert_eq!(pipe(&mut gate), 0);
        const CLONE_FILES: usize = 0x400;
        assert!(spawn(CLONE_FILES | 17, 1, files_peer, gate[0] as usize) > 0);
        let tid = spawn(THREAD | CLONE_FILES, 0, quick_thread, 0);
        assert!(tid > 0);
        leader_exec(b"exec-shared-files\0", tid as usize, gate[1] as usize);
    }
    check_child(pid);

    for mode in [0, 1, 2] {
        let pid = fork();
        if pid == 0 {
            let tid = spawn(THREAD, 0, contender, mode);
            assert!(tid > 0);
            wait_until(|| READY.load(Ordering::Acquire));
            GO.store(true, Ordering::Release);
            let label = if mode == 0 {
                b"exec-contended\0" as &[u8]
            } else {
                b"exec-race\0"
            };
            leader_exec(label, tid as usize, 0);
        }
        assert!(pid > 0);
        let mut status = -1;
        assert_eq!(
            syscall(260, [pid as usize, &mut status as *mut i32 as usize, 0, 0]),
            pid
        );
        assert!(
            status == 0 || (mode == 1 && status == (27 << 8)),
            "unexpected race status {:#x}",
            status
        );
    }
    // SIGKILL may win before exec's commit or kill the replacement image.
    // In neither case can a retired sibling win the group status with exit(0).
    let mut fds = [-1; 2];
    assert_eq!(pipe(&mut fds), 0);
    let pid = fork();
    if pid == 0 {
        // Pre-fault the one-byte pipe report before another CLONE_VM task
        // is allowed to fault in the same Mm. This is an exec/exit test, not
        // a test of fault handling on cold I/O buffers.
        let mut report = [0u8; 1];
        unsafe { ptr::write_volatile(report.as_mut_ptr(), b'r'); }
        let tid = spawn(THREAD, 0, quick_thread, 0);
        assert!(tid > 0);
        assert_eq!(write(fds[1] as usize, &report), 1);
        leader_exec(b"exec-kill\0", tid as usize, 0);
    }
    assert!(pid > 0);
    assert_eq!(close(fds[1] as usize), 0);
    let mut buf = [0; 1];
    assert_eq!(read(fds[0] as usize, &mut buf), 1);
    assert_eq!(syscall(129, [pid as usize, 9, 0, 0]), 0);
    let mut status = -1;
    assert_eq!(
        syscall(260, [pid as usize, &mut status as *mut i32 as usize, 0, 0]),
        pid
    );
    assert_eq!(status, 9);
    assert_eq!(close(fds[0] as usize), 0);
    println!("exec-convergence-races-abi-ok");
}

pub(super) fn check_convergence(args: &[&str]) {
    let tgid = getpid() as usize;
    let old_tid = args[2].parse::<usize>().unwrap();
    let extra = args[3].parse::<usize>().unwrap();
    assert_one_thread();
    assert_eq!(syscall(131, [tgid, old_tid, 0, 0]), -3);
    match args[1] {
        "exec-blocked" => {
            assert_eq!(syscall(131, [tgid, extra, 0, 0]), -3);
            println!("exec-blocked-siblings-abi-ok");
        }
        "exec-vfork-sibling" => {
            assert_eq!(write(extra, b"g"), 1);
            let mut status = -1;
            assert!(waitpid(usize::MAX, &mut status) > 0);
            assert_eq!(status, 0);
            println!("exec-vfork-sibling-abi-ok");
        }
        "exec-shared-files" => {
            assert_eq!(fd_flags(CLOEXEC), -9);
            assert_eq!(fd_flags(SURVIVES), 0);
            assert_eq!(write(extra, b"g"), 1);
            let mut status = -1;
            assert!(waitpid(usize::MAX, &mut status) > 0);
            assert_eq!(status, 0);
            assert_eq!(
                fd_flags(SURVIVES),
                0,
                "new image kept sharing the old binding"
            );
            println!("exec-shared-files-abi-ok");
        }
        "exec-contended" => println!("exec-one-winner-abi-ok"),
        "exec-kill" => loop {
            core::hint::spin_loop();
        },
        _ => {}
    }
}

pub(super) fn check_new_image(args: &[&str]) {
    check_caller_credentials();
    check_status("/proc/self/status\0", b"Uid:\t42\t0\t0\t0\n");
    let tgid = args[2].parse::<usize>().unwrap();
    let old_tid = args[3].parse::<usize>().unwrap();
    assert_ne!(tgid, old_tid);
    assert_eq!(getpid(), tgid as isize);
    assert_eq!(syscall(1001, [0; 4]), 0); // local teaching leader slot survived too
    assert_one_thread();
    assert_eq!(syscall(131, [tgid, old_tid, 0, 0]), -3);
    assert_eq!(syscall(131, [tgid, tgid, 0, 0]), 0);
    assert_eq!(fd_flags(LEADER_FD), -9);
    assert_eq!(fd_flags(SURVIVES), 0);
    assert_eq!(fd_flags(CLOEXEC), -9);

    // A second allocation of the old Linux identity proves the caller no longer owns it.
    let old_tid = old_tid as i32;
    let mut clone = [0u64; 11];
    clone[4] = 17;
    clone[8] = &old_tid as *const i32 as u64;
    clone[9] = 1;
    let child = syscall(
        435,
        [
            clone.as_ptr() as usize,
            core::mem::size_of_val(&clone),
            0,
            0,
        ],
    );
    if child == 0 {
        assert_eq!(getpid(), old_tid as isize);
        exit(0);
    }
    assert_eq!(child, old_tid as isize);
    check_child(child);
    println!("exec-credentials-abi-ok");
    println!("exec-new-leader-abi-ok");
}
