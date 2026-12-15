#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;
use core::arch::asm;
use user_lib::{close, exit, get_monotonic_ms, pipe, waitpid, yield_};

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

const PID: usize = 9001;
const VM: u64 = 0x100;
const THREAD: u64 = VM | 0x800 | 0x10000;

fn probe(op: usize, arg: usize) -> isize {
    syscall(1099, [op, arg, 0, 0])
}

fn counts() -> [isize; 6] {
    core::array::from_fn(|i| probe(i + 1, 0))
}

fn check(expected: [isize; 6]) {
    // Reaping may beat PostSwitch recycling the child's kernel stack.
    let until = get_monotonic_ms() + 1000;
    loop {
        let actual = counts();
        if actual == expected {
            return;
        }
        assert!(
            get_monotonic_ms() < until,
            "leak: {:?} vs {:?}",
            actual,
            expected
        );
        yield_();
    }
}

#[allow(unused_unsafe)]
fn spawn(flags: u64) -> isize {
    let mut args = [0u64; 11];
    let pid = PID as i32;
    args[0] = flags;
    if flags != THREAD {
        args[4] = 17;
    }
    if flags != 0 {
        static mut STACK: [u128; 512] = [0; 512];
        args[5] = unsafe { core::ptr::addr_of_mut!(STACK) as u64 };
        args[6] = 8192;
    }
    args[8] = &pid as *const i32 as u64;
    args[9] = 1;
    syscall(
        435,
        [args.as_ptr() as usize, core::mem::size_of_val(&args), 0, 0],
    )
}

fn prlimit(new: usize, old: usize) {
    assert_eq!(syscall(261, [0, 7, new, old]), 0);
}

#[no_mangle]
pub fn main() -> i32 {
    let base = counts();
    println!("probe baseline {:?}", base);
    assert_eq!(base, [2, 1, 1, 3, 1, 0]);
    let mut limit = [0usize; 2];
    prlimit(0, limit.as_mut_ptr() as usize);
    let low = [4, limit[1]];
    for _ in 0..32 {
        for flags in [0, VM, THREAD] {
            for site in 1..=if flags == THREAD { 2 } else { 3 } {
                assert_eq!(probe(0, site), 0);
                assert_eq!(spawn(flags), -12);
                assert_eq!(syscall(260, [PID, 0, 1, 0]), -10);
                assert_eq!(syscall(130, [PID, 0, 0, 0]), -3);
                check(base);
            }
        }
        let mut fds = [-1; 2];
        for site in [4, 5] {
            assert_eq!(probe(0, site), 0);
            assert_eq!(pipe(&mut fds), -12);
            assert_eq!(fds, [-1; 2]);
            check(base);
        }
        prlimit(low.as_ptr() as usize, 0);
        assert_eq!(pipe(&mut fds), -24);
        assert_eq!(fds, [-1; 2]);
        check(base);
        prlimit(limit.as_ptr() as usize, 0);
        assert_eq!(pipe(&mut fds), 0);
        assert_eq!(fds, [3, 4]);
        for fd in fds {
            assert_eq!(close(fd as usize), 0);
        }
        let pid = spawn(0);
        if pid == 0 {
            assert_eq!(probe(0, 1), -1);
            exit(42);
        }
        assert_eq!(pid, PID as isize);
        let mut status = 0;
        assert_eq!(waitpid(PID, &mut status), pid);
        assert_eq!(status, 42);
        check(base);
    }
    assert!(probe(7, 0) > 128);
    println!("process-probe-rollback-ok");
    0
}
