#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;
extern crate alloc;

use alloc::format;
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};
use user_lib::{close, exit, fork, open, read, waitpid, write, yield_, OpenFlags};

const PAGE: usize = 4096;
const READ: usize = 1;
const WRITE: usize = 2;
const SHARED: usize = 1;
const PRIVATE: usize = 2;
const ANONYMOUS: usize = 0x20;
const FIXED: usize = 0x10;
const LOCKED: usize = 0x2000;
const POPULATE: usize = 0x8000;
const NONBLOCK: usize = 0x10000;
const FIXED_NOREPLACE: usize = 0x100000;
const MADV_DONTNEED: usize = 4;
const MADV_REMOVE: usize = 9;
const MADV_POPULATE_READ: usize = 22;
const MADV_POPULATE_WRITE: usize = 23;

fn syscall(id: usize, args: [usize; 6]) -> isize {
    unsafe { user_lib::syscall6(id, args) }
}

fn mmap(addr: usize, len: usize, prot: usize, flags: usize, fd: isize, offset: usize) -> isize {
    syscall(222, [addr, len, prot, flags, fd as usize, offset])
}

fn mprotect(addr: usize, len: usize, prot: usize) -> isize {
    syscall(226, [addr, len, prot, 0, 0, 0])
}

fn munmap(addr: usize, len: usize) -> isize {
    syscall(215, [addr, len, 0, 0, 0, 0])
}

fn madvise(addr: usize, len: usize, advice: usize) -> isize {
    syscall(233, [addr, len, advice, 0, 0, 0])
}

