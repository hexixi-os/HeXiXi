//! cwd, root and umask follow the caller's FsContext, not its thread group.
use super::{check_child, clone3, open, spawn, syscall};
use core::{ptr, sync::atomic::{AtomicU32, Ordering}};
use user_lib::{chdir, close, exec, exit, fork, get_monotonic_ms, thread_create, waittid, yield_};

const CLONE_FS: usize = 0x200;
const THREAD: usize = 0x10000 | 0x100 | 0x800; // THREAD | VM | SIGHAND, deliberately not FS
const SIGCHLD: usize = 17;
const ELF: &str = "/process_fork_abi\0";
const A: &str = "/fs-a\0";
const MOUNT: &str = "/fs-mount\0";
const AT_FDCWD: usize = -100isize as usize;
const ORIGINAL_MASK: usize = 0o027;
const NEW_MASK: usize = 0o077;
static STATE: AtomicU32 = AtomicU32::new(0);

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = get_monotonic_ms() + 4000;
    while !condition() {
        assert!(get_monotonic_ms() < deadline, "FsContext handshake timed out");
        yield_();
    }
}

fn assert_cwd(expected: &[u8]) {
    let mut buf = [0; 64];
    let len = syscall(17, [buf.as_mut_ptr() as usize, buf.len(), 0, 0]);
    assert_eq!(len, (expected.len() + 1) as isize);
    assert_eq!(&buf[..expected.len()], expected);
    assert_eq!(buf[expected.len()], 0);
}

fn assert_link(path: &str, expected: &[u8]) {
    let mut buf = [0; 64];
    let len = syscall(78, [AT_FDCWD, path.as_ptr() as usize, buf.as_mut_ptr() as usize, buf.len()]);
    assert_eq!(len, expected.len() as isize, "readlink {:?}", path);
    assert_eq!(&buf[..len as usize], expected);
}

fn umask(mask: usize) -> isize {
    syscall(166, [mask, 0, 0, 0])
}

fn create_relative(path: &str, mode: u64) {
    let fd = syscall(56, [AT_FDCWD, path.as_ptr() as usize, 0o301, 0o666]); // WRONLY | CREAT | EXCL
    assert!(fd >= 0);
    let mut stat = [0u64; 16]; // Linux LP64 stat; st_mode starts at byte 16 on RV64/LA64.
    assert_eq!(syscall(80, [fd as usize, stat.as_mut_ptr() as usize, 0, 0]), 0);
    assert_eq!(stat[2] & 0o777, mode);
    assert_eq!(close(fd as usize), 0);
}

fn open_and_close(path: &str) {
    let fd = open(path, 0);
    assert!(fd >= 0, "cannot open {:?}: {}", path, fd);
    assert_eq!(close(fd as usize), 0);
}

fn init_context() {
    assert_eq!(chdir(A), 0);
    umask(ORIGINAL_MASK);
}

fn cross_group(mode: usize) {
    init_context();
    let child = match mode {
        0 => fork(),
        1 => syscall(220, [CLONE_FS, 0, 0, 0]), // explicit zero exit signal
        _ => {
            let mut args = [0; 11];
            args[0] = CLONE_FS as u64;
            args[4] = SIGCHLD as u64;
            clone3(&args)
        }
    };
    if child == 0 {
        assert_cwd(b"/fs-a");
        assert_eq!(umask(NEW_MASK | 0o1000), ORIGINAL_MASK as isize);
        assert_eq!(syscall(51, [b"/fs-jail\0".as_ptr() as usize, 0, 0, 0]), 0);
        let fd = open("/inside\0", 0o200000);
        assert!(fd >= 0);
        assert_eq!(syscall(50, [fd as usize, 0, 0, 0]), 0);
        assert_eq!(close(fd as usize), 0);
        assert_cwd(b"/inside");
        open_and_close("../inside-only\0");
        exit(0);
    }
    if mode == 1 {
        // Legacy clone must not silently turn this into a SIGCHLD child.
        assert!(child > 0);
        assert_eq!(syscall(260, [child as usize, 0, 0, 0]), -10); // ECHILD
        let mut status = -1i32;
        assert_eq!(syscall(260, [child as usize, &mut status as *mut i32 as usize, 0x8000_0000, 0]), child);
        assert_eq!(status, 0); // __WCLONE
    } else {
        check_child(child);
    }
    if mode == 0 {
        assert_cwd(b"/fs-a");
        assert_eq!(umask(ORIGINAL_MASK), ORIGINAL_MASK as isize);
        assert_eq!(open("/inside-only\0", 0), -2);
        create_relative("created-private\0", 0o640);
        open_and_close("/fs-a/created-private\0");
        println!("fs-context-fork-copy-ok");
    } else {
        assert_cwd(b"/inside");
        assert_eq!(umask(NEW_MASK), NEW_MASK as isize);
        open_and_close("/inside-only\0");
        let path = if mode == 1 { "created-clone\0" } else { "created-clone3\0" };
        create_relative(path, 0o600);
        println!("fs-context-cross-group-{}-ok", if mode == 1 { "clone" } else { "clone3" });
    }
}

