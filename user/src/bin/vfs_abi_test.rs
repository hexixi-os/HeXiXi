#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;
extern crate alloc;

use alloc::format;

use core::arch::asm;
use core::convert::TryInto;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use user_lib::{close, exit, fork, get_monotonic_ms, read, sleep, waitpid, write};

const CWD: usize = (-100isize) as usize;
const PAGE: usize = 4096;
const O_CREAT: usize = 0o100;
const O_EXCL: usize = 0o200;
const O_RDWR: usize = 2;
const O_DIRECTORY: usize = 0o200000;
const O_NOFOLLOW: usize = 0o400000;
const O_PATH: usize = 0o10000000;
const O_TMPFILE: usize = 0o20200000;
const PROT_READ: usize = 1;
const PROT_WRITE: usize = 2;
const MAP_SHARED: usize = 1;
const EXT4_MAGIC: u64 = 0xef53;
const TMPFS_MAGIC: u64 = 0x0102_1994;
const PROC_MAGIC: u64 = 0x9fa0;

fn syscall6(id: usize, args: [usize; 6]) -> isize {
    unsafe { user_lib::syscall6(id, args) }
}

fn syscall(id: usize, [a, b, c, d]: [usize; 4]) -> isize {
    syscall6(id, [a, b, c, d, 0, 0])
}

fn test_capability_drop() {
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(syscall(146, [65534, 0, 0, 0]), 0); // setuid
        let mut header = [0x2008_0522_u32, 0];
        let mut caps = [[0u32; 3]; 2];
        assert_eq!(
            syscall(90, [header.as_mut_ptr() as usize, caps.as_mut_ptr() as usize, 0, 0]),
            0
        );
        assert!(caps.iter().all(|word| word[0] == 0 && word[1] == 0));
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
}

