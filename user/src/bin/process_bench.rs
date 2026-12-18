#![no_std]
#![no_main]

//! Same standalone init and read-only disk run on both kernels.
#[macro_use]
extern crate user_lib;
use core::{arch::asm, ptr};
use user_lib::{close, exec, exit, fork, open, pipe, read, waitpid, write, OpenFlags};

fn syscall(id: usize, [a, b, c, d]: [usize; 4]) -> isize {
    let ret;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => ret, in("a1") b, in("a2") c, in("a3") d);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => ret, in("$a1") b, in("$a2") c, in("$a3") d);
    }
    ret
}

const IMAGE: &str = "/initproc\0";

fn now() -> usize {
    let mut ts = [0usize; 2];
    assert_eq!(syscall(113, [1, ts.as_mut_ptr() as usize, 0, 0]), 0);
    ts[0] * 1_000_000_000 + ts[1]
}

fn measure(name: &str, count: usize, mut operation: impl FnMut()) {
    for _ in 0..4 {
        operation();
    }
    let start = now();
    for _ in 0..count {
        operation();
    }
    let elapsed = now() - start;
    println!("bench {} {} {}", name, count, elapsed);
}

fn join(pid: isize) {
    assert!(pid > 0);
    let mut status = 0;
    assert_eq!(waitpid(pid as usize, &mut status), pid);
    assert_eq!(status, 42);
}

fn spawn(replace: bool) {
    let pid = fork();
    if pid == 0 {
        if replace {
            exec(IMAGE, &[IMAGE.as_ptr(), b"leaf\0".as_ptr(), ptr::null()]);
            exit(99);
        }
        exit(42);
    }
    join(pid);
}

fn flock(fd: usize, op: usize) -> isize {
    syscall(32, [fd, op, 0, 0])
}

fn send(fd: i32) {
    assert_eq!(write(fd as usize, &[1]), 1);
}

fn receive(fd: i32) {
    assert_eq!(read(fd as usize, &mut [0]), 1);
}

fn handoff() {
    // One persistent peer, distinct descriptions for the same inode. Confirm
    // contention before blocking. The timing includes the pipe rendezvous.
    const N: usize = 256;
    let mut start = [-1; 2];
    let mut reply = [-1; 2];
    assert_eq!(pipe(&mut start), 0);
    assert_eq!(pipe(&mut reply), 0);
    let pid = fork();
    assert!(pid >= 0);
    let file = open(IMAGE, OpenFlags::RDONLY);
    assert!(file >= 0);
    let fd = file as usize;
    if pid == 0 {
        for _ in 0..N + 4 {
            receive(start[0]);
            assert_eq!(flock(fd, 2 | 4), -11);
            send(reply[1]);
            assert_eq!(flock(fd, 2), 0);
            assert_eq!(flock(fd, 8), 0);
            send(reply[1]);
        }
        exit(42);
    }
    measure("flock_handoff", N, || {
        assert_eq!(flock(fd, 2), 0);
        send(start[1]);
        receive(reply[0]);
        assert_eq!(flock(fd, 8), 0);
        receive(reply[0]);
    });
    join(pid);
    for end in start.iter().chain(reply.iter()).copied() {
        assert_eq!(close(end as usize), 0);
    }
    assert_eq!(close(fd), 0);
}

#[no_mangle]
fn main(_: usize, args: &[&str]) -> i32 {
    if args.get(1) == Some(&"leaf") {
        return 42;
    }
    measure("fork_exit", 128, || spawn(false));
    measure("fork_exec", 64, || spawn(true));
    measure("open_close", 2048, || {
        let fd = open(IMAGE, OpenFlags::RDONLY);
        assert_eq!(fd, 3);
        assert_eq!(close(fd as usize), 0);
    });
    let a = open(IMAGE, OpenFlags::RDONLY);
    let b = open(IMAGE, OpenFlags::RDONLY);
    assert_eq!((a, b), (3, 4));
    let mut source = 3;
    measure("dup3_replace", 8192, || {
        assert_eq!(syscall(24, [source, 61, 0, 0]), 61);
        source = 7 - source;
    });
    for fd in [3, 4, 61] {
        assert_eq!(close(fd), 0);
    }
    handoff();
    0
}