extern "C" fn private_thread(_: usize) -> ! {
    assert_cwd(b"/fs-a");
    assert_eq!(chdir(MOUNT), 0);
    assert_eq!(umask(NEW_MASK), ORIGINAL_MASK as isize);
    assert_link("/proc/thread-self/cwd\0", b"/fs-mount");
    let child = fork();
    if child == 0 {
        assert_cwd(b"/fs-mount");
        assert_eq!(umask(NEW_MASK), NEW_MASK as isize);
        exit(0);
    }
    check_child(child);
    STATE.store(1, Ordering::Release);
    wait_until(|| STATE.load(Ordering::Acquire) == 2);
    exit(0);
}

fn private_thread_context() {
    init_context();
    assert_eq!(syscall(40, [0, MOUNT.as_ptr() as usize, b"tmpfs\0".as_ptr() as usize, 0]), 0);
    let tid = spawn(THREAD, 0, private_thread, 0);
    assert!(tid > 0);
    wait_until(|| STATE.load(Ordering::Acquire) == 1);
    assert_cwd(b"/fs-a");
    assert_eq!(umask(ORIGINAL_MASK), ORIGINAL_MASK as isize);
    assert_link("/proc/self/cwd\0", b"/fs-a");
    let path = alloc::format!("/proc/self/task/{}/cwd\0", tid);
    assert_link(&path, b"/fs-mount");
    assert_eq!(syscall(39, [MOUNT.as_ptr() as usize, 0, 0, 0]), -16); // EBUSY: only worker cwd pins it
    STATE.store(2, Ordering::Release);
    let tgid = user_lib::getpid() as usize;
    wait_until(|| syscall(131, [tgid, tid as usize, 0, 0]) == -3); // tgkill(0): ESRCH
    assert_eq!(syscall(39, [MOUNT.as_ptr() as usize, 0, 0, 0]), 0);
    println!("fs-context-private-thread-proc-mount-ok");
}

extern "C" fn teaching_thread(_: usize) -> ! {
    assert_cwd(b"/fs-a");
    assert_eq!(umask(NEW_MASK), ORIGINAL_MASK as isize);
    assert_eq!(chdir("/\0"), 0);
    exit(0);
}

fn teaching_thread_context() {
    init_context();
    let tid = thread_create(teaching_thread as *const () as usize, 0);
    assert!(tid > 0);
    assert_eq!(waittid(tid as usize), 0);
    assert_cwd(b"/");
    assert_eq!(umask(NEW_MASK), NEW_MASK as isize);
    println!("fs-context-teaching-thread-shared-ok");
}

fn shared_exec() {
    init_context();
    let child = syscall(220, [CLONE_FS | SIGCHLD, 0, 0, 0]);
    if child == 0 {
        let argv = [ELF.as_ptr(), b"fs-context-exec\0".as_ptr(), ptr::null()];
        panic!("FsContext exec returned {}", exec(ELF, &argv));
    }
    check_child(child);
    assert_cwd(b"/");
    assert_eq!(umask(NEW_MASK), NEW_MASK as isize);
    println!("fs-context-shared-through-exec-ok");
}

pub(super) fn check_new_image() {
    assert_cwd(b"/fs-a");
    assert_eq!(umask(NEW_MASK), ORIGINAL_MASK as isize);
    assert_eq!(chdir("/\0"), 0);
}

pub(super) fn run() {
    for mode in 0..6 {
        let child = fork();
        if child == 0 {
            match mode {
                0..=2 => cross_group(mode),
                3 => private_thread_context(),
                4 => teaching_thread_context(),
                _ => shared_exec(),
            }
            exit(0);
        }
        check_child(child);
    }
}