fn test_vectored_io() {
    let mut pipe = [0i32; 2];
    assert_eq!(syscall(59, [pipe.as_mut_ptr() as usize, 0, 0, 0]), 0);
    let [rx, tx] = pipe.map(|fd| fd as usize);
    let src = b"abc".as_ptr() as usize;
    let parts = [[src, 1], [src + 1, 2]];
    let bad = [[src, 1], [usize::MAX, 1]];
    let mut bytes = [0u8; 4];
    let dst = bytes.as_mut_ptr() as usize;
    let out = [[dst, 2], [dst + 2, 2]];
    assert_eq!(syscall(66, [tx, bad.as_ptr() as usize, 2, 0]), -14);
    for id in [66, 75] { // writev, vmsplice
        assert_eq!(syscall(id, [tx, parts.as_ptr() as usize, 2, 0]), 3);
        assert_eq!(syscall(65, [rx, out.as_ptr() as usize, 2, 0]), 3);
        assert_eq!(&bytes, b"abc\0");
        bytes.fill(0);
    }
    assert_eq!(close(rx), 0);
    assert_eq!(close(tx), 0);

    let fd = open_at(CWD, "/tmp/iov\0", O_CREAT | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    assert_eq!(syscall(70, [fd, parts.as_ptr() as usize, 2, 0]), 3);
    assert_eq!(syscall(69, [fd, out.as_ptr() as usize, 2, 1]), 2);
    assert_eq!(&bytes, b"bc\0\0");
    assert_eq!(close(fd), 0);
}

fn test_splice_backpressure() {
    let mut source = [0i32; 2];
    let mut dest = [0i32; 2];
    for pipe in [&mut source, &mut dest] {
        assert_eq!(syscall(59, [pipe.as_mut_ptr() as usize, 0o4000, 0, 0]), 0);
    }
    let [source_read, source_write] = source.map(|fd| fd as usize);
    let [dest_read, dest_write] = dest.map(|fd| fd as usize);
    let stat = |fd| {
        let mut stat = [0u64; 16];
        assert_eq!(syscall(80, [fd, stat.as_mut_ptr() as usize, 0, 0]), 0);
        (stat[0], stat[1])
    };
    let duplicate = syscall(23, [source_read, 0, 0, 0]);
    assert!(duplicate >= 0);
    assert_eq!(stat(source_read), stat(duplicate as usize), "dup pipe identity");
    assert_eq!(stat(source_write), stat(source_read), "pipe endpoint identity");
    let (source_dev, source_ino) = stat(source_read);
    let (dest_dev, dest_ino) = stat(dest_read);
    assert_eq!(source_dev, dest_dev, "anonymous pipes share a device");
    assert_ne!(source_ino, dest_ino, "anonymous pipes have distinct inodes");
    assert_eq!(close(duplicate as usize), 0);
    let padding = [0u8; 4096];
    let capacity = syscall(25, [dest_write, 1032, 0, 0]) as usize;
    assert!(capacity > 0 && capacity <= 4 * 1024 * 1024);
    for _ in 0..capacity / padding.len() {
        assert_eq!(write(dest_write, &padding), padding.len() as isize);
    }
    assert_eq!(write(source_write, b"abc"), 3);
    assert_eq!(syscall6(76, [source_read, 0, dest_write, 0, 3, 2]), -11);
    let mut byte = [0u8; 1];
    assert_eq!(read(dest_read, &mut byte), 1);
    assert_eq!(syscall6(76, [source_read, 0, dest_write, 0, 3, 2]), 1);
    let mut remaining = [0u8; 2];
    assert_eq!(read(source_read, &mut remaining), 2);
    assert_eq!(&remaining, b"bc");
    for fd in [source_read, source_write, dest_read, dest_write] {
        assert_eq!(close(fd), 0);
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

fn expect_poll_wakeup(fd: usize) {
    let mut watch = PollFd { fd: fd as i32, events: 1, revents: 0 };
    let timeout = [0i64, 500_000_000];
    let start = get_monotonic_ms();
    assert_eq!(
        syscall6(73, [&mut watch as *mut PollFd as usize, 1, timeout.as_ptr() as usize, 0, 0, 0]),
        1
    );
    assert_eq!(watch.revents, 1);
    assert!(get_monotonic_ms() - start < 400, "poll waited until its own timeout");
}

fn test_timerfd_poll() {
    let fd = syscall(85, [1, 0, 0, 0]);
    assert!(fd >= 0);
    let timer = [0i64, 0, 0, 25_000_000];
    assert_eq!(syscall(86, [fd as usize, 0, timer.as_ptr() as usize, 0]), 0);
    expect_poll_wakeup(fd as usize);
    assert_eq!(close(fd as usize), 0);
}

fn test_signalfd_poll() {
    const SIGUSR1: usize = 10;
    let mask = 1u64 << (SIGUSR1 - 1);
    let mask_ptr = &mask as *const u64 as usize;
    let mut old_mask = 0u64;
    let old_mask_ptr = &mut old_mask as *mut u64 as usize;
    assert_eq!(syscall(135, [0, mask_ptr, old_mask_ptr, 8]), 0);
    let fd = syscall(74, [usize::MAX, mask_ptr, 8, 0]);
    assert!(fd >= 0);
    let parent = syscall(172, [0; 4]);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        sleep(25);
        assert_eq!(syscall(129, [parent as usize, SIGUSR1, 0, 0]), 0);
        exit(0);
    }
    expect_poll_wakeup(fd as usize);
    let mut info = [0u8; 128];
    assert_eq!(read(fd as usize, &mut info), 128);
    assert_eq!(u32::from_ne_bytes(info[..4].try_into().unwrap()), SIGUSR1 as u32);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(syscall(135, [2, &old_mask as *const u64 as usize, 0, 8]), 0);
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
}

fn attachment_count(id: usize) -> u64 {
    let mut stat = [0u8; 112];
    assert_eq!(syscall(195, [id, 2, stat.as_mut_ptr() as usize, 0]), 0);
    u64::from_ne_bytes(stat[88..96].try_into().unwrap())
}

fn test_shm_replacement() {
    let old = syscall(194, [0, 2 * PAGE, 0o600, 0]);
    let new = syscall(194, [0, 2 * PAGE, 0o600, 0]);
    assert!(old > 0 && new > 0);
    let (old, new) = (old as usize, new as usize);
    let addr = syscall(196, [old, 0, 0, 0]);
    assert!(addr > 0);
    assert_eq!(syscall(196, [new, addr as usize, 0o40000, 0]), addr);
    assert_eq!(attachment_count(old), 0);
    assert_eq!(attachment_count(new), 1);
    let second_page = addr as usize + PAGE;
    assert_eq!(
        syscall6(222, [second_page, PAGE, PROT_READ | PROT_WRITE, 0x32, usize::MAX, 0]),
        second_page as isize
    );
    assert_eq!(syscall(197, [addr as usize, 0, 0, 0]), 0);
    assert_eq!(attachment_count(new), 0);
    let mut residency = 0u8;
    assert_eq!(syscall(232, [second_page, PAGE, &mut residency as *mut u8 as usize, 0]), 0);
    assert_eq!(syscall(215, [second_page, PAGE, 0, 0]), 0);
    for id in [old, new] {
        assert_eq!(syscall(195, [id, 0, 0, 0]), 0);
    }
}

fn test_flock_release() {
    let name = "/tmp/flock-release\0";
    let fd = open_at(CWD, name, O_CREAT | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    let duplicate = syscall(23, [fd, 0, 0, 0]);
    assert!(duplicate > fd as isize);
    assert_eq!(syscall(32, [fd, 2, 0, 0]), 0);
    assert_eq!(syscall(436, [fd, duplicate as usize, 0, 0]), 0);

    let independent = open_at(CWD, name, O_RDWR);
    assert!(independent >= 0);
    assert_eq!(syscall(32, [independent as usize, 2 | 4, 0, 0]), 0);
    assert_eq!(close(independent as usize), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        let fd = open_at(CWD, name, O_RDWR);
        assert!(fd >= 0);
        assert_eq!(syscall(32, [fd as usize, 2 | 4, 0, 0]), 0);
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    let fd = open_at(CWD, name, O_RDWR);
    assert!(fd >= 0);
    assert_eq!(syscall(32, [fd as usize, 2 | 4, 0, 0]), 0);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(unlink(CWD, name), 0);
}

fn open_at(dir: usize, name: &str, flags: usize) -> isize {
    syscall(56, [dir, name.as_ptr() as usize, flags, 0o600])
}

fn read_link(dir: usize, name: &str, data: &mut [u8]) -> isize {
    syscall(
        78,
        [
            dir,
            name.as_ptr() as usize,
            data.as_mut_ptr() as usize,
            data.len(),
        ],
    )
}

fn link_at(target: &str, dir: usize, name: &str) -> isize {
    syscall(
        36,
        [target.as_ptr() as usize, dir, name.as_ptr() as usize, 0],
    )
}

fn unlink(dir: usize, name: &str) -> isize {
    syscall(35, [dir, name.as_ptr() as usize, 0, 0])
}

fn statfs_type(path: &str) -> u64 {
    let mut buf = [0u8; 120];
    assert_eq!(
        syscall(43, [path.as_ptr() as usize, buf.as_mut_ptr() as usize, 0, 0]),
        0,
        "statfs {} failed",
        path
    );
    u64::from_le_bytes(buf[0..8].try_into().unwrap())
}

fn fstatfs_type(fd: usize) -> u64 {
    let mut buf = [0u8; 120];
    assert_eq!(syscall(44, [fd, buf.as_mut_ptr() as usize, 0, 0]), 0);
    u64::from_le_bytes(buf[0..8].try_into().unwrap())
}

fn stat_dev(path: &str) -> u64 {
    let mut st = [0u8; 128];
    assert_eq!(
        syscall(79, [CWD, path.as_ptr() as usize, st.as_mut_ptr() as usize, 0]),
        0
    );
    u64::from_le_bytes(st[0..8].try_into().unwrap())
}

fn expect_contents(dir: usize, name: &str, expected: &[u8]) {
    let fd = open_at(dir, name, 0);
    assert!(fd >= 0, "open {} returned {}", name, fd);
    let mut data = [0; 160];
    assert_eq!(read(fd as usize, &mut data), expected.len() as isize);
    assert_eq!(&data[..expected.len()], expected);
    assert_eq!(close(fd as usize), 0);
}

fn test_mounts_and_tmpfs() {
    assert_eq!(statfs_type("/fixture\0"), EXT4_MAGIC);
    assert_eq!(statfs_type("/proc\0"), PROC_MAGIC);
    for path in ["/tmp\0", "/var/tmp\0", "/dev/shm\0"] {
        assert_eq!(statfs_type(path), TMPFS_MAGIC);
    }
    let tmp_dev = stat_dev("/tmp\0");
    let vartmp_dev = stat_dev("/var/tmp\0");
    let shm_dev = stat_dev("/dev/shm\0");
    assert_ne!(tmp_dev, vartmp_dev);
    assert_ne!(tmp_dev, shm_dev);
    assert_ne!(vartmp_dev, shm_dev);

    let dir = open_at(CWD, "/tmp\0", O_DIRECTORY);
    assert!(dir >= 0);
    assert_eq!(close(dir as usize), 0);
    let anonymous = open_at(CWD, "/tmp\0", O_TMPFILE | O_RDWR);
    assert!(anonymous >= 0);
    assert_eq!(write(anonymous as usize, b"tmpfile"), 7);
    assert_eq!(close(anonymous as usize), 0);
    assert_eq!(open_at(CWD, "/tmp\0", O_TMPFILE & !O_DIRECTORY | O_RDWR), -22);

    let tmp_file = open_at(CWD, "/tmp/cross\0", O_CREAT | O_EXCL | O_RDWR);
    assert!(tmp_file >= 0);
    assert_eq!(fstatfs_type(tmp_file as usize), TMPFS_MAGIC);
    assert_eq!(close(tmp_file as usize), 0);
    assert_eq!(
        syscall(
            38,
            [
                CWD,
                b"/tmp/cross\0".as_ptr() as usize,
                CWD,
                b"/var/tmp/cross\0".as_ptr() as usize
            ]
        ),
        -18
    );
    assert_eq!(unlink(CWD, "/tmp/cross\0"), 0);

    // Unknown fstype -> ENODEV; unmounted dir -> EINVAL; system mount -> EBUSY.
    assert_eq!(
        syscall6(
            40,
            [
                b"none\0".as_ptr() as usize,
                b"/fixture/data\0".as_ptr() as usize,
                b"nosuchfs\0".as_ptr() as usize,
                0,
                0,
                0,
            ]
        ),
        -19
    );
    assert_eq!(syscall(39, [b"/fixture/data\0".as_ptr() as usize, 0, 0, 0]), -22);
    assert_eq!(syscall(39, [b"/proc\0".as_ptr() as usize, 0, 0, 0]), -16);

    // Mount tmpfs over /fixture/data: shadows lower files until unmounted.
    assert_eq!(
        syscall6(
            40,
            [
                b"tmpfs\0".as_ptr() as usize,
                b"/fixture/data\0".as_ptr() as usize,
                b"tmpfs\0".as_ptr() as usize,
                0,
                0,
                0,
            ]
        ),
        0
    );
    assert_eq!(statfs_type("/fixture/data\0"), TMPFS_MAGIC);
    assert_eq!(open_at(CWD, "/fixture/data/value\0", 0), -2);
    let mounts_fd = open_at(CWD, "/proc/mounts\0", 0);
    assert!(mounts_fd >= 0);
    let mut mounts_buf = [0u8; 512];
    let mounts_len = read(mounts_fd as usize, &mut mounts_buf) as usize;
    assert!(mounts_buf[..mounts_len]
        .windows(19)
        .any(|w| w == b"/fixture/data tmpfs"));
    assert_eq!(close(mounts_fd as usize), 0);

    let upper_fd = open_at(CWD, "/fixture/data/upper\0", O_CREAT | O_EXCL | O_RDWR);
    assert!(upper_fd >= 0);
    assert_eq!(write(upper_fd as usize, b"mounted"), 7);
    // Busy while upper_fd is open.
    assert_eq!(syscall(39, [b"/fixture/data\0".as_ptr() as usize, 0, 0, 0]), -16);
    assert_eq!(close(upper_fd as usize), 0);
    assert_eq!(syscall(39, [b"/fixture/data\0".as_ptr() as usize, 0, 0, 0]), 0);
    assert_eq!(open_at(CWD, "/fixture/data/upper\0", 0), -2);
    expect_contents(CWD, "/fixture/data/value\0", b"payload");

    // Lazy unmount (MNT_DETACH = 2) detaches namespace while open handle stays valid.
    assert_eq!(
        syscall6(
            40,
            [
                b"tmpfs\0".as_ptr() as usize,
                b"/fixture/data\0".as_ptr() as usize,
                b"tmpfs\0".as_ptr() as usize,
                0,
                0,
                0,
            ]
        ),
        0
    );
    let lazy_fd = open_at(CWD, "/fixture/data/lazy\0", O_CREAT | O_EXCL | O_RDWR);
    assert!(lazy_fd >= 0);
    assert_eq!(write(lazy_fd as usize, b"ok"), 2);
    assert_eq!(syscall(39, [b"/fixture/data\0".as_ptr() as usize, 2, 0, 0]), 0);
    expect_contents(CWD, "/fixture/data/value\0", b"payload");
    assert_eq!(syscall(62, [lazy_fd as usize, 0, 0, 0]), 0);
    let mut lazy_bytes = [0u8; 2];
    assert_eq!(read(lazy_fd as usize, &mut lazy_bytes), 2);
    assert_eq!(&lazy_bytes, b"ok");
    assert_eq!(close(lazy_fd as usize), 0);
}

fn test_devices_and_lib_links() {
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    for dev in ["/dev/random\0", "/dev/urandom\0"] {
        let fd = open_at(CWD, dev, O_RDWR);
        assert!(fd >= 0, "open {} returned {}", dev, fd);
        assert_eq!(read(fd as usize, &mut a), 32);
        assert_eq!(read(fd as usize, &mut b), 32);
        assert_ne!(a, b);
        assert_eq!(write(fd as usize, b"seed"), 4);
        assert_eq!(close(fd as usize), 0);
    }
    assert_eq!(syscall(278, [a.as_mut_ptr() as usize, a.len(), 0, 0]), 32);
    assert_eq!(syscall(278, [b.as_mut_ptr() as usize, b.len(), 0, 0]), 32);
    assert_ne!(a, b);
    assert_eq!(syscall(278, [a.as_mut_ptr() as usize, a.len(), 0x100, 0]), -22);
    assert_eq!(syscall(278, [usize::MAX, 16, 0, 0]), -14);

    // /dev/zero shared mmap across fork.
    let zero = open_at(CWD, "/dev/zero\0", O_RDWR);
    assert!(zero >= 0);
    let shared_zero = syscall6(
        222,
        [0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, zero as usize, 0],
    );
    assert!(shared_zero > 0);
    assert_eq!(close(zero as usize), 0);
    let zero_word = unsafe { &*(shared_zero as *const AtomicU32) };
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        zero_word.store(0x55aa_1234, Ordering::Release);
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(pid as usize, &mut status), pid);
    assert_eq!(status, 0);
    assert_eq!(zero_word.load(Ordering::Acquire), 0x55aa_1234);
    assert_eq!(syscall(215, [shared_zero as usize, PAGE, 0, 0]), 0);

    // Boot-time /lib64 -> /lib compatibility link when /lib is present.
    let mut link_buf = [0u8; 16];
    assert_eq!(read_link(CWD, "/lib64\0", &mut link_buf), 4);
    assert_eq!(&link_buf[..4], b"/lib");
    expect_contents(CWD, "/lib64/runtime.marker\0", b"lib-ok");
}

fn test_shared_futex() {
    let shm = open_at(CWD, "/dev/shm/futex.bin\0", O_CREAT | O_EXCL | O_RDWR);
    assert!(shm >= 0);
    let shm = shm as usize;
    assert_eq!(syscall(46, [shm, PAGE, 0, 0]), 0);
    let parent_map = syscall6(222, [0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, shm, 0]);
    assert!(parent_map > 0);
    let parent_addr = parent_map as usize;
    let state = unsafe { &*(parent_addr as *const AtomicU32) };
    let exit_tid = unsafe { &*((parent_addr + 4) as *const AtomicU32) };
    state.store(0, Ordering::SeqCst);
    exit_tid.store(u32::MAX, Ordering::SeqCst);

    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        // Remap the same /dev/shm page at a different virtual address in the child.
        let extra = syscall6(222, [0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, shm, 0]);
        assert!(extra > 0 && extra as usize != parent_addr);
        assert_eq!(syscall(215, [parent_addr, PAGE, 0, 0]), 0);
        let child_addr = extra as usize;
        let child_state = unsafe { &*(child_addr as *const AtomicU32) };
        let my_tid = syscall(96, [child_addr + 4, 0, 0, 0]); // set_tid_address on shared word
        assert!(my_tid > 0);
        unsafe { *((child_addr + 4) as *mut u32) = my_tid as u32 };
        sleep(20);
        child_state.store(1, Ordering::Release);
        assert!(syscall6(98, [child_addr, 1, 1, 0, 0, 0]) >= 0); // FUTEX_WAKE (shared)
        sleep(20);
        exit(0);
    }

    while state.load(Ordering::Acquire) == 0 {
        let rc = syscall6(98, [parent_addr, 0, 0, 0, 0, 0]); // FUTEX_WAIT (shared)
        assert!(rc == 0 || rc == -11, "unexpected futex wait rc={}", rc);
    }
    assert_eq!(state.load(Ordering::Acquire), 1);

    // Wait for child exit to clear exit_tid to 0 and FUTEX_WAKE the shared word.
    loop {
        let cur = exit_tid.load(Ordering::Acquire);
        if cur == 0 {
            break;
        }
        let rc = syscall6(98, [parent_addr + 4, 0, cur as usize, 0, 0, 0]);
        assert!(rc == 0 || rc == -11, "unexpected clear_child_tid wait rc={}", rc);
    }
    let mut status = 0;
    assert_eq!(waitpid(pid as usize, &mut status), pid);
    assert_eq!(status, 0);
    assert_eq!(syscall(215, [parent_addr, PAGE, 0, 0]), 0);
    assert_eq!(close(shm), 0);
    assert_eq!(unlink(CWD, "/dev/shm/futex.bin\0"), 0);
}

fn test_madvise_remove() {
    let path = "/dev/shm/remove.bin\0";
    let fd = open_at(CWD, path, O_CREAT | O_EXCL | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    assert_eq!(syscall(46, [fd, 3 * PAGE, 0, 0]), 0);
    let map = |prot, flags, len, offset| {
        let addr = syscall6(222, [0, len, prot, flags, fd, offset]);
        assert!(addr > 0);
        addr as usize
    };
    let writeable = map(PROT_READ | PROT_WRITE, MAP_SHARED, 3 * PAGE, 0);
    let alias = map(PROT_READ, MAP_SHARED, PAGE, PAGE);
    let private = map(PROT_READ | PROT_WRITE, 2, PAGE, PAGE);
    let byte = |addr| unsafe { &*(addr as *const AtomicU32) };
    for (index, &value) in [11, 22, 33].iter().enumerate() {
        byte(writeable + index * PAGE).store(value, Ordering::Relaxed);
    }
    assert_eq!(byte(alias).load(Ordering::Relaxed), 22);
    assert_eq!(syscall(233, [private, PAGE, 9, 0]), -13); // MADV_REMOVE
    assert_eq!(syscall(233, [writeable + PAGE, PAGE, 9, 0]), 0);
    assert_eq!(byte(alias).load(Ordering::Relaxed), 0);
    assert_eq!(byte(writeable).load(Ordering::Relaxed), 11);
    assert_eq!(byte(writeable + 2 * PAGE).load(Ordering::Relaxed), 33);
    let mut data = [0xff; 4];
    assert_eq!(syscall(62, [fd, PAGE, 0, 0]), PAGE as isize);
    assert_eq!(read(fd, &mut data), 4);
    assert_eq!(data, [0; 4]);
    assert_eq!(syscall(62, [fd, 0, 2, 0]), (3 * PAGE) as isize);
    for (addr, len) in [(writeable, 3 * PAGE), (alias, PAGE), (private, PAGE)] {
        assert_eq!(syscall(215, [addr, len, 0, 0]), 0);
    }
    assert_eq!(close(fd), 0);
    assert_eq!(unlink(CWD, path), 0);
}

const O_CLOEXEC: usize = 0o2000000;

fn fd_flags(fd: usize) -> isize {
    syscall(25, [fd, 1, 0, 0]) // F_GETFD
}

fn first_free(source: usize) -> usize {
    let fd = syscall(23, [source, 0, 0, 0]);
    assert!(fd >= 0);
    assert_eq!(close(fd as usize), 0);
    fd as usize
}

fn test_fd_table() {
    let path = "/tmp/fd-table-test\0";
    let fd = open_at(CWD, path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC);
    assert!(fd >= 0);
    let fd = fd as usize;
    assert_eq!(write(fd, b"abc"), 3);
    let dup = syscall(23, [fd, 0, 0, 0]);
    assert!(dup >= 0);
    let dup = dup as usize;
    assert_eq!(fd_flags(fd), 1);
    assert_eq!(fd_flags(dup), 0);
    assert_eq!(syscall(24, [usize::MAX, dup, O_CLOEXEC, 0]), -9);
    assert_eq!(fd_flags(dup), 0, "invalid dup3 source changed its target");
    assert_eq!(syscall(62, [fd, 0, 0, 0]), 0);
    let mut byte = [0u8; 1];
    assert_eq!(read(dup, &mut byte), 1);
    assert_eq!(&byte, b"a");
    assert_eq!(read(fd, &mut byte), 1);
    assert_eq!(&byte, b"b", "dup must share the open offset");
    assert_eq!(syscall(29, [dup, 0x5451, 0, 0]), 0); // FIOCLEX
    assert_eq!(fd_flags(dup), 1);
    assert_eq!(syscall(29, [dup, 0x5450, 0, 0]), 0); // FIONCLEX
    assert_eq!(fd_flags(dup), 0);

    let first = first_free(fd);
    let mut old_limits = [0usize; 2];
    assert_eq!(syscall(261, [0, 7, 0, old_limits.as_mut_ptr() as usize]), 0);
    let limit = [first, old_limits[1]];
    assert_eq!(syscall(261, [0, 7, limit.as_ptr() as usize, 0]), 0);
    assert_eq!(open_at(CWD, path, O_RDWR | 0o1000), -24); // O_TRUNC, EMFILE
    assert_eq!(open_at(CWD, "/tmp/fd-should-not-exist\0", O_CREAT | O_RDWR), -24);
    assert_eq!(syscall(62, [fd, 0, 0, 0]), 0);
    let mut data = [0u8; 3];
    assert_eq!(read(fd, &mut data), 3);
    assert_eq!(&data, b"abc", "EMFILE must not truncate an existing file");

    let limit = [first + 1, old_limits[1]];
    assert_eq!(syscall(261, [0, 7, limit.as_ptr() as usize, 0]), 0);
    let mut pair = [-1i32; 2];
    let out = pair.as_mut_ptr() as usize;
    assert_eq!(syscall(59, [out, O_CLOEXEC, 0, 0]), -24);
    assert_eq!(syscall(199, [1, 1 | O_CLOEXEC, 0, out]), -24);
    assert_eq!(pair, [-1, -1]);
    assert_eq!(first_free(fd), first, "pair failure leaked a descriptor");
    assert_eq!(syscall(261, [0, 7, old_limits.as_ptr() as usize, 0]), 0);
    assert_eq!(open_at(CWD, "/tmp/fd-should-not-exist\0", 0), -2);
    assert_eq!(open_at(CWD, path, O_DIRECTORY), -20);
    assert_eq!(syscall(59, [1, 0, 0, 0]), -14);
    assert_eq!(syscall(199, [1, 1, 0, 1]), -14);
    assert_eq!(first_free(fd), first, "fd leaked on validation or VFS failure");
    for (number, args) in [(59, [out, O_CLOEXEC, 0, 0]), (199, [1, 1 | O_CLOEXEC, 0, out])] {
        assert_eq!(syscall(number, args), 0);
        assert_eq!(pair[0], first as i32);
        assert!(pair[1] > pair[0]);
        for endpoint in pair {
            assert_eq!(fd_flags(endpoint as usize), 1);
            assert_eq!(close(endpoint as usize), 0);
        }
    }

    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(close(dup), 0);
        assert_eq!(syscall(25, [fd, 2, 0, 0]), 0); // F_SETFD
        assert_eq!(fd_flags(fd), 0);
        assert_eq!(syscall(24, [fd, 73, O_CLOEXEC, 0]), 73);
        assert_eq!(syscall(24, [fd, 74, 0, 0]), 74);
        let argv = [b"/vfs_abi_test\0".as_ptr(), b"fd-exec\0".as_ptr(), core::ptr::null()];
        assert_eq!(user_lib::exec("/tmp/nonexistent-exec\0", &argv), -2);
        assert_eq!(fd_flags(73), 1, "failed exec changed CLOEXEC state");
        let error = user_lib::exec("/vfs_abi_test\0", &argv);
        panic!("fd exec test returned {}", error);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(fd_flags(fd), 1);
    assert_eq!(fd_flags(dup), 0);
    assert_eq!(syscall(436, [dup, dup, 2 | 4, 0]), 0); // private UNSHARE | CLOEXEC
    assert_eq!(fd_flags(dup), 1);
    assert_eq!(close(dup), 0);
    assert_eq!(close(fd), 0);
    assert_eq!(unlink(CWD, path), 0);
    println!("fd-table-abi-ok");
}

extern "C" fn accept_worker(listener: usize) -> ! {
    exit(syscall(242, [listener, 0, 0, 0]) as i32);
}

fn test_fd_reservation() {
    let addr = [1u8, 0, 0, b'f', b'd', b'-', b't', b'e', b's', b't'];
    let listener = syscall(198, [1, 1, 0, 0]);
    let client = syscall(198, [1, 1, 0, 0]);
    assert!(listener >= 0 && client >= 0);
    let (listener, client) = (listener as usize, client as usize);
    assert_eq!(syscall(200, [listener, addr.as_ptr() as usize, addr.len(), 0]), 0);
    assert_eq!(syscall(201, [listener, 1, 0, 0]), 0);
    let first = first_free(listener);
    // accept cannot finish until connect below. Probe the first two free slots:
    // the parent temporarily occupies at most one, so the worker must choose
    // one of these two (the second may be a sparse target).
    let second = syscall(25, [listener, 0, first + 1, 0]); // F_DUPFD
    assert!(second > first as isize);
    assert_eq!(close(second as usize), 0);
    let second = second as usize;
    let thread = user_lib::thread_create(accept_worker as *const () as usize, listener);
    assert!(thread > 0);
    let deadline = get_monotonic_ms() + 2000;
    let reserved = 'probe: loop {
        for target in [first, second] {
            match syscall(24, [listener, target, 0, 0]) {
                -16 => break 'probe target, // EBUSY: reserved, not yet open
                fd if fd == target as isize => assert_eq!(close(target), 0),
                other => panic!("dup3 during accept: {}", other),
            }
        }
        assert!(get_monotonic_ms() < deadline, "accept did not reserve a descriptor");
        user_lib::yield_();
    };
    assert_eq!(fd_flags(reserved), -9);
    assert_eq!(close(reserved), -9);
    assert_eq!(syscall(436, [reserved, reserved, 0, 0]), 0);
    assert_eq!(syscall(24, [listener, reserved, 0, 0]), -16);
    assert_eq!(syscall(436, [reserved, reserved, 4, 0]), 0);
    let next = syscall(25, [listener, 0, reserved, 0]);
    assert!(next > reserved as isize);
    assert_eq!(close(next as usize), 0);
    assert_eq!(syscall(203, [client, addr.as_ptr() as usize, addr.len(), 0]), 0);
    assert_eq!(user_lib::waittid(thread as usize), reserved as isize);
    assert_eq!(fd_flags(reserved), 1, "install lost CLOEXEC set during reservation");
    assert_eq!(close(reserved), 0);
    assert_eq!(syscall(25, [listener, 4, 0o4000, 0]), 0); // F_SETFL / O_NONBLOCK
    assert_eq!(syscall(242, [listener, 0, 0, 0]), -11);
    assert_eq!(first_free(listener), first, "failed accept leaked its reservation");
    assert_eq!(close(client), 0);
    assert_eq!(close(listener), 0);
    println!("fd-reservation-abi-ok");
}

const OPEN_WORKERS: usize = 4;
const OPEN_ROUNDS: usize = 48;
const OPEN_FILE: &str = "/tmp/fd-concurrent-open\0";
static OPENED: AtomicUsize = AtomicUsize::new(0);
static CLOSED: AtomicUsize = AtomicUsize::new(0);

fn open_barrier(count: &AtomicUsize, total: usize) {
    count.fetch_add(1, Ordering::AcqRel);
    while count.load(Ordering::Acquire) < total {
        user_lib::yield_();
    }
}

extern "C" fn open_worker(_: usize) -> ! {
    for round in 1..=OPEN_ROUNDS {
        let fd = open_at(CWD, OPEN_FILE, 0);
        assert!(fd >= 0);
        let fd = fd as usize;
        open_barrier(&OPENED, round * OPEN_WORKERS);
        let mut byte = [0u8; 1];
        assert_eq!(read(fd, &mut byte), 1, "concurrent opens reused a live descriptor");
        assert_eq!(&byte, b"x");
        assert_eq!(close(fd), 0);
        open_barrier(&CLOSED, round * OPEN_WORKERS);
    }
    exit(0);
}

fn test_concurrent_open() {
    let fd = open_at(CWD, OPEN_FILE, O_CREAT | O_EXCL | O_RDWR);
    assert!(fd >= 0);
    assert_eq!(write(fd as usize, b"x"), 1);
    assert_eq!(close(fd as usize), 0);
    let mut tids = [0; OPEN_WORKERS];
    for tid in &mut tids {
        *tid = user_lib::thread_create(open_worker as *const () as usize, 0);
        assert!(*tid > 0);
    }
    for tid in tids {
        assert_eq!(user_lib::waittid(tid as usize), 0);
    }
    assert_eq!(unlink(CWD, OPEN_FILE), 0);
    println!("fd-concurrent-open-ok");
}

#[repr(C)]
struct RecordLock {
    kind: i16,
    whence: i16,
    pad: u32,
    start: i64,
    len: i64,
    pid: i32,
    pad_tail: u32,
}

fn record_lock(fd: usize, command: usize) -> (isize, RecordLock) {
    let mut lock = RecordLock { kind: 1, whence: 0, pad: 0, start: 0, len: 1, pid: 0, pad_tail: 0 };
    let rc = syscall(25, [fd, command, &mut lock as *mut RecordLock as usize, 0]);
    (rc, lock)
}

fn get_lock(fd: usize) -> RecordLock {
    let (rc, lock) = record_lock(fd, 5); // F_GETLK
    assert_eq!(rc, 0);
    lock
}

const FILES_UNSHARE_PATH: &str = "/tmp/fd-unshare-lock\0";

fn listing_has_fd(dir: usize, fd: usize) -> bool {
    let expected = format!("{}\0", fd);
    let mut buf = [0; 512];
    loop {
        let bytes = syscall(61, [dir, buf.as_mut_ptr() as usize, buf.len(), 0]); // getdents64
        assert!(bytes >= 0);
        if bytes == 0 {
            return false;
        }
        let mut offset = 0;
        while offset < bytes as usize {
            let length = u16::from_ne_bytes(buf[offset + 16..offset + 18].try_into().unwrap()) as usize;
            assert!(length >= 20 && offset + length <= bytes as usize);
            if buf[offset + 19..offset + length].starts_with(expected.as_bytes()) {
                return true;
            }
            offset += length;
        }
    }
}

extern "C" fn unshare_worker(pair: usize) -> ! {
    let (fd, alias) = (pair >> 32, pair as u32 as usize);
    assert_eq!(get_lock(fd).kind, 2, "before unshare the POSIX lock is our table's");
    assert_eq!(syscall(436, [fd, fd, 2 | 4, 0]), 0); // UNSHARE | CLOEXEC
    assert_eq!(fd_flags(fd), 1);
    // Open the proc dirs before closing alias, so neither dir fd reuses it.
    let leader_dir = open_at(CWD, "/proc/self/fd\0", O_DIRECTORY);
    let local_dir = open_at(CWD, "/proc/thread-self/fd\0", O_DIRECTORY);
    assert!(leader_dir >= 0 && local_dir >= 0);
    assert_eq!(close(alias), 0);
    assert!(listing_has_fd(leader_dir as usize, alias));
    assert!(!listing_has_fd(local_dir as usize, alias));
    assert_eq!(close(leader_dir as usize), 0);
    assert_eq!(close(local_dir as usize), 0);
    let lock = get_lock(fd);
    assert_eq!(lock.kind, 1, "the sibling table still owns its POSIX lock");
    assert_eq!(lock.pid as isize, syscall(172, [0; 4]));
    assert_eq!(record_lock(fd, 6).0, -11); // another Files owner conflicts

    let mut target = [0u8; 96];
    let leader = format!("/proc/self/fd/{}\0", alias);
    let local = format!("/proc/thread-self/fd/{}\0", alias);
    let n = read_link(CWD, &leader, &mut target);
    assert!(n > 0);
    assert_eq!(&target[..n as usize], &FILES_UNSHARE_PATH.as_bytes()[..FILES_UNSHARE_PATH.len() - 1]);
    assert_eq!(read_link(CWD, &local, &mut target), -2);

    let replacement = open_at(CWD, "/dev/null\0", O_RDWR);
    assert!(replacement >= 0);
    let replacement = replacement as usize;
    if replacement != alias {
        assert_eq!(syscall(24, [replacement, alias, 0, 0]), alias as isize);
        assert_eq!(close(replacement), 0);
    }
    let n = read_link(CWD, &local, &mut target);
    assert!(n > 0);
    assert_eq!(&target[..n as usize], b"/dev/null");
    // Leave this alias open: only the worker's private binding is retired.
    exit(0);
}

fn test_files_unshare() {
    let fd = open_at(CWD, FILES_UNSHARE_PATH, O_CREAT | O_EXCL | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    let alias = syscall(23, [fd, 0, 0, 0]);
    assert!(alias >= 0);
    let alias = alias as usize;
    assert_eq!(record_lock(fd, 6).0, 0); // F_SETLK write lock
    let tid = user_lib::thread_create(unshare_worker as *const () as usize, (fd << 32) | alias);
    assert!(tid > 0);
    assert_eq!(user_lib::waittid(tid as usize), 0);
    assert_eq!(fd_flags(fd), 0);
    assert_eq!(fd_flags(alias), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(get_lock(fd).kind, 1, "worker exit released the leader's lock");
        exit(0);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(close(alias), 0);
    assert_eq!(close(fd), 0);
    assert_eq!(unlink(CWD, FILES_UNSHARE_PATH), 0);
    println!("fd-unshare-abi-ok");
}

fn clone_shared_files(use_clone3: bool) -> isize {
    const CLONE_FILES: usize = 0x400;
    if use_clone3 {
        let mut args = [0u64; 11];
        args[0] = CLONE_FILES as u64;
        args[4] = 17; // SIGCHLD
        syscall(435, [args.as_ptr() as usize, core::mem::size_of_val(&args), 0, 0])
    } else {
        syscall(220, [CLONE_FILES | 17, 0, 0, 0])
    }
}

fn test_clone_files() {
    let path = "/tmp/fd-clone-files\0";
    let fd = open_at(CWD, path, O_CREAT | O_EXCL | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    assert_eq!(record_lock(fd, 6).0, 0);
    for clone3 in [false, true] {
        let ephemeral = open_at(CWD, "/dev/null\0", 0);
        assert!(ephemeral >= 0);
        let ephemeral = ephemeral as usize;
        let child = clone_shared_files(clone3);
        assert!(child >= 0);
        if child == 0 {
            assert_eq!(get_lock(fd).kind, 2, "CLONE_FILES must share the POSIX owner");
            assert_eq!(close(ephemeral), 0);
            assert_eq!(syscall(25, [fd, 2, 1, 0]), 0);
            exit(0);
        }
        let mut status = -1;
        assert_eq!(waitpid(child as usize, &mut status), child);
        assert_eq!(status, 0);
        assert_eq!(fd_flags(ephemeral), -9);
        assert_eq!(fd_flags(fd), 1, "shared child's exit closed its table for the parent");
        assert_eq!(syscall(25, [fd, 2, 0, 0]), 0);
    }
    // Even a single-thread group can share its table with another group.
    let alias = syscall(23, [fd, 0, 0, 0]);
    assert!(alias >= 0);
    let alias = alias as usize;
    let child = clone_shared_files(false);
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(syscall(436, [alias, alias, 2, 0]), 0); // CLOSE_RANGE_UNSHARE
        assert_eq!(fd_flags(alias), -9);
        exit(0);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(fd_flags(alias), 0);
    assert_eq!(close(alias), 0);
    assert_eq!(record_lock(fd, 6).0, 0); // closing any alias dropped the old lock
    assert_eq!(syscall(24, [fd, 73, O_CLOEXEC, 0]), 73);
    assert_eq!(syscall(24, [fd, 74, 0, 0]), 74);
    let child = clone_shared_files(true);
    assert!(child >= 0);
    if child == 0 {
        let argv = [b"/vfs_abi_test\0".as_ptr(), b"fd-exec\0".as_ptr(), core::ptr::null()];
        assert_eq!(user_lib::exec("/tmp/nonexistent-exec\0", &argv), -2);
        assert_eq!(fd_flags(73), 1);
        let error = user_lib::exec("/vfs_abi_test\0", &argv);
        panic!("CLONE_FILES exec returned {}", error);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(fd_flags(73), 1);
    assert_eq!(fd_flags(74), 0);
    let observer = fork();
    assert!(observer >= 0);
    if observer == 0 {
        assert_eq!(get_lock(fd).kind, 1, "exec in a shared child released the parent's locks");
        exit(0);
    }
    assert_eq!(waitpid(observer as usize, &mut status), observer);
    assert_eq!(status, 0);
    for descriptor in [73, 74, fd] {
        assert_eq!(close(descriptor), 0);
    }
    assert_eq!(unlink(CWD, path), 0);
    println!("fd-clone-files-abi-ok");
}

fn test_record_lock_handoff() {
    let path = "/tmp/fd-record-lock-wait\0";
    let fd = open_at(CWD, path, O_CREAT | O_EXCL | O_RDWR);
    assert!(fd >= 0);
    let fd = fd as usize;
    let alias = syscall(23, [fd, 0, 0, 0]);
    assert!(alias >= 0);
    assert_eq!(record_lock(fd, 6).0, 0);
    let mut sync = [0i32; 2];
    assert_eq!(syscall(59, [sync.as_mut_ptr() as usize, 0, 0, 0]), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(write(sync[1] as usize, b"x"), 1);
        assert_eq!(record_lock(fd, 7).0, 0); // F_SETLKW, waits for the parent's close
        exit(0);
    }
    let mut byte = [0];
    assert_eq!(read(sync[0] as usize, &mut byte), 1);
    // Give the other table a chance to park in F_SETLKW on a one-core run too.
    sleep(10);
    assert_eq!(close(alias as usize), 0);
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(get_lock(fd).kind, 2, "last task exit must release its table's lock");
    for descriptor in [fd, sync[0] as usize, sync[1] as usize] {
        assert_eq!(close(descriptor), 0);
    }
    assert_eq!(unlink(CWD, path), 0);
    println!("fd-posix-handoff-ok");
}

#[repr(align(16))]
struct CloneStack([u8; 2 * PAGE]);
static mut PRIVATE_FILES_STACK: CloneStack = CloneStack([0; 2 * PAGE]);
static PRIVATE_FILES_TID: AtomicU32 = AtomicU32::new(u32::MAX);
static PRIVATE_FILES_OK: AtomicU32 = AtomicU32::new(0);

extern "C" fn private_files_thread(fd: usize) -> ! {
    assert_eq!(fd_flags(fd), 0);
    assert_eq!(close(fd), 0);
    PRIVATE_FILES_OK.store(1, Ordering::Release);
    exit(0);
}

// THREAD | VM | FS | SIGHAND. CLONE_FILES is optional for this group.
const CLONE_THREAD_BASE: usize = 0x10000 | 0x100 | 0x200 | 0x800;

fn clone_files_thread(fd: usize, entry: extern "C" fn(usize) -> !, flags: usize, ctid: usize) -> isize {
    let tid: isize;
    unsafe {
        let stack_top = core::ptr::addr_of_mut!(PRIVATE_FILES_STACK.0).cast::<u8>().add(2 * PAGE);
        // Without SETTLS, the extra copy of child_tid in the other ABI slot is ignored.
        #[cfg(target_arch = "riscv64")]
        asm!(
            "ecall",
            "bnez a0, 2f",
            "mv a0, a5",
            "jalr a6",
            "2:",
            inlateout("a0") flags => tid,
            in("a1") stack_top,
            in("a2") 0usize,
            in("a3") ctid,
            in("a4") ctid,
            in("a5") fd,
            in("a6") entry,
            in("a7") 220usize,
        );
        #[cfg(target_arch = "loongarch64")]
        asm!(
            "syscall 0",
            "bnez $a0, 2f",
            "move $a0, $a5",
            "jirl $ra, $a6, 0",
            "2:",
            inlateout("$a0") flags => tid,
            in("$a1") stack_top,
            in("$a2") 0usize,
            in("$a3") ctid,
            in("$a4") ctid,
            in("$a5") fd,
            in("$a6") entry,
            in("$a7") 220usize,
        );
    }
    tid
}

fn test_clone_thread_files(shared: bool) {
    // Run the private case first, without pre-faulting its clear_child_tid word.
    // The next case reuses this stack only after its first user thread left it.
    if shared {
        PRIVATE_FILES_TID.store(u32::MAX, Ordering::Relaxed);
        PRIVATE_FILES_OK.store(0, Ordering::Relaxed);
    }
    let fd = open_at(CWD, "/dev/null\0", 0);
    assert!(fd >= 0);
    let flags = CLONE_THREAD_BASE | 0x200000 | if shared { 0x400 } else { 0 };
    let tid = clone_files_thread(fd as usize, private_files_thread, flags, &PRIVATE_FILES_TID as *const _ as usize);
    assert!(tid > 0);
    let deadline = get_monotonic_ms() + 2000;
    while PRIVATE_FILES_TID.load(Ordering::Acquire) != 0 {
        if get_monotonic_ms() >= deadline {
            let alive = syscall(131, [user_lib::getpid() as usize, tid as usize, 0, 0]);
            panic!("Files thread exit timeout: shared={}, tid={}, work={}, ctid={}, tgkill(0)={}",
                shared, tid, PRIVATE_FILES_OK.load(Ordering::Acquire),
                PRIVATE_FILES_TID.load(Ordering::Acquire), alive);
        }
        user_lib::yield_();
    }
    assert_eq!(PRIVATE_FILES_OK.load(Ordering::Acquire), 1);
    if shared {
        assert_eq!(fd_flags(fd as usize), -9);
    } else {
        assert_eq!(fd_flags(fd as usize), 0);
        assert_eq!(close(fd as usize), 0);
    }
    println!("fd-thread-{}-abi-ok", if shared { "shared" } else { "private" });
}

extern "C" fn surviving_files_thread(fd: usize) -> ! {
    let pid = user_lib::getpid() as usize;
    let deadline = get_monotonic_ms() + 2000;
    loop {
        let status = syscall(131, [pid, pid, 0, 0]); // tgkill(tgid, leader_tid, 0)
        if status == -3 { // ESRCH: group leader has exited
            break;
        }
        assert_eq!(status, 0);
        assert!(get_monotonic_ms() < deadline, "group leader did not exit");
        user_lib::yield_();
    }
    assert_eq!(fd_flags(fd), 0, "leader exit retired a survivor's Files");
    let leader = format!("/proc/self/fd/{}\0", fd);
    let local = format!("/proc/thread-self/fd/{}\0", fd);
    let mut target = [0; 64];
    assert_eq!(read_link(CWD, &leader, &mut target), -2);
    let n = read_link(CWD, &local, &mut target);
    assert_eq!(n, 9);
    assert_eq!(&target[..n as usize], b"/dev/null");
    let dir = open_at(CWD, "/proc/thread-self/fd\0", O_DIRECTORY);
    assert!(dir >= 0 && listing_has_fd(dir as usize, fd));
    println!("fd-leader-exit-abi-ok");
    exit(0);
}

fn test_files_after_leader_exit() {
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        let fd = open_at(CWD, "/dev/null\0", 0);
        assert!(fd >= 0);
        assert!(clone_files_thread(fd as usize, surviving_files_thread, CLONE_THREAD_BASE, 0) > 0);
        exit(0);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
}


fn test_fs_context() {
    const CLONE_FS: usize = 0x200;
    const SIGCHLD: usize = 17;
    let original_umask = syscall(166, [0o022, 0, 0, 0]);
    assert!(original_umask >= 0);
    assert_eq!(syscall(49, [b"/\0".as_ptr() as usize, 0, 0, 0]), 0);

    // CLONE_FS shares cwd and umask with the new process.
    let child = syscall6(220, [CLONE_FS | SIGCHLD, 0, 0, 0, 0, 0]);
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(syscall(49, [b"/tmp\0".as_ptr() as usize, 0, 0, 0]), 0);
        assert_eq!(syscall(166, [0o077, 0, 0, 0]), 0o022);
        exit(0);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    let mut cwd = [0u8; 64];
    let len = read_link(CWD, "/proc/self/cwd\0", &mut cwd);
    assert_eq!(len, 4);
    assert_eq!(&cwd[..4], b"/tmp");
    assert_eq!(syscall(166, [0o077, 0, 0, 0]), 0o077);

    // A plain fork must copy the context rather than share it.
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(syscall(49, [b"/\0".as_ptr() as usize, 0, 0, 0]), 0);
        assert_eq!(syscall(166, [0o027, 0, 0, 0]), 0o077);
        exit(0);
    }
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    let len = read_link(CWD, "/proc/self/cwd\0", &mut cwd);
    assert_eq!(len, 4);
    assert_eq!(&cwd[..4], b"/tmp");
    assert_eq!(syscall(166, [0o077, 0, 0, 0]), 0o077);
    syscall(166, [original_umask as usize, 0, 0, 0]);
    assert_eq!(syscall(49, [b"/\0".as_ptr() as usize, 0, 0, 0]), 0);
    println!("fs-context-abi-ok");
}


fn test_sighand_copy() {
    const SYS_RT_SIGACTION: usize = 134;
    const SIGUSR1: usize = 10;
    const CLONE_CLEAR_SIGHAND: usize = 1 << 32;
    const SIGCHLD: usize = 17;
    let mut original = [0usize; 3];
    let ignored = [1usize, 0, 0];
    let default = [0usize; 3];

    // Install SIG_IGN, then verify plain fork copies the disposition.
    assert_eq!(
        syscall(SYS_RT_SIGACTION, [SIGUSR1, ignored.as_ptr() as usize, original.as_mut_ptr() as usize, 8]),
        0
    );
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        let mut got = [0usize; 3];
        assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, 0, got.as_mut_ptr() as usize, 8]), 0);
        assert_eq!(got[0], 1);
        assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, default.as_ptr() as usize, 0, 8]), 0);
        exit(0);
    }
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    let mut got = [0usize; 3];
    assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, 0, got.as_mut_ptr() as usize, 8]), 0);
    assert_eq!(got[0], 1, "child disposition change leaked to parent");

    // CLONE_CLEAR_SIGHAND resets caught handlers but preserves SIG_IGN.
    let caught = [2usize, 0, 0];
    assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, caught.as_ptr() as usize, 0, 8]), 0);
    let child = syscall6(220, [CLONE_CLEAR_SIGHAND | SIGCHLD, 0, 0, 0, 0, 0]);
    assert!(child >= 0);
    if child == 0 {
        let mut cleared = [0usize; 3];
        assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, 0, cleared.as_mut_ptr() as usize, 8]), 0);
        assert_eq!(cleared[0], 0, "CLONE_CLEAR_SIGHAND kept a caught disposition");
        exit(0);
    }
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, 0, got.as_mut_ptr() as usize, 8]), 0);
    assert_eq!(got[0], 2, "CLONE_CLEAR_SIGHAND changed the parent");
    assert_eq!(syscall(SYS_RT_SIGACTION, [SIGUSR1, original.as_ptr() as usize, 0, 8]), 0);
    println!("sighand-copy-abi-ok");
}