fn check_madvise_ranges() {
    let a = 0x3000_0000;
    let b = a + PAGE;
    let c = b + PAGE;
    let flags = PRIVATE | ANONYMOUS | FIXED_NOREPLACE;
    assert_eq!(mmap(a, 3 * PAGE, READ | WRITE, flags, -1, 0), a as isize);
    store(a, b'A');
    store(b, b'B');
    store(c, b'C');
    assert_eq!(mprotect(c, PAGE, READ), 0);
    // The locked VMA at the exclusive upper bound must not reject the request.
    assert_eq!(syscall(228, [c, PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(b, 0, MADV_DONTNEED), 0);
    assert_eq!(load(b), b'B');
    assert_eq!(madvise(b, PAGE, MADV_DONTNEED), 0);
    assert_eq!((load(a), load(b), load(c)), (b'A', 0, b'C'));

    store(b, b'B');
    assert_eq!(madvise(b, 2 * PAGE, MADV_DONTNEED), -22);
    assert_eq!(load(b), b'B');
    assert_eq!(syscall(229, [c, PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(b, 2 * PAGE, MADV_DONTNEED), 0);
    assert_eq!((load(a), load(b), load(c)), (b'A', 0, 0));
    assert_eq!(syscall(228, [a, 2 * PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(b, PAGE, MADV_DONTNEED), -22);
    assert_eq!(munmap(b, PAGE), 0);
    assert_eq!(mprotect(c, PAGE, READ | WRITE), 0);
    store(c, b'C');
    assert_eq!(madvise(b, 2 * PAGE, MADV_DONTNEED), -12);
    assert_eq!((load(a), load(c)), (b'A', 0));
    assert_eq!(munmap(a, 3 * PAGE), 0);
}

fn check_madvise_remove() {
    let fd = open("/tmp/mmap-remove\0", OpenFlags::CREATE | OpenFlags::RDWR);
    assert!(fd >= 0);
    for value in *b"XABC" {
        assert_eq!(write(fd as usize, &[value; PAGE]), PAGE as isize);
    }
    let a = 0x3000_0000;
    let b = a + PAGE;
    let c = b + PAGE;
    let flags = SHARED | FIXED_NOREPLACE;
    assert_eq!(mmap(a, 3 * PAGE, READ | WRITE, flags, fd, PAGE), a as isize);
    assert_eq!(madvise(b, PAGE, MADV_REMOVE), 0);
    assert_eq!((load(a), load(b), load(c)), (b'A', 0, b'C'));
    assert_eq!(syscall(62, [fd as usize, 0, 0, 0, 0, 0]), 0);
    let mut page = [0; PAGE];
    for value in [b'X', b'A', 0, b'C'] {
        assert_eq!(read(fd as usize, &mut page), PAGE as isize);
        assert!(page.iter().all(|&byte| byte == value));
    }

    // A leading hole reports ENOMEM after processing the mapped suffix.
    assert_eq!(munmap(b, PAGE), 0);
    assert_eq!(mprotect(a, PAGE, READ), 0);
    assert_eq!(madvise(b, 2 * PAGE, MADV_REMOVE), -12);
    assert_eq!((load(a), load(c)), (b'A', 0));
    // The first invalid mapping wins over both the hole and the locked page.
    assert_eq!(syscall(228, [c, PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(a, 3 * PAGE, MADV_REMOVE), -13);
    assert_eq!(madvise(b, 2 * PAGE, MADV_REMOVE), -22);
    assert_eq!(munmap(a, 3 * PAGE), 0);
    assert_eq!(close(fd as usize), 0);
}

fn check_mlock_populates_adjacent_page() {
    let addr = 0x3000_0000;
    let flags = PRIVATE | ANONYMOUS | FIXED_NOREPLACE;
    assert_eq!(mmap(addr, 2 * PAGE, READ | WRITE, flags, -1, 0), addr as isize);
    store(addr, b'A');

    let mut resident = [0u8; 2];
    let mincore = [addr, 2 * PAGE, resident.as_mut_ptr() as usize, 0, 0, 0];
    assert_eq!(syscall(232, mincore), 0);
    assert_eq!(resident, [1, 0]);
    assert_eq!(syscall(228, [addr, 2 * PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(syscall(232, mincore), 0);
    assert_eq!(resident, [1, 1], "mlock must populate the untouched leaf slot");
    assert_eq!(munmap(addr, 2 * PAGE), 0);
}

const SELF_STATUS: &str = "/proc/self/status\0";

fn locked_kb(path: &str) -> Option<usize> {
    let fd = open(path, OpenFlags::RDONLY);
    assert!(fd >= 0);
    let mut buf = [0; 1024];
    let n = read(fd as usize, &mut buf);
    assert!(n > 0);
    assert_eq!(close(fd as usize), 0);
    core::str::from_utf8(&buf[..n as usize]).unwrap().lines()
        .find_map(|line| line.strip_prefix("VmLck:"))
        .map(|value| value.trim().strip_suffix(" kB").unwrap().trim().parse().unwrap())
}

fn thread_locked_status(expected: usize) -> ! {
    let tid = syscall(178, [0; 6]);
    let path = format!("/proc/{}/task/{}/status\0", user_lib::getpid(), tid);
    assert_eq!(locked_kb(&path), Some(expected));
    assert_eq!(locked_kb("/proc/thread-self/status\0"), Some(expected));
    exit(17)
}

fn check_locked_status() {
    let addr = 0x3000_0000;
    // Record both failures even on kernels without VmLck.
    let initial = locked_kb(SELF_STATUS);
    println!("vmlck initial-kB={:?}", initial);
    map_anon(addr, PAGE);
    assert_eq!(syscall(228, [addr, PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(addr, PAGE, MADV_DONTNEED), -22);
    let unlock = syscall(231, [0; 6]);
    let discard = madvise(addr, PAGE, MADV_DONTNEED);
    println!("vmlck munlockall={} dontneed={}", unlock, discard);
    assert_eq!((unlock, discard), (0, 0));
    assert_eq!(munmap(addr, PAGE), 0);
    let base = initial.expect("missing VmLck");

    let check = |stage: &str, pages: usize, kb: usize, present: usize| {
        let delta = locked_kb(SELF_STATUS).unwrap() - base;
        let mut vec = [0u8; 4];
        assert_eq!(syscall(232, [addr, pages * PAGE, vec.as_mut_ptr() as usize, 0, 0, 0]), 0);
        let count = vec[..pages].iter().filter(|&&v| v & 1 != 0).count();
        println!("vmlck {} delta-kB={} resident={}", stage, delta, count);
        assert_eq!(delta, kb);
        assert_eq!(count, present);
    };
    let len = 4 * PAGE;
    map_anon(addr, len);
    store(addr, b'A');
    assert_eq!(syscall(284, [addr, len, 1, 0, 0, 0]), 0);
    check("onfault", 4, 16, 1);
    assert_eq!(madvise(addr + PAGE, PAGE, MADV_DONTNEED), -22);
    assert_eq!(syscall(228, [addr, len, 0, 0, 0, 0]), 0);
    check("repeat", 4, 16, 4);
    let tid = user_lib::thread_create(thread_locked_status as *const () as usize, base + 16);
    assert!(tid > 0);
    assert_eq!(user_lib::waittid(tid as usize), 17);
    assert_eq!(syscall(229, [addr + PAGE, 2 * PAGE, 0, 0, 0, 0]), 0);
    check("middle", 4, 8, 4);
    let parent = format!("/proc/{}/status\0", user_lib::getpid());
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(locked_kb(&parent), Some(base + 8));
        assert_eq!(madvise(addr, len, MADV_DONTNEED), 0);
        store(addr, b'C');
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(pid as usize, &mut code), pid);
    assert_eq!(code, 17);
    check("parent", 4, 8, 4);
    assert_eq!(madvise(addr, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(addr + 3 * PAGE, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(addr + PAGE, 2 * PAGE, MADV_DONTNEED), 0);
    assert_eq!(madvise(addr, PAGE, 10), 0); // MADV_DONTFORK
    assert_eq!(mprotect(addr + 3 * PAGE, PAGE, READ), 0);
    assert_eq!(syscall(231, [0; 6]), 0);
    check("unlockall", 4, 0, 2);
    assert_eq!(load(addr), b'A');
    expect_signal(addr, false, 11);
    assert_eq!(load(addr + 3 * PAGE), 0);
    expect_signal(addr + 3 * PAGE, true, 11);
    assert_eq!(madvise(addr, len, MADV_DONTNEED), 0);
    check("discard", 4, 0, 0);
    assert_eq!(load(addr), 0);
    store(addr, b'B');
    assert_eq!(load(addr), b'B');
    assert_eq!(munmap(addr, len), 0);

    let flags = SHARED | ANONYMOUS | FIXED_NOREPLACE;
    assert_eq!(mmap(addr, len, READ | WRITE, flags, -1, 0), addr as isize);
    store(addr, b'S');
    assert_eq!(syscall(284, [addr, 2 * PAGE + 1, 1, 0, 0, 0]), 0);
    check("shared+1", 4, 12, 1);
    assert_eq!(madvise(addr + 2 * PAGE, PAGE, MADV_DONTNEED), -22);
    assert_eq!(syscall(231, [0; 6]), 0);
    check("shared-unlock", 4, 0, 1);
    assert_eq!(load(addr), b'S');
    assert_eq!(syscall(284, [addr, 2 * PAGE - 1, 0, 0, 0, 0]), 0);
    check("shared-1", 4, 8, 2);
    assert_eq!(madvise(addr + 2 * PAGE, PAGE, MADV_DONTNEED), 0);
    assert_eq!(munmap(addr + PAGE, 3 * PAGE), 0);
    check("unmap-tail", 1, 4, 1);
    assert_eq!(munmap(addr, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(base));
    println!("mmap-vma-vmlck-ok");
}

fn memlock_limit(bytes: usize) {
    let mut limits = [0usize; 2];
    let ptr = limits.as_mut_ptr() as usize;
    assert_eq!(syscall(261, [0, 8, 0, ptr, 0, 0]), 0);
    limits[0] = bytes;
    assert_eq!(syscall(261, [0, 8, ptr, 0, 0, 0]), 0);
    limits[0] = usize::MAX;
    assert_eq!(syscall(261, [0, 8, 0, ptr, 0, 0]), 0);
    assert_eq!(limits[0], bytes);
}

fn mlock(addr: usize, len: usize) -> isize {
    syscall(228, [addr, len, 0, 0, 0, 0])
}

fn munlock(addr: usize, len: usize) -> isize {
    syscall(229, [addr, len, 0, 0, 0, 0])
}

fn resident(addr: usize) -> u8 {
    let mut bit = 0u8;
    assert_eq!(syscall(232, [addr, PAGE, &mut bit as *mut u8 as usize, 0, 0, 0]), 0);
    bit & 1
}

const IPC_LOCK: u32 = 1 << 14;

fn capabilities() -> [u32; 6] {
    let mut header = [0x2008_0522u32, 0];
    let mut caps = [0u32; 6];
    assert_eq!(syscall(90, [header.as_mut_ptr() as usize, caps.as_mut_ptr() as usize, 0, 0, 0, 0]), 0);
    caps
}

fn set_effective_lock_cap(enabled: bool) {
    let header = [0x2008_0522u32, 0];
    let mut caps = capabilities();
    if enabled {
        caps[0] |= IPC_LOCK;
    } else {
        caps[0] &= !IPC_LOCK;
    }
    assert_eq!(syscall(91, [header.as_ptr() as usize, caps.as_ptr() as usize, 0, 0, 0, 0]), 0);
    assert_eq!(capabilities()[0] & IPC_LOCK != 0, enabled);
}

fn check_memlock_caps(a: usize) {
    memlock_limit(0);
    assert_eq!(syscall(175, [0; 6]), 0);
    assert_ne!(capabilities()[0] & IPC_LOCK, 0);
    let none = mmap(0, PAGE, 0, PRIVATE | ANONYMOUS | LOCKED, -1, 0);
    assert!(none > 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(resident(none as usize), 0);
    assert_eq!(munmap(none as usize, PAGE), 0);
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(munlock(a, PAGE), 0);
    set_effective_lock_cap(false);
    let root_without_cap = mlock(a, PAGE);
    assert_eq!(munlock(a, PAGE), 0);
    // Keep the permitted set while changing only the effective UID.
    assert_eq!(syscall(147, [0, 1000, 0, 0, 0, 0]), 0);
    assert_eq!(syscall(175, [0; 6]), 1000);
    assert_eq!(capabilities()[0] & IPC_LOCK, 0);
    let denied = mlock(a, PAGE);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    set_effective_lock_cap(true);
    let allowed = mlock(a, PAGE);
    println!("memlock zero root-no-cap={} uid1000-no-cap={} uid1000-cap={}", root_without_cap, denied, allowed);
    assert_eq!((root_without_cap, denied, allowed), (-1, -1, 0));
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 3, a + 4 * PAGE, 0]), (a + 4 * PAGE) as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
}

fn check_memlock_ranges(a: usize) {
    let b = a + PAGE;
    let c = b + PAGE;
    store(a, b'A');
    store(b, b'B');
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(b, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    let third = mlock(c, PAGE);
    println!("memlock A,A,B,C={} kB={:?}", third, locked_kb(SELF_STATUS));
    assert_eq!(third, -12);
    assert_eq!(resident(c), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!((load(a), load(b)), (b'A', b'B'));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(b, PAGE, MADV_DONTNEED), -22);
    assert_eq!(munlock(a, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(c, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(munlock(c + 1, 1), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(b - 1, 2), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(mlock(a + 1, 2 * PAGE), -12);
    assert_eq!(syscall(284, [b, PAGE + 1, 1, 0, 0, 0]), -12);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(madvise(c, PAGE, MADV_DONTNEED), 0);
    assert_eq!(munmap(b, PAGE), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(a, 2 * PAGE), -12);
    assert_eq!(mlock(a, 3 * PAGE), -12);
    assert_eq!(munlock(a, 3 * PAGE), -12);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(load(a), b'A');
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    memlock_limit(2 * PAGE - 1);
    assert_eq!(mlock(c, 1), -12);
    memlock_limit(2 * PAGE);
    assert_eq!(syscall(284, [c, PAGE, 1, 0, 0, 0]), 0);
    assert_eq!(resident(c), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(mlock(c, PAGE), 0);
    assert_eq!(resident(c), 1);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
}

fn lock_thread_stack(arg: usize) -> ! {
    assert_eq!(mlock(&arg as *const usize as usize, 1), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    exit(17)
}

fn check_memlock_stack(a: usize) {
    let local = &a as *const usize as usize;
    let page = local & !(PAGE - 1);
    assert_eq!(mlock(page - 1, 2), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(mlock(local, 1), 0);
    assert_eq!(mlock(a, PAGE), -12);
    assert_eq!(munlock(page - 1, 1), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(a, PAGE), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(mlock(a, 2 * PAGE), 0);
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(child as usize, &mut code), child);
    assert_eq!(code, 17);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(madvise(page, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 1, 0, 0]), -11);
    assert_eq!(syscall(231, [0; 6]), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    assert_eq!(mlock(a, PAGE), 0);
    let tid = user_lib::thread_create(lock_thread_stack as *const () as usize, 0);
    assert!(tid > 0);
    assert_eq!(user_lib::waittid(tid as usize), 17);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mlock(a + PAGE, PAGE), 0);
}

fn check_memlock_remap(a: usize) {
    let dest = a + 4 * PAGE;
    map_anon(dest, 3 * PAGE);
    store(a, b'A');
    store(dest, b'X');
    store(dest + PAGE, b'Y');
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(mlock(dest, PAGE), 0);
    let rc = syscall(216, [a, PAGE, 3 * PAGE, 3, dest, 0]);
    println!("memlock fixed-grow={} kB={:?}", rc, locked_kb(SELF_STATUS));
    assert_eq!(rc, -11);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!((load(a), load(dest), load(dest + PAGE)), (b'A', b'X', b'Y'));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(dest, PAGE, MADV_DONTNEED), -22);
    // Replacing one locked page pays for one page of growth.
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 3, dest, 0]), dest as isize);
    assert_eq!((load(dest), load(dest + PAGE)), (b'A', 0));
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(madvise(dest + PAGE, PAGE, MADV_DONTNEED), -22);
    assert_eq!(syscall(216, [dest, 2 * PAGE, PAGE, 0, 0, 0]), dest as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(syscall(216, [dest, PAGE, 2 * PAGE, 0, 0, 0]), dest as isize);
    store(dest + PAGE, b'B');
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(munmap(dest + 2 * PAGE, PAGE), 0);
    assert_eq!(syscall(216, [dest, 2 * PAGE, 3 * PAGE, 0, 0, 0]), -11);
    assert_eq!((load(dest), load(dest + PAGE)), (b'A', b'B'));
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(syscall(216, [dest, 2 * PAGE, 2 * PAGE, 3, a, 0]), a as isize);
    assert_eq!((load(a), load(a + PAGE)), (b'A', b'B'));
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
}

fn check_memlock_alias(a: usize) {
    let src = mmap(0, PAGE, READ | WRITE, SHARED | ANONYMOUS, -1, 0);
    assert!(src > 0);
    let src = src as usize;
    store(src, b'S');
    store(a, b'A');
    assert_eq!(mlock(src, PAGE), 0);
    assert_eq!(syscall(216, [src, 0, 2 * PAGE, 3, a, 0]), -11);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!((load(src), load(a)), (b'S', b'A'));
    assert_eq!(syscall(216, [src, 0, PAGE, 3, a, 0]), a as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    store(a, b'X');
    assert_eq!(load(src), b'X');
    assert_eq!(mlock(a + PAGE, PAGE), -12);
}

fn check_memlock_prefault(a: usize) {
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    let tail = mmap(0, 2 * PAGE, READ, PRIVATE, fd, 4 * PAGE);
    assert!(tail > 0);
    let tail = tail as usize;
    assert_eq!(close(fd as usize), 0);
    store(a, b'A');
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(resident(tail), 0);
    assert_eq!(mlock(tail, 2 * PAGE), -12);
    let before = resident(tail);
    memlock_limit(3 * PAGE);
    assert_eq!(mlock(tail, 2 * PAGE), -12); // Second page is past EOF.
    println!("memlock file quota/EOF resident={}/{}", before, resident(tail));
    assert_eq!((before, resident(tail), resident(tail + PAGE)), (0, 1, 0));
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!((load(a), load(tail)), (b'A', b'E'));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(tail, PAGE, MADV_DONTNEED), 0);
}

fn check_memlock_oom(a: usize) {
    // Exceed physical RAM with a valid budget, including on fixed-RAM LA64.
    let pressure = 0x4000_0000;
    let size = 1024 * 1024 * 1024;
    memlock_limit(size + PAGE);
    map_anon(pressure, size);
    store(a, b'A');
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(resident(pressure), 0);
    let result = mlock(pressure, size);
    // Release the bulk before reading procfs or printing diagnostics.
    assert_eq!(munmap(pressure + PAGE, size - PAGE), 0);
    println!("memlock OOM={} first-resident={} kB={:?}", result, resident(pressure), locked_kb(SELF_STATUS));
    assert_eq!(result, -12);
    assert_eq!(resident(pressure), 1);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(load(a), b'A');
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(pressure, PAGE, MADV_DONTNEED), 0);
}

static LOCK_READY: AtomicUsize = AtomicUsize::new(0);

fn race_mlock(addr: usize) -> ! {
    LOCK_READY.fetch_add(1, Ordering::AcqRel);
    while LOCK_READY.load(Ordering::Acquire) != 2 {
        yield_();
    }
    exit(-mlock(addr, PAGE) as i32)
}

fn check_memlock_race(a: usize) {
    assert_eq!(mlock(a, PAGE), 0);
    let entry = race_mlock as *const () as usize;
    let left = user_lib::thread_create(entry, a + PAGE);
    let right = user_lib::thread_create(entry, a + 2 * PAGE);
    assert!(left > 0 && right > 0);
    let results = (user_lib::waittid(left as usize), user_lib::waittid(right as usize));
    println!("memlock race errno={:?} kB={:?}", results, locked_kb(SELF_STATUS));
    assert!(matches!(results, (0, 12) | (12, 0)));
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    for (addr, errno) in [(a + PAGE, results.0), (a + 2 * PAGE, results.1)] {
        assert_eq!(madvise(addr, PAGE, MADV_DONTNEED), if errno == 0 { -22 } else { 0 });
    }
}

fn check_map_locked(a: usize) {
    let flags = PRIVATE | ANONYMOUS | LOCKED;
    let size = 1024 * 1024;
    memlock_limit(size);
    let base = mmap(0, size, READ | WRITE, flags, -1, 0);
    assert!(base > 0);
    let base = base as usize;
    let kb = locked_kb(SELF_STATUS);
    let ends = (resident(base), resident(base + size - PAGE));
    println!("map-locked 1MiB kB={:?} resident={:?}", kb, ends);
    assert_eq!((kb, ends), (Some(1024), (1, 1)));
    assert_eq!(madvise(base, PAGE, MADV_DONTNEED), -22);
    let ordinary = mmap(0, PAGE, READ, PRIVATE | ANONYMOUS, -1, 0);
    assert!(ordinary > 0);
    assert_eq!(resident(ordinary as usize), 0);
    assert_eq!(munmap(ordinary as usize, PAGE), 0);
    assert_eq!(munmap(base, size), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));

    memlock_limit(0);
    assert_eq!(mmap(0, PAGE, READ, flags, -1, 0), -1);
    memlock_limit(2 * PAGE);
    assert_eq!(mmap(a, PAGE + 1, READ | WRITE, flags | FIXED, -1, 0), a as isize);
    store(a, b'X');
    assert_eq!(mmap(a, 3 * PAGE, READ, flags | FIXED, -1, 0), -11);
    assert_eq!(load(a), b'X');
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(a + 2 * PAGE, PAGE, MADV_DONTNEED), 0);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    // The second page lies beyond EOF. A failed prefault must not undo the mapping.
    assert_eq!(mmap(a, 2 * PAGE, READ, SHARED | FIXED | LOCKED, fd, 4 * PAGE), a as isize);
    assert_eq!(close(fd as usize), 0);
    assert_eq!((resident(a), resident(a + PAGE)), (1, 0));
    assert_eq!(load(a), b'E');
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(munlock(a, 2 * PAGE), 0);
    assert_eq!(mlockall(6), 0);
    assert_eq!(mmap(a, PAGE, READ, flags | FIXED, -1, 0), a as isize);
    assert_eq!(resident(a), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    println!("mmap-vma-map-locked-ok");
}

fn check_populate_flags() {
    memlock_limit(2 * PAGE);
    set_effective_lock_cap(false);
    let len = PAGE + 1;
    // Linux mincore before first access, in order: neither, P, N, P|N.
    for (future, lock, expected) in [
        (0, 0, [0, 1, 0, 0]),
        (0, LOCKED, [1; 4]),
        (2, 0, [1; 4]),
        (2, LOCKED, [1; 4]),
        (6, 0, [0; 4]),
        (6, LOCKED, [0; 4]),
    ] {
        if future != 0 {
            assert_eq!(mlockall(future), 0);
        }
        let locked = future != 0 || lock != 0;
        for (i, extra) in [0, POPULATE, NONBLOCK, POPULATE | NONBLOCK].iter().enumerate() {
            let flags = PRIVATE | ANONYMOUS | lock | extra;
            let rc = mmap(0, len, READ | WRITE, flags, -1, 0);
            assert!(rc > 0);
            let a = rc as usize;
            let bits = (resident(a), resident(a + PAGE));
            let kb = locked_kb(SELF_STATUS);
            println!("populate future={} flags={:#x} rc={:#x} bits={:?} kB={:?}", future, flags, rc, bits, kb);
            assert_eq!(bits, (expected[i], expected[i]));
            assert_eq!(kb, Some(if locked { 8 } else { 0 }));
            assert_eq!((load(a), load(a + PAGE)), (0, 0));
            store(a, b'X');
            assert_eq!(load(a), b'X');
            if locked {
                assert_eq!(mmap(0, PAGE, READ, flags, -1, 0), -11);
                assert_eq!(madvise(a, len, MADV_DONTNEED), -22);
                assert_eq!(locked_kb(SELF_STATUS), Some(8));
            } else {
                assert_eq!(madvise(a, len, MADV_DONTNEED), 0);
                assert_eq!((resident(a), resident(a + PAGE)), (0, 0));
                assert_eq!(load(a), 0);
            }
            assert_eq!(munmap(a, len), 0);
            assert_eq!(locked_kb(SELF_STATUS), Some(0));
        }
    }
    assert_eq!(syscall(231, [0; 6]), 0);
}

fn check_populate_backings() {
    let a = 0x3000_0000;
    let flags = POPULATE | FIXED_NOREPLACE;
    let len = 2 * PAGE;
    assert_eq!(mmap(a, len, READ | WRITE, SHARED | ANONYMOUS | flags, -1, 0), a as isize);
    assert_eq!((resident(a), resident(a + PAGE)), (1, 1));
    assert_eq!((load(a), load(a + PAGE)), (0, 0));
    store(a, b'S');
    assert_eq!(madvise(a, len, MADV_DONTNEED), 0);
    assert_eq!(load(a), b'S');
    assert_eq!(munmap(a, len), 0);

    assert_eq!(mmap(a, PAGE, 0, PRIVATE | ANONYMOUS | flags, -1, 0), a as isize);
    assert_eq!(resident(a), 0);
    expect_signal(a, false, 11);
    assert_eq!(mprotect(a, PAGE, READ), 0);
    assert_eq!(load(a), 0);
    assert_eq!(munmap(a, PAGE), 0);

    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    assert_eq!(mmap(a, len, READ, PRIVATE | flags, -1, 0), -9);
    assert_eq!(mmap(a, len, READ, PRIVATE | flags, fd, 1), -22);
    assert_eq!(mmap(a, len, READ | WRITE, SHARED | flags, fd, 0), -13);
    assert_eq!(mmap(a, len, READ | WRITE, PRIVATE | flags, fd, PAGE), a as isize);
    assert_eq!(mmap(a, len, READ, PRIVATE | flags, fd, 0), -17);
    assert_eq!((resident(a), resident(a + PAGE)), (1, 1));
    assert_eq!((load(a), load(a + PAGE)), (b'B', b'C'));
    store(a, b'X');
    let mirror = mmap(0, PAGE, READ, SHARED, fd, PAGE);
    assert!(mirror > 0);
    assert_eq!((load(a), load(mirror as usize)), (b'X', b'B'));
    assert_eq!(munmap(mirror as usize, PAGE), 0);
    assert_eq!(munmap(a, len), 0);

    // Eager FUTURE must still fail before publishing a mapping that crosses EOF.
    assert_eq!(mlockall(2), 0);
    assert_eq!(mmap(a, len, READ, SHARED | flags, fd, 4 * PAGE), -12);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    assert_eq!(syscall(231, [0; 6]), 0);
    assert_eq!(mmap(a, len, READ, SHARED | flags, fd, 4 * PAGE), a as isize);
    assert_eq!(close(fd as usize), 0);
    assert_eq!((resident(a), resident(a + PAGE)), (1, 0));
    assert_eq!((load(a + 10), load(a + 11)), (b'E', 0));
    expect_signal(a + PAGE, false, 7);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    assert_eq!(munmap(a, len), 0);
    println!("populate shared/none/file/EOF ok");
}

fn check_populate() {
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        check_populate_flags();
        check_populate_backings();
        // Exceed RAM, then release the middle before touching either end.
        let size = 1 << 30;
        let a = 0x4000_0000;
        let flags = PRIVATE | ANONYMOUS | POPULATE | FIXED_NOREPLACE;
        assert_eq!(mmap(a, size, READ | WRITE, flags, -1, 0), a as isize);
        let last = a + size - PAGE;
        assert_eq!(munmap(a + PAGE, size - 2 * PAGE), 0);
        assert_eq!((resident(a), resident(last)), (1, 0));
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!((load(a), load(last)), (0, 0));
        store(last, b'Z');
        assert_eq!(load(last), b'Z');
        println!("populate OOM rc={:#x} ends=10 kB=0", a);
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(pid as usize, &mut code), pid);
    assert_eq!(code, 17);
    println!("mmap-vma-populate-ok");
}

fn check_madv_cow(a: usize, advice: usize, file: bool) {
    const N: usize = 128;
    let fd = if file {
        let fd = open("/tmp/madv-cow\0", OpenFlags::CREATE | OpenFlags::RDWR);
        assert!(fd >= 0);
        for i in 0..N {
            assert_eq!(write(fd as usize, &[i as u8 + 1; PAGE]), PAGE as isize);
        }
        assert_eq!(mmap(a, N * PAGE, READ | WRITE, PRIVATE | FIXED_NOREPLACE, fd, 0), a as isize);
        for i in 0..N {
            assert_eq!(load(a + i * PAGE), i as u8 + 1);
        }
        fd
    } else {
        map_anon(a, N * PAGE);
        for i in 0..N {
            store(a + i * PAGE, i as u8 + 1);
        }
        -1
    };
    assert_eq!(resident(a), 1);
    assert_eq!(resident(a + (N - 1) * PAGE), 1);
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        // The parent waits without touching or dropping its references.
        let before = free_frames();
        assert_eq!(madvise(a, N * PAGE, advice), 0);
        let ready = free_frames();
        for i in 0..N {
            assert_eq!(load(a + i * PAGE), i as u8 + 1);
            store(a + i * PAGE, b'Z');
        }
        let written = free_frames();
        println!("madv-cow {} file={} frames={}/{}/{}", advice, file, before, ready, written);
        let copies = if advice == MADV_POPULATE_WRITE { N as isize } else { 0 };
        assert!((before - ready - copies).abs() <= 8);
        assert!((ready - written - (N as isize - copies)).abs() <= 8);
        for i in 0..N {
            assert_eq!(load(a + i * PAGE), b'Z');
        }
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(pid as usize, &mut code), pid);
    assert_eq!(code, 17);
    for i in 0..N {
        assert_eq!(load(a + i * PAGE), i as u8 + 1);
    }
    if file {
        assert_eq!(syscall(62, [fd as usize, 0, 0, 0, 0, 0]), 0);
        let mut page = [0; PAGE];
        for i in 0..N {
            assert_eq!(read(fd as usize, &mut page), PAGE as isize);
            assert!(page.iter().all(|&v| v == i as u8 + 1));
        }
        assert_eq!(close(fd as usize), 0);
    }
    assert_eq!(munmap(a, N * PAGE), 0);
}

fn check_madv_zero(a: usize) {
    const N: usize = 128;
    map_anon(a, N * PAGE);
    let before = free_frames();
    assert_eq!(madvise(a, N * PAGE, MADV_POPULATE_READ), 0);
    let read = free_frames();
    for i in 0..N {
        assert_eq!(resident(a + i * PAGE), 1);
        assert_eq!(load(a + i * PAGE), 0);
    }
    assert_eq!(madvise(a, N * PAGE, MADV_POPULATE_WRITE), 0);
    let ready = free_frames();
    for i in 0..N {
        store(a + i * PAGE, i as u8);
    }
    let written = free_frames();
    println!("madv-zero frames read={} write={} store={}", before - read, read - ready, ready - written);
    assert!((before - ready - N as isize).abs() <= 8);
    assert!((ready - written).abs() <= 8);
    for i in 0..N {
        assert_eq!(load(a + i * PAGE), i as u8);
    }
    assert_eq!(munmap(a, N * PAGE), 0);
}

fn check_madv_file(a: usize) {
    let fd = open("/tmp/madv-file\0", OpenFlags::CREATE | OpenFlags::RDWR);
    assert!(fd >= 0);
    assert_eq!(write(fd as usize, &[b'A'; PAGE]), PAGE as isize);
    assert_eq!(write(fd as usize, b"BC"), 2);
    for flags in [PRIVATE, SHARED] {
        for advice in [MADV_POPULATE_READ, MADV_POPULATE_WRITE] {
            assert_eq!(mmap(a, 2 * PAGE, READ | WRITE, flags | FIXED_NOREPLACE, fd, PAGE), a as isize);
            assert_eq!((resident(a), resident(a + PAGE)), (0, 0));
            assert_eq!(madvise(a, 2 * PAGE, advice), -14);
            assert_eq!((resident(a), resident(a + PAGE)), (1, 0));
            assert_eq!((load(a), load(a + 1), load(a + 2)), (b'B', b'C', 0));
            assert_eq!(munmap(a, 2 * PAGE), 0);
        }
    }
    let shared = a + 2 * PAGE;
    for (addr, flags) in [(a, PRIVATE), (shared, SHARED)] {
        assert_eq!(mmap(addr, 2 * PAGE, READ | WRITE, flags | FIXED_NOREPLACE, fd, 0), addr as isize);
        assert_eq!(madvise(addr, 2 * PAGE, MADV_POPULATE_READ), 0);
        assert_eq!((resident(addr), resident(addr + PAGE)), (1, 1));
        assert_eq!(madvise(addr, PAGE, MADV_POPULATE_WRITE), 0);
        assert_eq!(load(addr), b'A');
    }
    // A shared store distinguishes an already detached private PTE from a deferred copy.
    store(shared, b'S');
    assert_eq!(load(a), b'A');
    store(shared, b'A');
    assert_eq!(syscall(62, [fd as usize, 0, 0, 0, 0, 0]), 0);
    let mut byte = [0];
    assert_eq!(read(fd as usize, &mut byte), 1);
    assert_eq!(byte[0], b'A');
    let cold = a + 4 * PAGE;
    assert_eq!(syscall(46, [fd as usize, 3 * PAGE, 0, 0, 0, 0]), 0);
    assert_eq!(mmap(cold, PAGE, READ, PRIVATE | FIXED_NOREPLACE, fd, 2 * PAGE), cold as isize);
    assert_eq!(close(fd as usize), 0);
    println!("madv-file private/shared EOF=-14/10 isolation ok");

    // Exhaust allocatable frames. The prepared page must still accept a store,
    // while WRITE on the other resident private file page still needs a copy.
    let pressure = 0x4000_0000;
    let size = 1 << 30;
    map_anon(pressure, size);
    let oom = madvise(pressure, size, MADV_POPULATE_WRITE);
    let cow = madvise(a + PAGE, PAGE, MADV_POPULATE_WRITE);
    let file = madvise(cold, PAGE, MADV_POPULATE_READ);
    store(a, b'Z');
    assert_eq!(munmap(pressure + PAGE, size - 2 * PAGE), 0);
    let ends = (resident(pressure), resident(pressure + size - PAGE));
    println!("madv-oom write={} cow={} file={} ends={:?}", oom, cow, file, ends);
    assert_eq!((oom, cow, file, ends), (-12, -12, -12, (1, 0)));
    assert_eq!(resident(cold), 0);
    assert_eq!(madvise(cold, PAGE, MADV_POPULATE_READ), 0);
    assert_eq!(load(cold), 0);
    assert_eq!((load(a), load(a + PAGE), load(shared)), (b'Z', b'B', b'A'));
    assert_eq!(madvise(a + PAGE, PAGE, MADV_POPULATE_WRITE), 0);
    store(a + PAGE, b'X');
    assert_eq!(load(shared + PAGE), b'B');
    assert_eq!(munmap(pressure, size), 0);
    assert_eq!(munmap(a, 5 * PAGE), 0);
}

const RACE_LEN: usize = 512 * PAGE;

fn race_madv_write(a: usize) -> ! {
    exit(-madvise(a, RACE_LEN, MADV_POPULATE_WRITE) as i32)
}

fn check_madv_race(a: usize) {
    let fd = open("/tmp/madv-race\0", OpenFlags::CREATE | OpenFlags::RDWR);
    assert!(fd >= 0);
    assert_eq!(syscall(62, [fd as usize, RACE_LEN - PAGE, 0, 0, 0, 0]), (RACE_LEN - PAGE) as isize);
    assert_eq!(write(fd as usize, b"F"), 1);
    let last = a + RACE_LEN - PAGE;
    for op in 0..3 {
        assert_eq!(mmap(a, RACE_LEN, READ | WRITE, PRIVATE | FIXED_NOREPLACE, fd, 0), a as isize);
        let tid = user_lib::thread_create(race_madv_write as *const () as usize, a);
        assert!(tid > 0);
        while resident(a) == 0 {
            yield_();
        }
        match op {
            0 => assert_eq!(munmap(last, PAGE), 0),
            1 => assert_eq!(mprotect(last, PAGE, 0), 0),
            _ => assert_eq!(mmap(a, RACE_LEN, READ | WRITE, PRIVATE | ANONYMOUS | FIXED, -1, 0), a as isize),
        }
        let errno = user_lib::waittid(tid as usize);
        println!("madv-race op={} errno={}", op, errno);
        assert!(matches!(errno, 0 | 11)); // Completed before the change, or version mismatch.
        match op {
            0 => map_anon(last, PAGE),
            1 => {
                assert_eq!(madvise(last, PAGE, MADV_POPULATE_WRITE), -22);
                assert_eq!(mprotect(last, PAGE, READ), 0);
                assert_eq!(load(last), b'F');
            }
            _ => {
                let mut bits = [0xffu8; RACE_LEN / PAGE];
                assert_eq!(syscall(232, [a, RACE_LEN, bits.as_mut_ptr() as usize, 0, 0, 0]), 0);
                assert!(bits.iter().all(|&bit| bit == 0));
            }
        }
        if op != 1 {
            assert_eq!(load(last), 0);
        }
        assert_eq!(munmap(a, RACE_LEN), 0);
    }
    assert_eq!(close(fd as usize), 0);
}

fn check_madv_populate() {
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        let a = 0x3000_0000;
        let b = a + PAGE;
        let c = b + PAGE;
        map_anon(a, 3 * PAGE);
        let rc = (madvise(a, PAGE, MADV_POPULATE_READ), madvise(b, PAGE, MADV_POPULATE_WRITE));
        println!("madv-populate 22/23 rc={:?} resident={:?}", rc, (resident(a), resident(b)));
        assert_eq!(rc, (0, 0));
        assert_eq!((resident(a), resident(b), resident(c)), (1, 1, 0));
        assert_eq!((load(a), load(b)), (0, 0));
        assert_eq!(munmap(a, 3 * PAGE), 0);
        for advice in [MADV_POPULATE_READ, MADV_POPULATE_WRITE] {
            assert_eq!(madvise(0, 0, advice), 0);
            assert_eq!(madvise(1, 0, advice), -22);
            assert_eq!(madvise(a + 1, PAGE, advice), -22);
            assert_eq!(madvise(0, usize::MAX, advice), -22);
            assert_eq!(madvise(usize::MAX - PAGE + 1, PAGE, advice), -22);
            assert_eq!(madvise(a, PAGE, advice), -12);
            map_anon(a, 3 * PAGE);
            assert_eq!(mprotect(b, PAGE, 0), 0);
            assert_eq!(madvise(a, 3 * PAGE, advice), -22);
            assert_eq!((resident(a), resident(b), resident(c)), (1, 0, 0));
            assert_eq!(madvise(a, PAGE, MADV_DONTNEED), 0);
            assert_eq!(munmap(b, PAGE), 0);
            assert_eq!(madvise(a, 2 * PAGE + 1, advice), -12);
            assert_eq!((resident(a), resident(c)), (1, 1));
            assert_eq!(munmap(a, 3 * PAGE), 0);
            println!("madv-populate {} denied=-22/100 hole=-12/1-1", advice);
            check_madv_cow(a, advice, false);
            check_madv_cow(a, advice, true);
        }
        for (prot, read_rc, write_rc) in [(READ, 0, -22), (WRITE, -22, 0), (0, -22, -22)] {
            assert_eq!(mmap(a, PAGE, prot, PRIVATE | ANONYMOUS | FIXED_NOREPLACE, -1, 0), a as isize);
            assert_eq!(madvise(a, PAGE, MADV_POPULATE_READ), read_rc);
            assert_eq!(resident(a), u8::from(read_rc == 0));
            assert_eq!(madvise(a, PAGE, MADV_POPULATE_WRITE), write_rc);
            assert_eq!(resident(a), u8::from(prot != 0));
            assert_eq!(mprotect(a, PAGE, WRITE), 0);
            assert_eq!(madvise(a, PAGE, MADV_POPULATE_READ), -22);
            assert_eq!(mprotect(a, PAGE, READ | WRITE), 0);
            assert_eq!(madvise(a, PAGE, MADV_POPULATE_READ), 0);
            assert_eq!(munmap(a, PAGE), 0);
        }
        map_anon(a, 2 * PAGE);
        assert_eq!(syscall(284, [a, 2 * PAGE, 1, 0, 0, 0]), 0); // MLOCK_ONFAULT
        assert_eq!((resident(a), resident(b)), (0, 0));
        assert_eq!(locked_kb(SELF_STATUS), Some(8));
        assert_eq!(madvise(a, PAGE, MADV_POPULATE_READ), 0);
        assert_eq!(madvise(b, PAGE, MADV_POPULATE_WRITE), 0);
        assert_eq!((resident(a), resident(b)), (1, 1));
        assert_eq!(locked_kb(SELF_STATUS), Some(8));
        assert_eq!(madvise(a, 2 * PAGE, MADV_DONTNEED), -22);
        assert_eq!(munmap(a, 2 * PAGE), 0);
        check_madv_zero(a);
        check_madv_file(a);
        check_madv_race(a);
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(pid as usize, &mut code), pid);
    assert_eq!(code, 17);
    println!("mmap-vma-madv-populate-ok");
}

const PAGEMAP: &str = "/proc/self/pagemap\0";
const PRESENT: [u8; 8] = (1u64 << 63).to_ne_bytes();

fn check_pagemap_fork(pm: usize, addr: usize) {
    let parent = format!("/proc/{}/pagemap\0", user_lib::getpid());
    let mut done = [0; 2];
    assert_eq!(user_lib::pipe(&mut done), 0);
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        assert_eq!(open(&parent, OpenFlags::RDONLY), -2);
        assert_eq!(munmap(addr, PAGE), 0);
        let mut bytes = [0xff; 8];
        assert_eq!(read(pm, &mut bytes), 8);
        assert_eq!(bytes, PRESENT);
        let own = open(PAGEMAP, OpenFlags::RDONLY);
        assert!(own >= 0);
        let pos = addr / PAGE * 8;
        assert_eq!(syscall(62, [own as usize, pos, 0, 0, 0, 0]), pos as isize);
        assert_eq!(read(own as usize, &mut bytes), 8);
        assert_eq!(bytes, [0; 8]);

        // Wait for reparenting, then report EOF to the original test process.
        let opener = user_lib::getpid();
        let child = fork();
        assert!(child >= 0);
        if child == 0 {
            while syscall(173, [0; 6]) == opener {
                yield_();
            }
            assert_eq!(read(own as usize, &mut bytes), 0);
            assert_eq!(write(done[1] as usize, b"E"), 1);
            exit(0);
        }
        exit(17);
    }
    assert_eq!(close(done[1] as usize), 0);
    let mut code = 0;
    assert_eq!(waitpid(pid as usize, &mut code), pid);
    assert_eq!(code, 17);
    assert_eq!(read(done[0] as usize, &mut [0]), 1);
    assert_eq!(close(done[0] as usize), 0);
    assert_eq!(syscall(62, [pm, 0, 1, 0, 0, 0]), (addr / PAGE * 8 + 8) as isize);
}

fn check_pagemap() {
    const END: usize = (1usize << 38) / PAGE * 8;
    let pm = open(PAGEMAP, OpenFlags::RDONLY);
    println!("pagemap open={}", pm);
    assert!(pm >= 0);
    let pm = pm as usize;
    let offset = |addr: usize| addr / PAGE * 8;
    let seek = |pos| assert_eq!(syscall(62, [pm, pos, 0, 0, 0, 0]), pos as isize);
    let pread = |pos, buf: &mut [u8]| {
        syscall(67, [pm, buf.as_mut_ptr() as usize, buf.len(), pos, 0, 0])
    };
    let check = |addr, expected| {
        let mut bytes = [0xff; 8];
        seek(offset(addr));
        assert_eq!(read(pm, &mut bytes), 8);
        assert_eq!(u64::from_ne_bytes(bytes), (expected as u64) << 63);
        assert_eq!(resident(addr), expected);
    };
    let a = 0x3000_0000;
    let b = a + PAGE;
    let c = b + PAGE;
    map_anon(a, 3 * PAGE);
    for addr in [a, b, c] {
        check(addr, 0);
    }
    store(b, 1);
    check(b, 1);
    check(a, 0);
    check(c, 0);
    assert_eq!(madvise(b, PAGE, MADV_DONTNEED), 0);
    check(b, 0);
    store(b, 2);
    assert_eq!(munmap(b, PAGE), 0);
    store(a, 3);
    store(c, 4);
    let mut buf = [0xff; 24];
    seek(offset(a));
    assert_eq!(read(pm, &mut buf[..8]), 8);
    assert_eq!(pread(offset(c), &mut buf[16..]), 8);
    assert_eq!(read(pm, &mut buf[8..]), 16);
    assert_eq!(buf[..8], PRESENT);
    assert_eq!(buf[8..16], [0; 8]);
    assert_eq!(buf[16..], PRESENT);
    let mut span = [0; 24];
    assert_eq!(pread(offset(a), &mut span), 24);
    assert_eq!(span, buf);
    check(buf.as_ptr() as usize & !(PAGE - 1), 1);

    seek(offset(a));
    check_pagemap_fork(pm, a);
    assert_eq!(munmap(a, 3 * PAGE), 0);
    assert_eq!(pread(offset(a), &mut span), 24);
    assert_eq!(span, [0; 24]);

    seek(1);
    assert_eq!(read(pm, &mut buf[..8]), -22);
    assert_eq!(pread(1, &mut buf[..8]), -22);
    seek(PAGE - 8);
    assert_eq!(read(pm, &mut buf[..9]), -22);
    assert_eq!(pread(END - 8, &mut buf[..9]), -22);
    assert_eq!(pread(usize::MAX - 7, &mut buf[..8]), -22);
    assert_eq!(pread(END + 8, &mut buf), 0);
    assert_eq!(pread(END - 8, &mut buf), 8);
    seek(END - 8);
    buf.fill(0xff);
    assert_eq!(read(pm, &mut buf), 8);
    assert_eq!(buf[8..], [0xff; 16]);
    assert_eq!(read(pm, &mut buf), 0);
    seek(isize::MAX as usize - 7);
    assert_eq!(read(pm, &mut buf), 0);
    assert_eq!(write(pm, &buf[..8]), -9);
    for flags in [OpenFlags::WRONLY, OpenFlags::RDWR, OpenFlags::TRUNC] {
        assert_eq!(open(PAGEMAP, flags), -30);
    }

    // Mirror mmap12, but fail on any missing page before reading file contents.
    let fd = open("/tmp/pagemap-file\0", OpenFlags::CREATE | OpenFlags::RDWR);
    assert!(fd >= 0);
    let len = 1 << 20;
    assert_eq!(syscall(46, [fd as usize, len, 0, 0, 0, 0]), 0);
    let flags = PRIVATE | POPULATE | FIXED_NOREPLACE;
    assert_eq!(mmap(a, len, READ | WRITE, flags, fd, 0), a as isize);
    assert_eq!(close(fd as usize), 0);
    for addr in (a..a + len).step_by(PAGE) {
        check(addr, 1);
    }
    // A single entry may straddle two destination pages.
    let split = unsafe { core::slice::from_raw_parts_mut((b - 3) as *mut u8, 8) };
    seek(offset(a));
    assert_eq!(read(pm, split), 8);
    assert_eq!(split, PRESENT);
    split.fill(0);
    assert_eq!(pread(offset(c), split), 8);
    assert_eq!(split, PRESENT);
    assert_eq!(munmap(a, len), 0);
    assert_eq!(close(pm), 0);
    println!("mmap-vma-pagemap-ok populate=256/256");
}

fn check_memlock() {
    let cases: [fn(usize); 9] = [
        check_memlock_caps, check_memlock_ranges, check_memlock_stack,
        check_memlock_remap, check_memlock_alias, check_memlock_prefault,
        check_memlock_race, check_memlock_oom, check_map_locked,
    ];
    let mut passed = 0;
    for (index, test) in cases.iter().enumerate() {
        let pid = fork();
        assert!(pid >= 0);
        if pid == 0 {
            if index != 0 {
                memlock_limit(2 * PAGE);
                assert_eq!(syscall(146, [1000, 0, 0, 0, 0, 0]), 0);
                assert_eq!(syscall(175, [0; 6]), 1000);
                assert_eq!(capabilities()[0] & IPC_LOCK, 0);
            }
            map_anon(0x3000_0000, 3 * PAGE);
            test(0x3000_0000);
            exit(17);
        }
        let mut code = 0;
        assert_eq!(waitpid(pid as usize, &mut code), pid);
        println!("memlock case={} exit={}", index, code);
        passed += usize::from(code == 17);
    }
    assert_eq!(passed, cases.len());
    println!("mmap-vma-memlock-ok");
}

fn mlockall(flags: usize) -> isize {
    syscall(230, [flags, 0, 0, 0, 0, 0])
}

fn check_all_flags(flags: usize) {
    let a = 0x3000_0000;
    let b = a + 8 * PAGE;
    map_anon(a, 2 * PAGE);
    assert_eq!(load(a), 0);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    let file = mmap(0, PAGE, READ, PRIVATE, fd, PAGE);
    let shared = mmap(0, PAGE, READ | WRITE, SHARED | ANONYMOUS, -1, 0);
    let none = mmap(0, PAGE, 0, PRIVATE | ANONYMOUS, -1, 0);
    assert!(file > 0 && shared > 0 && none > 0);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    let rc = mlockall(flags);
    let old = locked_kb(SELF_STATUS).unwrap();
    map_anon(b, PAGE);
    let new = locked_kb(SELF_STATUS).unwrap();
    let bits = (resident(a + PAGE), resident(b), resident(file as usize),
        resident(shared as usize), resident(none as usize));
    let advice = (madvise(a + PAGE, PAGE, MADV_DONTNEED), madvise(b, PAGE, MADV_DONTNEED));
    println!("mlockall flags={} rc={} kB={}/{} resident={:?} advice={:?}",
        flags, rc, old, new, bits, advice);
    let valid = matches!(flags, 1..=3 | 5..=7);
    let current = valid && flags & 1 != 0;
    let future = valid && flags & 2 != 0;
    let eager = flags & 4 == 0;
    let populated = u8::from(current && eager);
    assert_eq!(rc, if valid { 0 } else { -22 });
    if current {
        assert!(old >= 1024 + 20);
    } else {
        assert_eq!(old, 0);
    }
    assert_eq!(new, old + if future { 4 } else { 0 });
    assert_eq!(bits, (populated, u8::from(future && eager), populated, populated, 0));
    let locked = if current { -22 } else { 0 };
    assert_eq!(advice, (locked, if future { -22 } else { 0 }));
    if current {
        let stack = &flags as *const usize as usize & !(PAGE - 1);
        for page in [stack, a, file as usize, shared as usize, none as usize] {
            assert_eq!(madvise(page, PAGE, MADV_DONTNEED), -22);
        }
        assert_eq!(load(file as usize), b'B');
        assert_eq!(load(shared as usize), 0);
        assert_eq!(munlock(none as usize, PAGE), 0);
        assert_eq!(locked_kb(SELF_STATUS), Some(new - 4));
    }
    assert_eq!(syscall(231, [0; 6]), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), 0);
    map_anon(b + PAGE, PAGE);
    assert_eq!(resident(b + PAGE), 0);
    assert_eq!(madvise(b + PAGE, PAGE, MADV_DONTNEED), 0);
}

fn check_all_limits() {
    memlock_limit(0);
    assert_eq!(mlockall(5), 0);
    assert_eq!(syscall(231, [0; 6]), 0);
    set_effective_lock_cap(false);
    let root = mlockall(1);
    assert_eq!(syscall(146, [1000, 0, 0, 0, 0, 0]), 0);
    assert_eq!(capabilities()[0] & IPC_LOCK, 0);
    let zero = mlockall(1);
    let invalid = mlockall(4);
    memlock_limit(7);
    let tiny = mlockall(1);
    println!("mlockall zero root={} user={} invalid={} tiny={}", root, zero, invalid, tiny);
    assert_eq!((root, zero, invalid, tiny), (-1, -1, -22, -12));
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
}

fn check_all_failure(oom: bool) {
    let a = 0x3000_0000;
    let pressure = 0x4000_0000;
    let size = if oom { 1 << 30 } else { 2 * PAGE };
    map_anon(a, PAGE);
    store(a, b'A');
    assert_eq!(mlock(a, PAGE), 0);
    if oom {
        map_anon(pressure, size);
    } else {
        let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
        assert!(fd >= 0);
        assert_eq!(mmap(pressure, size, READ, PRIVATE | FIXED, fd, 4 * PAGE), pressure as isize);
        assert_eq!(close(fd as usize), 0);
    }
    let rc = mlockall(3);
    if oom {
        assert_eq!(munmap(pressure + PAGE, size - PAGE), 0);
    } else {
        assert_eq!(resident(pressure + PAGE), 0);
    }
    println!("mlockall oom={} rc={} first={} kB={:?}", oom, rc, resident(pressure), locked_kb(SELF_STATUS));
    assert_eq!(rc, -12);
    assert_eq!(resident(pressure), 1);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(load(a), b'A');
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(madvise(pressure, PAGE, MADV_DONTNEED), 0);
    map_anon(a + PAGE, PAGE);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
}

fn future_stack(base: usize) -> ! {
    let stack = &base as *const usize as usize & !(PAGE - 1);
    assert_eq!(locked_kb(SELF_STATUS), Some(base + 1024));
    assert_eq!(resident(stack), 1);
    assert_eq!(madvise(stack, PAGE, MADV_DONTNEED), -22);
    exit(17)
}

fn check_future(flags: usize) {
    let a = 0x3000_0000;
    map_anon(a, PAGE);
    let brk = syscall(214, [0; 6]) as usize;
    assert_eq!(mlockall(flags), 0);
    let eager = u8::from(flags == 2);
    // Linux keeps the source's lock mode, including for a previously unlocked VMA.
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 0, 0, 0]), a as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    let heap = (brk + PAGE - 1) & !(PAGE - 1);
    assert_eq!(syscall(214, [heap + PAGE, 0, 0, 0, 0, 0]), (heap + PAGE) as isize);
    assert_eq!(resident(heap), eager);
    assert_eq!(madvise(heap, PAGE, MADV_DONTNEED), -22);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(syscall(214, [brk, 0, 0, 0, 0, 0]), brk as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(0));
    let b = a + 4 * PAGE;
    map_anon(b, PAGE);
    store(b, b'X');
    assert_eq!(syscall(216, [b, PAGE, 2 * PAGE, 0, 0, 0]), b as isize);
    assert_eq!(resident(b + PAGE), eager);
    assert_eq!(syscall(216, [b, 2 * PAGE, 3 * PAGE, 3, a, 0]), a as isize);
    assert_eq!(load(a), b'X');
    assert_eq!(resident(a + 2 * PAGE), eager);
    assert_eq!(locked_kb(SELF_STATUS), Some(12));
    let id = syscall(194, [0, PAGE, 0o600, 0, 0, 0]);
    assert!(id >= 0);
    let shm = syscall(196, [id as usize, 0, 0, 0, 0, 0]);
    assert_eq!(syscall(195, [id as usize, 0, 0, 0, 0, 0]), 0);
    assert!(shm > 0);
    assert_eq!(resident(shm as usize), eager);
    assert_eq!(madvise(shm as usize, PAGE, MADV_DONTNEED), -22);
    assert_eq!(locked_kb(SELF_STATUS), Some(16));
    assert_eq!(syscall(197, [shm as usize, 0, 0, 0, 0, 0]), 0);
    let tid = user_lib::thread_create(future_stack as *const () as usize, 12);
    assert!(tid > 0);
    assert_eq!(user_lib::waittid(tid as usize), 17);
    assert_eq!(locked_kb(SELF_STATUS), Some(12));
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    assert_eq!(mmap(b, PAGE, READ, SHARED | FIXED, fd, PAGE), b as isize);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(resident(b), eager);
    assert_eq!(load(b), b'B');
    assert_eq!(madvise(b, PAGE, MADV_DONTNEED), -22);
    let none = mmap(0, PAGE, 0, PRIVATE | ANONYMOUS, -1, 0);
    assert!(none > 0);
    assert_eq!(resident(none as usize), 0);
    assert_eq!(locked_kb(SELF_STATUS), Some(20));
    println!("mlockall future={} heap/remap/shm/file={} stack=1024 kB=20", flags, eager);
}

fn check_future_limit() {
    let a = 0x3000_0000;
    let fixed = PRIVATE | ANONYMOUS | FIXED;
    let brk = syscall(214, [0; 6]) as usize;
    memlock_limit(PAGE);
    set_effective_lock_cap(false);
    assert_eq!(mlockall(2), 0);
    map_anon(a, PAGE);
    store(a, b'A');
    assert_eq!(mlockall(5), -12);
    assert_eq!(mmap(a, 2 * PAGE, READ, fixed, -1, 0), -11);
    assert_eq!(syscall(214, [brk + PAGE, 0, 0, 0, 0, 0]), brk as isize);
    assert_eq!(syscall(214, [0; 6]), brk as isize);
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 0, 0, 0]), -11);
    assert_eq!(user_lib::thread_create(future_stack as *const () as usize, 4), -12);
    let id = syscall(194, [0, 2 * PAGE, 0o600, 0, 0, 0]);
    assert!(id >= 0);
    let rc = syscall(196, [id as usize, a, 0o40000, 0, 0, 0]);
    assert_eq!(syscall(195, [id as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(rc, -11);
    memlock_limit(2 * PAGE);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    assert_eq!(mmap(a, 2 * PAGE, READ, PRIVATE | FIXED, fd, 4 * PAGE), -12);
    assert_eq!(load(a), b'A');
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(mmap(a, PAGE, READ, PRIVATE | FIXED, fd, 4 * PAGE), a as isize);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(syscall(216, [a, PAGE, 2 * PAGE, 0, 0, 0]), -12);
    assert_eq!(load(a), b'E');
    assert_eq!(mmap(a, 2 * PAGE, READ, fixed, -1, 0), a as isize);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!(mmap(0, PAGE, READ, PRIVATE | ANONYMOUS, -1, 0), -11);
    println!("mlockall future quota brk unchanged fixed=8 EOF=-12");
}

fn check_future_reset() {
    let a = 0x3000_0000;
    assert_eq!(mlockall(2), 0);
    map_anon(a, PAGE);
    assert_eq!(mlockall(6), 0);
    map_anon(a + PAGE, PAGE);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    assert_eq!((resident(a), resident(a + PAGE)), (1, 0));
    assert_eq!(mlockall(1), 0);
    let current = locked_kb(SELF_STATUS);
    assert_eq!(resident(a + PAGE), 1);
    map_anon(a + 2 * PAGE, PAGE);
    assert_eq!(locked_kb(SELF_STATUS), current);
    assert_eq!(madvise(a + 2 * PAGE, PAGE, MADV_DONTNEED), 0);
    assert_eq!(mlockall(2), 0);
    assert_eq!(locked_kb(SELF_STATUS), current);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        map_anon(a + 3 * PAGE, PAGE);
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(madvise(a, PAGE, MADV_DONTNEED), 0);
        exit(17);
    }
    let mut code = 0;
    assert_eq!(waitpid(child as usize, &mut code), child);
    assert_eq!(code, 17);
    assert_eq!(locked_kb(SELF_STATUS), current);
    map_anon(a + 3 * PAGE, PAGE);
    assert_eq!(madvise(a + 3 * PAGE, PAGE, MADV_DONTNEED), -22);
    let path = "/mmap_vma_test\0";
    user_lib::exec(path, &[path.as_ptr(), b"check-unlocked\0".as_ptr(), core::ptr::null()]);
    panic!("exec failed");
}

fn race_future(addr: usize) -> ! {
    LOCK_READY.fetch_add(1, Ordering::AcqRel);
    while LOCK_READY.load(Ordering::Acquire) != 3 {
        yield_();
    }
    let rc = mmap(addr, PAGE, READ, PRIVATE | ANONYMOUS | FIXED_NOREPLACE, -1, 0);
    exit(if rc == addr as isize { 0 } else { -rc as i32 })
}

fn check_future_race() {
    let a = 0x3000_0000;
    let entry = race_future as *const () as usize;
    let l = user_lib::thread_create(entry, a);
    let r = user_lib::thread_create(entry, a + PAGE);
    assert!(l > 0 && r > 0);
    memlock_limit(PAGE);
    set_effective_lock_cap(false);
    assert_eq!(mlockall(2), 0);
    LOCK_READY.fetch_add(1, Ordering::AcqRel);
    let pair = (user_lib::waittid(l as usize), user_lib::waittid(r as usize));
    println!("mlockall future race={:?} kB={:?}", pair, locked_kb(SELF_STATUS));
    assert!(matches!(pair, (0, 11) | (11, 0)));
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    let win = if pair.0 == 0 { a } else { a + PAGE };
    assert_eq!(resident(win), 1);
    assert_eq!(madvise(win, PAGE, MADV_DONTNEED), -22);
}

fn check_all_zero(flags: usize) {
    let a = 0x3000_0000;
    map_anon(a, 128 * PAGE);
    for i in 0..64 {
        assert_eq!(load(a + i * PAGE), 0);
    }
    let before = free_frames();
    assert_eq!(mlockall(flags), 0);
    let after = free_frames();
    assert_eq!(resident(a + 64 * PAGE), u8::from(flags == 1));
    for i in 0..128 {
        assert_eq!(load(a + i * PAGE), 0);
    }
    let ready = free_frames();
    for i in 0..128 {
        store(a + i * PAGE, b'X');
    }
    let written = free_frames();
    println!("mlockall zero flags={} lock={} touch={} write={}", flags,
        before - after, after - ready, ready - written);
    assert!((ready - written).abs() <= 8);
    let kb = locked_kb(SELF_STATUS).unwrap();
    memlock_limit(kb * 1024);
    set_effective_lock_cap(false);
    assert_eq!(mlockall(flags), 0);
    memlock_limit(kb * 1024 - 1);
    assert_eq!(mlockall(flags), -12);
    assert_eq!(locked_kb(SELF_STATUS), Some(kb));
}

fn check_future_oom() {
    let a = 0x4000_0000;
    let size = 1 << 30;
    assert_eq!(mlockall(2), 0);
    map_anon(a, PAGE);
    store(a, b'A');
    let rc = mmap(a, size, READ, PRIVATE | ANONYMOUS | FIXED, -1, 0);
    assert_eq!(rc, -12);
    assert_eq!(load(a), b'A');
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), -22);
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    map_anon(a + PAGE, PAGE);
    assert_eq!(locked_kb(SELF_STATUS), Some(8));
    println!("mlockall future OOM={} fixed preserved", rc);
}

fn check_mlockall() {
    let mut failures = 0;
    for case in 0..=19 {
        let pid = fork();
        assert!(pid >= 0);
        if pid == 0 {
            match case {
                9 => check_all_limits(),
                10 | 11 => check_all_failure(case == 11),
                12 => check_future(2),
                13 => check_future(6),
                14 => check_future_limit(),
                15 => check_future_reset(),
                16 => check_future_race(),
                17 => check_all_zero(1),
                18 => check_all_zero(5),
                19 => check_future_oom(),
                flags => check_all_flags(flags),
            }
            exit(17);
        }
        let mut code = 0;
        assert_eq!(waitpid(pid as usize, &mut code), pid);
        println!("mlockall case={} exit={}", case, code);
        failures += usize::from(code != 17);
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
    }
    assert_eq!(failures, 0);
    println!("mmap-vma-mlockall-ok");
}

fn free_frames() -> isize {
    let fd = open("/proc/page_cache\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    let mut buf = [0; 1024];
    let n = read(fd as usize, &mut buf);
    assert!(n > 0);
    assert_eq!(close(fd as usize), 0);
    core::str::from_utf8(&buf[..n as usize]).unwrap().lines()
        .find_map(|line| line.strip_prefix("free_frames="))
        .unwrap().parse().unwrap()
}

fn check_zero_lock(on_fault: bool) {
    const N: usize = 128;
    let addr = mmap(0, N * PAGE, READ | WRITE, PRIVATE | ANONYMOUS, -1, 0);
    assert!(addr > 0);
    let addr = addr as usize;
    let mut resident = [0u8; N];
    let mincore = [addr, N * PAGE, resident.as_mut_ptr() as usize, 0, 0, 0];
    let before = free_frames();
    for i in 0..N / 2 {
        assert_eq!(load(addr + i * PAGE), 0);
    }
    let scanned = free_frames();
    assert_eq!(syscall(284, [addr, N * PAGE, on_fault as usize, 0, 0, 0]), 0);
    let locked = free_frames();
    assert_eq!(syscall(232, mincore), 0);
    assert!(resident[..N / 2].iter().all(|&v| v == 1));
    assert!(resident[N / 2..].iter().all(|&v| v == u8::from(!on_fault)));
    for i in N / 2..N {
        assert_eq!(load(addr + i * PAGE), 0);
    }
    let ready = free_frames();
    for i in 0..N {
        store(addr + i * PAGE, i as u8);
    }
    let written = free_frames();
    println!("zero-lock onfault={} read={} lock={} touch={} write={}",
        on_fault, before - scanned, scanned - locked, locked - ready, ready - written);
    // Allow small global allocator fluctuations, never a deferred half-range of COW faults.
    assert!(before - ready >= N as isize - 8);
    assert!((ready - written).abs() <= 8);
    assert_eq!(madvise(addr, PAGE, MADV_DONTNEED), -22);
    assert_eq!(munmap(addr, N * PAGE), 0);
}

fn check_zero_isolation() {
    let a = mmap(0, PAGE, READ, PRIVATE | ANONYMOUS, -1, 0);
    let b = mmap(0, PAGE, READ | WRITE, PRIVATE | ANONYMOUS, -1, 0);
    assert!(a > 0 && b > 0);
    let (a, b) = (a as usize, b as usize);
    assert_eq!((load(a), load(b)), (0, 0));
    assert_eq!(mprotect(a, PAGE, READ | WRITE), 0);
    store(a, 42);
    assert_eq!((load(a), load(b)), (42, 0));
    let mut resident = 0u8;
    let mincore = [a, PAGE, &mut resident as *mut u8 as usize, 0, 0, 0];
    assert_eq!(madvise(a, PAGE, MADV_DONTNEED), 0);
    assert_eq!(syscall(232, mincore), 0);
    assert_eq!(resident, 0);
    assert_eq!(load(a), 0);
    assert_eq!(syscall(232, mincore), 0);
    assert_eq!(resident, 1);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    assert_eq!(syscall(63, [fd as usize, b, 1, 0, 0, 0]), 1);
    assert_eq!((load(a), load(b)), (0, b'A'));
    assert_eq!(close(fd as usize), 0);
    assert_eq!(munmap(a, PAGE), 0);
    assert_eq!(munmap(b, PAGE), 0);
}

fn map_anon(addr: usize, len: usize) {
    let flags = PRIVATE | ANONYMOUS | FIXED_NOREPLACE;
    assert_eq!(mmap(addr, len, READ | WRITE, flags, -1, 0), addr as isize);
}

fn map_count(addr: usize, len: usize) -> usize {
    let fd = open("/proc/self/maps\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    let mut buf = [0; 8192];
    let mut used = 0;
    loop {
        assert!(used < buf.len());
        let n = read(fd as usize, &mut buf[used..]);
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        used += n as usize;
    }
    assert_eq!(close(fd as usize), 0);
    core::str::from_utf8(&buf[..used]).unwrap().lines().filter(|line| {
        let (lo, hi) = line.split_once(' ').unwrap().0.split_once('-').unwrap();
        usize::from_str_radix(lo, 16).unwrap() < addr + len
            && addr < usize::from_str_radix(hi, 16).unwrap()
    }).count()
}

fn check_vma_restore() {
    let a = 0x3000_0000;
    let b = a + PAGE;
    let len = 3 * PAGE;
    let mut ok = true;
    // Use fresh mappings so a failed restore cannot mask the next split.
    for (name, advice) in [("dontfork", 10), ("wipe", 18), ("lock", 0)] {
        assert_eq!(map_count(a - PAGE, len + 2 * PAGE), 0);
        map_anon(a, len);
        store(b, 42);
        let initial = map_count(a, len);
        assert_eq!(if advice == 0 { mlock(b, PAGE) } else { madvise(b, PAGE, advice) }, 0);
        let split = map_count(a, len);
        if advice == 0 {
            assert_eq!(locked_kb(SELF_STATUS), Some(4));
            assert_eq!(madvise(b, PAGE, MADV_DONTNEED), -22);
            assert_eq!(munlock(b, PAGE), 0);
        } else {
            assert_eq!(madvise(b, PAGE, advice + 1), 0);
        }
        let counts = (initial, split, map_count(a, len));
        println!("vma-restore {} {:?}", name, counts);
        ok &= counts == (1, 3, 1);
        assert_eq!((resident(a), resident(b), resident(b + PAGE)), (0, 1, 0));
        assert_eq!(load(b), 42);
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(munmap(a, len), 0);
    }
    assert!(ok);

    map_anon(a, 7 * PAGE);
    for i in [1, 3, 5] {
        assert_eq!(madvise(a + i * PAGE, PAGE, 10), 0);
    }
    assert_eq!(map_count(a, 7 * PAGE), 7);
    assert_eq!(madvise(b, 3 * PAGE, 11), 0);
    assert_eq!(map_count(a, 7 * PAGE), 3);
    let c = a + 5 * PAGE;
    store(b, 23);
    store(c, 42);
    assert_eq!(madvise(b, PAGE, 18), 0);
    assert_eq!(mlock(b, PAGE), 0);
    assert_eq!(mlock(a, PAGE), 0);
    assert_eq!(munlock(b, PAGE), 0);
    assert_eq!(map_count(a, 7 * PAGE), 5);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(map_count(c, PAGE), 0);
        assert_eq!(resident(b), 0);
        assert_eq!(load(b), 0);
        assert_eq!(madvise(b, PAGE, 19), 0);
        store(b, 99);
        exit(17);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 17);
    assert_eq!((load(b), load(c)), (23, 42));
    assert_eq!(locked_kb(SELF_STATUS), Some(4));
    assert_eq!(madvise(a, 7 * PAGE, 11), 0);
    assert_eq!(map_count(a, 7 * PAGE), 3);
    assert_eq!(madvise(b, PAGE, 19), 0);
    assert_eq!(map_count(a, 7 * PAGE), 2);
    assert_eq!(syscall(284, [b, PAGE, 1, 0, 0, 0]), 0);
    assert_eq!(map_count(a, 7 * PAGE), 3);
    assert_eq!(munlock(a, 2 * PAGE), 0);
    assert_eq!(map_count(a, 7 * PAGE), 1);
    for i in [1, 3, 5] {
        assert_eq!(mlock(a + i * PAGE, PAGE), 0);
    }
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        // Fork clears the locks. Restoring the middle may only absorb its two neighbours.
        assert_eq!((load(b), load(c)), (23, 42));
        assert_eq!(map_count(a, 7 * PAGE), 7);
        assert_eq!(madvise(a + 3 * PAGE, PAGE, 18), 0);
        assert_eq!(madvise(a + 3 * PAGE, PAGE, 19), 0);
        assert_eq!(map_count(a, 7 * PAGE), 5);
        exit(17);
    }
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 17);
    assert_eq!(map_count(a, 7 * PAGE), 7);
    assert_eq!(locked_kb(SELF_STATUS), Some(12));
    assert_eq!(mprotect(b, PAGE, READ), 0);
    assert_eq!(mlock(a, 7 * PAGE), 0);
    assert_eq!(munlock(a, 7 * PAGE), 0);
    assert_eq!(map_count(a, 7 * PAGE), 3);
    expect_signal(b, true, 11);
    assert_eq!(munmap(b, PAGE), 0);
    for advice in [10, 11] {
        assert_eq!(madvise(a, 7 * PAGE, advice), -12);
        assert_eq!(map_count(a, 7 * PAGE), 2);
        assert_eq!(map_count(b, PAGE), 0);
    }
    assert_eq!(munmap(a, 7 * PAGE), 0);
}

fn check_vma_backings() {
    let a = 0x3000_0000;
    let b = a + PAGE;
    let c = b + PAGE;
    let d = c + PAGE;
    let rw = READ | WRITE;
    map_anon(a, PAGE);
    map_anon(d + PAGE, PAGE);
    assert_eq!(mmap(b, PAGE, rw, SHARED | ANONYMOUS | FIXED_NOREPLACE, -1, 0), b as isize);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(fd >= 0);
    assert_eq!(mmap(c, PAGE, rw, PRIVATE | FIXED_NOREPLACE, fd, PAGE), c as isize);
    assert_eq!(close(fd as usize), 0);
    let id = syscall(194, [0, PAGE, 0o600, 0, 0, 0]);
    assert!(id >= 0);
    assert_eq!(syscall(196, [id as usize, d, 0, 0, 0, 0]), d as isize);
    assert_eq!(syscall(195, [id as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(madvise(a, 5 * PAGE, 18), -22);
    assert_eq!(madvise(a, 5 * PAGE, 10), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        assert_eq!(map_count(a, 5 * PAGE), 1);
        store(d, 55);
        exit(17);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 17);
    assert_eq!(madvise(a, 5 * PAGE, 11), 0);
    assert_eq!(mlock(a, 5 * PAGE), 0);
    assert_eq!(munlock(a, 5 * PAGE), 0);
    assert_eq!(map_count(a, 5 * PAGE), 5);
    assert_eq!((load(b), load(c), load(d)), (0, b'B', 55));
    assert_eq!(syscall(197, [d, 0, 0, 0, 0, 0]), 0);
    assert_eq!(munmap(a, 5 * PAGE), 0);
}

fn check_first_fit() {
    const BASE: usize = 0x1000_0000;
    const END: usize = 1 << 38;
    let map = |hint, len| mmap(hint, len, READ | WRITE, PRIVATE | ANONYMOUS, -1, 0);
    assert_eq!(map(0, PAGE), BASE as isize);
    // The fixed extension merges with the anchor, leaving mmap_top inside it.
    map_anon(BASE + PAGE, 2 * PAGE);
    let hint = BASE + 5 * PAGE;
    assert_eq!(map(hint, PAGE), hint as isize);
    assert_eq!(map(hint, 2 * PAGE), (hint - 2 * PAGE) as isize);

    map_anon(hint + 2 * PAGE, PAGE);
    let id = syscall(194, [0, 2 * PAGE, 0o600, 0, 0, 0]);
    assert!(id >= 0);
    let shm = hint + 3 * PAGE;
    assert_eq!(syscall(196, [id as usize, 0, 0, 0, 0, 0]), shm as isize);
    assert_eq!(syscall(195, [id as usize, 0, 0, 0, 0, 0]), 0);
    store(shm + PAGE, 42);
    assert_eq!(map(0, PAGE), (shm + 2 * PAGE) as isize);
    assert_eq!(load(shm + PAGE), 42);
    assert_eq!(syscall(197, [shm, 0, 0, 0, 0, 0]), 0);
    assert_eq!(munmap(BASE, 11 * PAGE), 0);

    // Fill the tail lazily. Only a retry from BASE can reuse the interior hole.
    assert_eq!(map(0, END - BASE), BASE as isize);
    assert_eq!(map(0, PAGE), -12);
    assert_eq!(munmap(BASE + PAGE, 2 * PAGE), 0);
    assert_eq!(map(0, 2 * PAGE), (BASE + PAGE) as isize);
    assert_eq!(map(0, usize::MAX), -22);
    assert_eq!(munmap(BASE + 3 * PAGE, END - BASE - 3 * PAGE), 0);
    assert_eq!(munmap(BASE, 3 * PAGE), 0);
}

fn stack_probe(blocker: usize) -> ! {
    let local = &blocker as *const usize as usize;
    // One guard page after the blocker, then the 256-page thread stack.
    assert!((blocker + 2 * PAGE..blocker + 258 * PAGE).contains(&local));
    exit(17)
}

fn check_thread_stack() {
    let marker = 0u8;
    let blocker = (&marker as *const u8 as usize & !(PAGE - 1)) + 16 * PAGE;
    // Leave exactly enough space for the fixed stack and both guard pages.
    let right = blocker + 259 * PAGE;
    map_anon(blocker, PAGE);
    map_anon(right, PAGE);
    store(blocker, 42);
    store(right, 43);
    let tid = user_lib::thread_create(stack_probe as *const () as usize, blocker);
    assert!(tid > 0);
    assert_eq!(user_lib::waittid(tid as usize), 17);
    assert_eq!((load(blocker), load(right)), (42, 43));
    assert_eq!(munmap(blocker, right + PAGE - blocker), 0);
}

fn check_dontneed_range() {
    let base = 0x3000_0000;
    for (pages, sparse) in [(1, false), (512, false), (513, false), (4096, false), (1024, true)] {
        // The sparse range shares both outer leaf tables with its sentinels.
        let start = if sparse { base + PAGE } else { base };
        let end = start + pages * PAGE;
        map_anon(start - PAGE, (pages + 2) * PAGE);
        store(start - PAGE, b'L');
        store(end, b'R');
        let written = |i| !sparse || matches!(i, 510 | 511 | 518 | 1023);
        for i in 0..pages {
            if written(i) {
                store(start + i * PAGE, b'X');
            }
        }
        let mut resident = [0u8; 4096];
        let mincore = [start, pages * PAGE, resident.as_mut_ptr() as usize, 0, 0, 0];
        assert_eq!(syscall(232, mincore), 0);
        for i in 0..pages {
            assert_eq!(resident[i], u8::from(written(i)));
        }
        assert_eq!(madvise(start, pages * PAGE, MADV_DONTNEED), 0);
        assert_eq!(syscall(232, mincore), 0);
        assert!(resident[..pages].iter().all(|&v| v == 0));
        for addr in (start..end).step_by(PAGE) {
            assert_eq!(load(addr), 0);
            store(addr, b'Y');
            assert_eq!(load(addr), b'Y');
        }
        assert_eq!((load(start - PAGE), load(end)), (b'L', b'R'));
        assert_eq!(munmap(start - PAGE, (pages + 2) * PAGE), 0);
    }
}

fn check_leaf_unmap() {
    let base = 0x3000_0000;
    let leaf = 512 * PAGE;
    // Single page, full leaf, and a final group of just one page.
    for len in [PAGE, leaf, leaf + PAGE] {
        map_anon(base, len);
        for offset in (0..len).step_by(PAGE) {
            store(base + offset, b'X');
        }
        assert_eq!(munmap(base, len), 0);
        map_anon(base, len);
        for offset in (0..len).step_by(PAGE) {
            assert_eq!(load(base + offset), 0);
        }
        assert_eq!(munmap(base, len), 0);
    }

    // Leave one live PTE in each outer leaf and empty the sparse middle leaf.
    let len = 2 * leaf;
    let end = base + PAGE + len;
    let offsets = [leaf - PAGE, leaf, leaf + 7 * PAGE, 2 * leaf];
    map_anon(base, len + 2 * PAGE);
    store(base, b'L');
    store(end, b'R');
    for offset in offsets {
        store(base + offset, b'X');
    }
    assert_eq!(munmap(base + PAGE, len), 0);
    assert_eq!((load(base), load(end)), (b'L', b'R'));
    map_anon(base + PAGE, len);
    for offset in offsets {
        assert_eq!(load(base + offset), 0);
    }
    assert_eq!((load(base), load(end)), (b'L', b'R'));
    assert_eq!(munmap(base, len + 2 * PAGE), 0);
}

fn check_fixed_remap() {
    const MAY_MOVE: usize = 1;
    const REMAP_FIXED: usize = 2;
    let source = 0x2800_0000;
    let target = 0x301f_f000; // The destination spans two leaf page tables.
    let flags = PRIVATE | ANONYMOUS | FIXED_NOREPLACE;
    for addr in [source, target] {
        assert_eq!(mmap(addr, 2 * PAGE, READ | WRITE, flags, -1, 0), addr as isize);
    }
    store(source, b'A');
    store(source + PAGE, b'B');
    store(target, b'X');
    assert_eq!(
        syscall(216, [source, 2 * PAGE, 2 * PAGE, MAY_MOVE | REMAP_FIXED, target, 0]),
        target as isize
    );
    assert_eq!((load(target), load(target + PAGE)), (b'A', b'B'));
    assert_eq!(munmap(target, 2 * PAGE), 0);

    // Shrink a sparse source, then replace a populated target in the same leaf.
    map_anon(source, 5 * PAGE);
    store(source, b'A');
    store(source + 2 * PAGE, b'C');
    store(source + 3 * PAGE, b'D');
    store(source + 4 * PAGE, b'E');
    assert_eq!(syscall(216, [source, 5 * PAGE, 3 * PAGE, 0, 0, 0]), source as isize);
    assert_eq!((load(source), load(source + 2 * PAGE)), (b'A', b'C'));
    let dest = source + 3 * PAGE;
    map_anon(dest, 3 * PAGE);
    for i in 0..3 {
        assert_eq!(load(dest + i * PAGE), 0);
        store(dest + i * PAGE, b'X');
    }
    assert_eq!(
        syscall(216, [source, 3 * PAGE, 3 * PAGE, MAY_MOVE | REMAP_FIXED, dest, 0]),
        dest as isize
    );
    assert_eq!((load(dest), load(dest + PAGE), load(dest + 2 * PAGE)), (b'A', 0, b'C'));
    map_anon(source, 3 * PAGE);
    assert_eq!((load(source), load(source + 2 * PAGE)), (0, 0));
    assert_eq!(munmap(source, 6 * PAGE), 0);
}

fn load(addr: usize) -> u8 {
    unsafe { (addr as *const u8).read_volatile() }
}

fn store(addr: usize, value: u8) {
    unsafe { (addr as *mut u8).write_volatile(value) }
}

fn clone_with_clear_tid(addr: usize) -> isize {
    const CLONE_FLAGS: usize = 0x0021_0f00; // VM | FS | FILES | SIGHAND | THREAD | CHILD_CLEARTID
    let mut stack = [0u8; 1024];
    let stack_top = (stack.as_mut_ptr() as usize + stack.len()) & !15;
    let tid;
    unsafe {
        // The child exits from assembly without accessing its supplied stack.
        #[cfg(target_arch = "riscv64")]
        asm!(
            "ecall",
            "bnez a0, 2f",
            "li a7, 93",
            "ecall",
            "unimp",
            "2:",
            inlateout("a0") CLONE_FLAGS => tid,
            in("a1") stack_top, in("a2") 0usize, in("a3") 0usize, in("a4") addr,
            inlateout("a7") 220usize => _,
        );
        #[cfg(target_arch = "loongarch64")]
        asm!(
            "syscall 0",
            "bnez $a0, 2f",
            "li.w $a7, 93",
            "syscall 0",
            "break 0",
            "2:",
            inlateout("$a0") CLONE_FLAGS => tid,
            in("$a1") stack_top, in("$a2") 0usize, in("$a3") addr, in("$a4") 0usize,
            inlateout("$a7") 220usize => _,
        );
    }
    tid
}

fn expect_signal(addr: usize, write_access: bool, signal: i32) {
    let pid = fork();
    assert!(pid >= 0);
    if pid == 0 {
        if write_access {
            store(addr, b'!');
        } else {
            load(addr);
        }
        exit(123);
    }
    let mut status = 0;
    assert_eq!(
        syscall(
            260,
            [pid as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0]
        ),
        pid
    );
    assert_eq!(status, signal);
}

#[no_mangle]
fn main(_argc: usize, argv: &[&str]) -> i32 {
    if argv.get(1) == Some(&"check-unlocked") {
        map_anon(0x3000_0000, PAGE);
        assert_eq!(locked_kb(SELF_STATUS), Some(0));
        assert_eq!(resident(0x3000_0000), 0);
        println!("mlockall exec reset");
        return 17;
    }
    #[cfg(target_arch = "riscv64")]
    println!("mmap-vma arch=riscv64");
    #[cfg(target_arch = "loongarch64")]
    println!("mmap-vma arch=loongarch64");
    check_vma_restore();
    check_vma_backings();
    println!("mmap-vma-restore-ok");
    check_first_fit();
    check_thread_stack();
    println!("mmap-vma-first-fit-ok");
    check_madvise_ranges();
    check_dontneed_range();
    println!("mmap-vma-dontneed-range-ok");
    check_madvise_remove();
    check_mlock_populates_adjacent_page();
    check_locked_status();
    check_memlock();
    check_populate();
    check_pagemap();
    check_madv_populate();
    check_mlockall();
    check_zero_isolation();
    check_zero_lock(false);
    check_zero_lock(true);
    println!("mmap-vma-zero-ok");
    let dir = open("/\0", OpenFlags::RDONLY);
    assert!(dir >= 0);
    assert_eq!(mmap(0, PAGE, READ, PRIVATE, dir, 0), -19);
    assert_eq!(close(dir as usize), 0);
    let fd = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert_eq!(fd, dir);
    let base = mmap(0, 4 * PAGE, READ | WRITE, PRIVATE, fd, PAGE);
    let mirror = mmap(0, PAGE, READ, PRIVATE, fd, PAGE);
    let tail = mmap(0, 2 * PAGE, READ, PRIVATE, fd, 4 * PAGE);
    let kernel_copy = mmap(0, PAGE, READ | WRITE, PRIVATE, fd, PAGE);
    let cold_kernel_copy = mmap(0, PAGE, READ | WRITE, PRIVATE, fd, PAGE);
    let pipe_copy = mmap(0, PAGE, READ | WRITE, PRIVATE, fd, PAGE);
    let clear_tid_copy = mmap(0, PAGE, READ | WRITE, PRIVATE, fd, PAGE);
    assert!(base > 0 && mirror > 0 && tail > 0 && kernel_copy > 0 && cold_kernel_copy > 0);
    assert!(pipe_copy > 0 && clear_tid_copy > 0);
    let (base, mirror, tail) = (base as usize, mirror as usize, tail as usize);
    let (kernel_copy, cold_kernel_copy) = (kernel_copy as usize, cold_kernel_copy as usize);
    let (pipe_copy, clear_tid_copy) = (pipe_copy as usize, clear_tid_copy as usize);
    assert_eq!(load(base), b'B', "nonzero file offset");
    assert_eq!(
        mmap(base, PAGE, READ, PRIVATE | FIXED_NOREPLACE, fd, PAGE),
        -17
    );
    assert_eq!(mmap(0, PAGE, READ, PRIVATE, fd, 1), -22);
    assert_eq!(mmap(0, PAGE, READ, PRIVATE, -1, 0), -9);
    assert_eq!(mmap(0, PAGE, READ | WRITE, SHARED, fd, 0), -13);
    let shared_read = mmap(0, PAGE, READ, SHARED, fd, 0);
    assert!(shared_read > 0);
    assert_eq!(mprotect(shared_read as usize, PAGE, READ | WRITE), -13);
    assert_eq!(close(fd as usize), 0);
    assert_eq!(load(shared_read as usize), b'A');
    assert_eq!(load(kernel_copy), b'B');
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        store(kernel_copy, b'F');
        assert_eq!(load(kernel_copy), b'F');
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(load(kernel_copy), b'B');

    assert_eq!(mprotect(base + PAGE, PAGE, 0), 0);
    expect_signal(base + PAGE, false, 11);
    assert_eq!(load(base + 2 * PAGE), b'D');
    store(base, b'Z');
    assert_eq!(load(mirror), b'B');
    assert_eq!(mprotect(base + PAGE, PAGE, READ), 0);
    assert_eq!(load(base + PAGE), b'C');
    expect_signal(base + PAGE, true, 11);
    assert_eq!(munmap(base + PAGE, PAGE), 0);
    assert_eq!(mprotect(base, 3 * PAGE, READ), -12);
    expect_signal(base + PAGE, false, 11);
    store(base, b'Q');
    assert_eq!(load(base + 2 * PAGE), b'D');
    assert_eq!(load(tail + 10), b'E');
    assert_eq!(load(tail + 11), 0);
    expect_signal(tail + PAGE, false, 7);

    let fd = open("mmap-shared.bin\0", OpenFlags::CREATE | OpenFlags::RDWR);
    assert!(fd >= 0);
    assert_eq!(write(fd as usize, b"abc"), 3);
    let shared = mmap(0, PAGE, READ | WRITE, SHARED, fd, 0);
    assert!(shared > 0);
    let shared = shared as usize;
    assert_eq!(load(shared + 1), b'b');
    let private_overlay = mmap(0, PAGE, READ, PRIVATE, fd, 0);
    assert!(private_overlay > 0);
    let private_overlay = private_overlay as usize;
    assert_eq!(load(private_overlay + 1), b'b');
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        store(shared + 1, b'X');
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(load(shared + 1), b'X');
    assert_eq!(
        load(private_overlay + 1),
        b'X',
        "private mapping shares the unmodified file page"
    );
    assert_eq!(mprotect(private_overlay, PAGE, READ | WRITE), 0);
    store(private_overlay + 1, b'P');
    assert_eq!(load(private_overlay + 1), b'P');
    assert_eq!(load(shared + 1), b'X');
    assert_eq!(munmap(private_overlay, PAGE), 0);
    let reader = open("mmap-shared.bin\0", OpenFlags::RDONLY);
    assert!(reader >= 0);
    assert_eq!(syscall(63, [reader as usize, mirror, 1, 0, 0, 0]), -14);
    let mut contents = [0; 3];
    assert_eq!(read(reader as usize, &mut contents), 3);
    assert_eq!(&contents, b"aXc");
    for destination in [kernel_copy, cold_kernel_copy] {
        assert_eq!(syscall(62, [reader as usize, 0, 0, 0, 0, 0]), 0);
        assert_eq!(syscall(63, [reader as usize, destination, 1, 0, 0, 0]), 1);
        assert_eq!(load(destination), b'a');
        assert_eq!(load(mirror), b'B');
    }
    let file_again = open("mmap-fixture.bin\0", OpenFlags::RDONLY);
    assert!(file_again >= 0);
    assert_eq!(
        syscall(62, [file_again as usize, PAGE, 0, 0, 0, 0]),
        PAGE as isize
    );
    assert_eq!(read(file_again as usize, &mut contents), 3);
    assert_eq!(&contents, b"BBB");
    assert_eq!(close(file_again as usize), 0);
    assert_eq!(load(mirror), b'B');

    assert_eq!(load(pipe_copy), b'B');
    assert_eq!(syscall(59, [pipe_copy, 0, 0, 0, 0, 0]), 0);
    for offset in [0, 4] {
        let fd = unsafe { ((pipe_copy + offset) as *const i32).read_volatile() };
        assert_eq!(close(fd as usize), 0, "pipe copyout returned a descriptor");
    }
    assert_eq!(load(mirror), b'B');

    store(shared + 3, b'Y');
    assert_eq!(syscall(64, [fd as usize, shared + 3, 1, 0, 0, 0]), 1);
    assert_eq!(load(shared + 3), b'Y');

    // The buffer aliases the file's backing frame. No overlapping Rust slices.
    assert_eq!(syscall(62, [reader as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(syscall(63, [reader as usize, shared + 1, 2, 0, 0, 0]), 2);
    assert_eq!((load(shared + 1), load(shared + 2)), (b'a', b'X'));
    assert_eq!(syscall(62, [fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(syscall(64, [fd as usize, shared + 1, 2, 0, 0, 0]), 2);
    assert_eq!((load(shared), load(shared + 1)), (b'a', b'X'));
    assert_eq!(syscall(46, [fd as usize, 1, 0, 0, 0, 0]), 0);
    assert_eq!((load(shared), load(shared + 1)), (b'a', 0));
    let truncated = open("mmap-shared.bin\0", OpenFlags::RDWR | OpenFlags::TRUNC);
    assert!(truncated >= 0);
    expect_signal(shared, false, 7);
    assert_eq!(close(truncated as usize), 0);
    assert_eq!(munmap(shared, PAGE), 0);

    let three = mmap(0, 3 * PAGE, READ | WRITE, PRIVATE | ANONYMOUS, -1, 0);
    assert!(three > 0);
    let three = three as usize;
    store(three, 1);
    store(three + PAGE, 2);
    store(three + 2 * PAGE, 3);
    assert_eq!(
        mmap(three + PAGE, PAGE, READ, PRIVATE | ANONYMOUS | FIXED, -1, 0),
        (three + PAGE) as isize
    );
    assert_eq!(
        (load(three), load(three + PAGE), load(three + 2 * PAGE)),
        (1, 0, 3)
    );

    let anon = mmap(0, PAGE, 0, PRIVATE | ANONYMOUS, -1, 0);
    assert!(anon > 0);
    expect_signal(anon as usize, false, 11);
    assert_eq!(mprotect(anon as usize, PAGE, READ | WRITE), 0);
    assert_eq!(load(anon as usize), 0);

    let anon_shared = mmap(0, 3 * PAGE, READ | WRITE, SHARED | ANONYMOUS, -1, 0);
    assert!(anon_shared > 0);
    let anon_shared = anon_shared as usize;
    assert_eq!(mprotect(anon_shared + PAGE, PAGE, READ), 0);
    let child = fork();
    assert!(child >= 0);
    if child == 0 {
        store(anon_shared + 2 * PAGE, b'R');
        exit(0);
    }
    let mut status = 0;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    assert_eq!(load(anon_shared), 0);
    assert_eq!(load(anon_shared + 2 * PAGE), b'R');

    assert_eq!(load(clear_tid_copy), b'B');
    assert!(clone_with_clear_tid(clear_tid_copy) > 0);
    // On SMP one yield need not outlast the child's exit on another CPU.
    let deadline = user_lib::get_monotonic_ms() + 1000;
    while unsafe { (clear_tid_copy as *const i32).read_volatile() } != 0
        && user_lib::get_monotonic_ms() < deadline
    {
        yield_();
    }
    assert_eq!(
        unsafe { (clear_tid_copy as *const i32).read_volatile() },
        0,
        "thread exit cleared TID through a private file mapping"
    );
    assert_eq!(load(mirror), b'B');
    println!("mmap-vma-clear-tid-ok");
    check_leaf_unmap();
    check_fixed_remap();
    println!("mmap-vma-leaf-unmap-ok");
    println!("mmap-vma-test-ok");
    0
}