fn test_wait_events() {
    const SYS_WAIT4: usize = 260;
    const SYS_WAITID: usize = 95;
    const WNOHANG: usize = 1;
    const WEXITED: usize = 4;
    const WNOWAIT: usize = 0x0100_0000;

    // waitid(WNOWAIT) snapshots the exit record without consuming it.
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        exit(42);
    }
    let mut siginfo = [0u8; 128];
    let rc = syscall6(SYS_WAITID, [
        1, // P_PID
        child as usize,
        siginfo.as_mut_ptr() as usize,
        WEXITED | WNOWAIT,
        0,
        0,
    ]);
    assert_eq!(rc, 0);
    let pid = i32::from_ne_bytes(siginfo[16..20].try_into().unwrap());
    let code = i32::from_ne_bytes(siginfo[8..12].try_into().unwrap());
    let exit_status = i32::from_ne_bytes(siginfo[24..28].try_into().unwrap());
    assert_eq!(pid, child as i32);
    assert_eq!(code, 1); // CLD_EXITED
    assert_eq!(exit_status, 42);
    let mut status = -1i32;
    let rc = syscall(SYS_WAIT4, [
        child as usize,
        &mut status as *mut i32 as usize,
        0,
        0,
    ]);
    assert_eq!(rc, child);
    assert_eq!(status, 42 << 8);
    println!("waitid-wnowait-ok");

    // waitid(WNOHANG) with a live child must zero the siginfo record.
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        sleep(200);
        exit(7);
    }
    let mut siginfo = [0x55u8; 128];
    let rc = syscall6(SYS_WAITID, [
        1, // P_PID
        child as usize,
        siginfo.as_mut_ptr() as usize,
        WNOHANG | WEXITED,
        0,
        0,
    ]);
    assert_eq!(rc, 0);
    assert!(siginfo.iter().all(|&byte| byte == 0), "waitid WNOHANG did not zero siginfo");
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 7);
    println!("waitid-nohang-ok");
}


fn test_cpu_usage() {
    const SYS_GETPID: usize = 172;
    const SYS_GETRUSAGE: usize = 165;
    const SYS_WAIT4: usize = 260;
    // Charge some kernel time, then read this thread's rusage.
    for _ in 0..1000 {
        assert!(syscall(SYS_GETPID, [0, 0, 0, 0]) > 0);
    }
    let mut usage = [0u8; 144];
    assert_eq!(syscall(SYS_GETRUSAGE, [0, usage.as_mut_ptr() as usize, 0, 0]), 0);
    assert!(usage[..32].iter().any(|&byte| byte != 0), "getrusage reported zero CPU time");

    // A child's exit snapshot carries its CPU time into wait4's rusage.
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        for _ in 0..1000 {
            let _ = syscall(SYS_GETPID, [0, 0, 0, 0]);
        }
        exit(0);
    }
    let mut status = -1i32;
    let mut child_usage = [0u8; 144];
    let rc = syscall(SYS_WAIT4, [
        child as usize,
        &mut status as *mut i32 as usize,
        0,
        child_usage.as_mut_ptr() as usize,
    ]);
    assert_eq!(rc, child);
    assert_eq!(status, 0);
    assert!(child_usage[..32].iter().any(|&byte| byte != 0), "wait4 rusage was zero");
    println!("cpu-usage-abi-ok");
}


#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SchedAttrAbi {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
    util_min: u32,
    util_max: u32,
    latency_nice: i32,
}

fn test_sched_attr_abi() {
    const SCHED_SETATTR: usize = 274;
    const SCHED_GETATTR: usize = 275;
    const SCHED_FLAG_LATENCY_NICE: u64 = 0x80;
    let mut attr = SchedAttrAbi {
        size: 60,
        flags: SCHED_FLAG_LATENCY_NICE,
        latency_nice: -6,
        ..Default::default()
    };
    assert_eq!(
        syscall6(SCHED_SETATTR, [0, &attr as *const _ as usize, 0, 0, 0, 0]),
        0
    );
    let mut got = SchedAttrAbi::default();
    assert_eq!(
        syscall6(SCHED_GETATTR, [0, &mut got as *mut _ as usize, 60, 0, 0, 0]),
        0
    );
    assert_eq!(got.latency_nice, -6);
    assert_eq!(got.policy, 0);
    attr.latency_nice = -21;
    assert_eq!(
        syscall6(SCHED_SETATTR, [0, &attr as *const _ as usize, 0, 0, 0, 0]),
        -22
    );
    attr.latency_nice = 0;
    assert_eq!(
        syscall6(SCHED_SETATTR, [0, &attr as *const _ as usize, 0, 0, 0, 0]),
        0
    );

    let mut runtime_attr = SchedAttrAbi { size: 64, runtime: 1_000_000, ..Default::default() };
    assert_eq!(
        syscall6(SCHED_SETATTR, [0, &runtime_attr as *const _ as usize, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        syscall6(SCHED_GETATTR, [0, &mut got as *mut _ as usize, 64, 0, 0, 0]),
        0
    );
    assert_eq!(got.runtime, 1_000_000);
    assert_eq!(got.latency_nice, 0);

    let mut text = [0u8; 512];
    let fd = open_at(CWD, "/proc/self/sched\0", 0);
    assert!(fd >= 0);
    let n = read(fd as usize, &mut text) as usize;
    assert_eq!(close(fd as usize), 0);
    let sched = core::str::from_utf8(&text[..n]).unwrap();
    assert!(sched.contains("policy=0\n"), "{}", sched);
    assert!(sched.contains("latency_nice=0\n"), "{}", sched);
    assert!(sched.contains("is_rt=0\n"), "{}", sched);
    assert!(sched.contains("slice_raw_ticks="), "{}", sched);
    assert!(sched.contains("weight=1024\n"), "{}", sched);

    runtime_attr.runtime = 0;
    assert_eq!(
        syscall6(SCHED_SETATTR, [0, &runtime_attr as *const _ as usize, 0, 0, 0, 0]),
        0
    );

    let fd = open_at(CWD, "/proc/io_qos\0", 0);
    assert!(fd >= 0);
    let n = read(fd as usize, &mut text) as usize;
    assert_eq!(close(fd as usize), 0);
    let qos = core::str::from_utf8(&text[..n]).unwrap();
    assert!(qos.contains("critical_requests="), "{}", qos);
    assert!(qos.contains("critical_max_request=65536\n"), "{}", qos);

    let fd = open_at(CWD, "/proc/sched_latency\0", 0);
    assert!(fd >= 0);
    let n = read(fd as usize, &mut text) as usize;
    assert_eq!(close(fd as usize), 0);
    let latency = core::str::from_utf8(&text[..n]).unwrap();
    for class in ["critical", "normal", "background"] {
        let mut key = alloc::string::String::from(class);
        key.push_str(" count=");
        assert!(latency.contains(&key), "{}", latency);
    }

    let fd = open_at(CWD, "/proc/fs_latency\0", 0);
    assert!(fd >= 0);
    let n = read(fd as usize, &mut text) as usize;
    assert_eq!(close(fd as usize), 0);
    let fs_latency = core::str::from_utf8(&text[..n]).unwrap();
    for kind in ["block_queue", "page_load", "fsync", "dirty_throttle"] {
        let mut key = alloc::string::String::from(kind);
        key.push_str(" count=");
        assert!(fs_latency.contains(&key), "{}", fs_latency);
    }
    assert!(fs_latency.contains("enabled="), "{}", fs_latency);
    println!("sched-attr-abi-ok");
}

fn test_io_qos() {
    let mut text = [0u8; 512];
    let mut worker_ran = false;
    for _ in 0..100 {
        let fd = open_at(CWD, "/proc/io_qos\0", 0);
        assert!(fd >= 0);
        let n = read(fd as usize, &mut text) as usize;
        assert_eq!(close(fd as usize), 0);
        assert!(n > 0);
        let s = core::str::from_utf8(&text[..n]).unwrap();
        assert!(s.contains("foreground_max_request=65536\n"));
        assert!(s.contains("background_max_request=16384\n"));
        if let Some(rest) = s.split("background_worker_passes=").nth(1) {
            let line = rest.split('\n').next().unwrap();
            if line.parse::<usize>().unwrap_or(0) > 0 {
                worker_ran = true;
                break;
            }
        }
        sleep(10);
    }
    assert!(worker_ran, "background writeback worker never ran");
    println!("io-qos-abi-ok");
}

#[no_mangle]
fn main(_argc: usize, args: &[&str]) -> i32 {
    test_madvise_remove();
    if args.get(1) == Some(&"fd-exec") {
        assert_eq!(fd_flags(73), -9);
        assert_eq!(fd_flags(74), 0);
        println!("fd-exec-abi-ok");
        return 0;
    }
    let dir = open_at(CWD, "/fixture\0", O_DIRECTORY);
    assert!(dir >= 0);
    let dir = dir as usize;
    let mut data = [b'!'; 160];
    assert_eq!(read_link(dir, "short\0", &mut data[..4]), 4);
    assert_eq!(&data[..5], b"data!");
    assert_eq!(read_link(dir, "edge\0", &mut data), 60);
    assert!(read_link(dir, "long\0", &mut data) > 60);
    assert_eq!(read_link(dir, "data/value\0", &mut data), -22);
    assert_eq!(read_link(dir, "missing\0", &mut data), -2);
    assert_eq!(read_link(dir, "short/\0", &mut data), -20);
    assert_eq!(read_link(dir, "short\0", &mut []), -22);
    assert_eq!(open_at(dir, "short\0", O_NOFOLLOW), -40);
    let link_fd = open_at(dir, "short\0", O_PATH | O_NOFOLLOW);
    assert!(link_fd >= 0);
    assert_eq!(read(link_fd as usize, &mut data), -9);
    assert_eq!(
        syscall(25, [link_fd as usize, 3, 0, 0]),
        (O_PATH | O_NOFOLLOW) as isize
    );
    assert_eq!(syscall(46, [link_fd as usize, 0, 0, 0]), -9);
    assert_eq!(read_link(link_fd as usize, "\0", &mut data), 10);
    assert_eq!(close(link_fd as usize), 0);
    expect_contents(dir, "short\0", b"payload");
    expect_contents(dir, "long\0", b"payload");
    expect_contents(dir, "dir-link/../short\0", b"payload");
    expect_contents(dir, "dir-link/value\0", b"payload");
    expect_contents(dir, "unicode\0", b"UTF-8");
    expect_contents(dir, "data/多字节\0", b"UTF-8");

    let lower = open_at(dir, "edge\0", O_PATH | O_NOFOLLOW);
    assert!(lower >= 0);
    let lower = lower as usize;
    assert_eq!(
        syscall(
            38,
            [
                dir,
                b"edge\0".as_ptr() as usize,
                dir,
                b"moved-edge\0".as_ptr() as usize
            ]
        ),
        0
    );
    let moved = open_at(dir, "moved-edge\0", O_PATH | O_NOFOLLOW);
    assert!(moved >= 0);
    let mut before = [0; 128];
    let mut after = [0; 128];
    assert_eq!(syscall(80, [lower, before.as_mut_ptr() as usize, 0, 0]), 0);
    assert_eq!(
        syscall(80, [moved as usize, after.as_mut_ptr() as usize, 0, 0]),
        0
    );
    assert_eq!(&before[..16], &after[..16]);
    assert_eq!(unlink(dir, "moved-edge\0"), 0);
    assert_eq!(syscall(80, [lower, after.as_mut_ptr() as usize, 0, 0]), 0);
    assert_eq!(&after[20..24], &[0; 4]);
    assert_eq!(read_link(lower, "\0", &mut data), 60);
    assert_eq!(close(lower), 0);
    assert_eq!(close(moved as usize), 0);

    let mut stat = [0; 128];
    for (flags, kind) in [(0, 0o100000), (0x100, 0o120000)] {
        assert_eq!(
            syscall(
                79,
                [
                    dir,
                    b"short\0".as_ptr() as usize,
                    stat.as_mut_ptr() as usize,
                    flags
                ]
            ),
            0
        );
        assert_eq!(
            u32::from_ne_bytes(stat[16..20].try_into().unwrap()) & 0o170000,
            kind
        );
    }
    assert_eq!(link_at("new-target\0", dir, "new-link\0"), 0);
    assert_eq!(link_at("missing\0", dir, "new-link\0"), -17);
    assert_eq!(open_at(dir, "new-link\0", O_CREAT | O_EXCL | O_RDWR), -17);
    let new_fd = open_at(dir, "new-link\0", O_CREAT | O_RDWR);
    assert!(new_fd >= 0);
    assert_eq!(write(new_fd as usize, b"new"), 3);
    assert_eq!(close(new_fd as usize), 0);
    assert_eq!(
        syscall(
            38,
            [
                dir,
                b"new-link\0".as_ptr() as usize,
                dir,
                b"moved-link\0".as_ptr() as usize
            ]
        ),
        0
    );
    assert_eq!(unlink(dir, "moved-link\0"), 0);
    expect_contents(dir, "new-target\0", b"new");
    assert_eq!(link_at("loop-b\0", dir, "loop-a\0"), 0);
    assert_eq!(link_at("loop-a\0", dir, "loop-b\0"), 0);
    assert_eq!(open_at(dir, "loop-a\0", 0), -40);
    assert_eq!(read_link(dir, "loop-a\0", &mut data), 6);

    assert_eq!(syscall(49, [b"/fixture\0".as_ptr() as usize, 0, 0, 0]), 0);
    let cwd_len = read_link(CWD, "/proc/self/cwd\0", &mut data);
    assert_eq!(cwd_len, 8);
    assert_eq!(&data[..8], b"/fixture");
    let exe_len = read_link(CWD, "/proc/self/exe\0", &mut data);
    assert_eq!(exe_len, 13);
    assert_eq!(&data[..13], b"/vfs_abi_test");
    let status = open_at(CWD, "/proc/self/status\0", 0);
    assert!(status >= 0);
    let size = read(status as usize, &mut data) as usize;
    assert!(data[..size].windows(5).any(|bytes| bytes == b"Pid:\t"));
    assert_eq!(close(status as usize), 0);
    assert_eq!(open_at(CWD, "/proc/2147483647/status\0", 0), -2);
    assert_eq!(close(dir), 0);
    assert_eq!(syscall(49, [b"/\0".as_ptr() as usize, 0, 0, 0]), 0);

    for name in ["/tmp\0", "/var/tmp\0", "/dev/shm\0"] {
        let fd = open_at(CWD, name, O_DIRECTORY);
        assert!(fd >= 0, "open {} returned {}", name, fd);
        let file = open_at(fd as usize, "scratch\0", O_CREAT | O_EXCL | O_RDWR);
        assert!(file >= 0);
        assert_eq!(close(file as usize), 0);
        assert_eq!(unlink(fd as usize, "scratch\0"), 0);
        assert_eq!(close(fd as usize), 0);
    }

    test_mounts_and_tmpfs();
    test_devices_and_lib_links();
    test_shared_futex();
    test_capability_drop();
    test_vectored_io();
    test_splice_backpressure();
    test_timerfd_poll();
    test_signalfd_poll();
    test_shm_replacement();
    test_flock_release();
    test_fd_table();
    test_concurrent_open();
    test_fd_reservation();
    test_files_unshare();
    test_clone_files();
    test_record_lock_handoff();
    test_files_after_leader_exit();
    test_clone_thread_files(false);
    test_clone_thread_files(true);
    test_fs_context();
    test_sighand_copy();
    test_wait_events();
    test_cpu_usage();
    test_io_qos();
    test_sched_attr_abi();

    println!("vfs-abi-test-ok");
    0
}
