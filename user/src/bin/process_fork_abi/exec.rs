//! Narrow de-thread case: the nonleader is the only live member at exec.
use super::{assert_one_thread, check_child, fd_flags, open, syscall};
use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};
use user_lib::{close, exec, exit, fork, get_monotonic_ms, getpid, yield_};

const ELF: &str = "/process_fork_abi\0";
const LEADER_FD: usize = 55;
const SURVIVES: usize = 61;
const CLOEXEC: usize = 62;
const STACK_SIZE: usize = 4 * 4096;
static READY: AtomicBool = AtomicBool::new(false);
#[repr(align(16))]
struct Stack([u8; STACK_SIZE]);
static mut STACK: Stack = Stack([0; STACK_SIZE]);

fn spawn(mode: usize) -> isize {
    const FLAGS: usize = 0x10000 | 0x100 | 0x200 | 0x800; // THREAD | VM | FS | SIGHAND
    let tid;
    unsafe {
        let top = ptr::addr_of_mut!(STACK.0) as usize + STACK_SIZE;
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", "bnez a0, 2f", "mv a0, a5", "jalr a6", "2:", in("a7") 220usize,
            inlateout("a0") FLAGS => tid, in("a1") top, in("a2") 0usize, in("a3") 0usize,
            in("a4") 0usize, in("a5") mode, in("a6") worker as extern "C" fn(usize) -> !);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", "bnez $a0, 2f", "move $a0, $a5", "jirl $ra, $a6, 0", "2:", in("$a7") 220usize,
            inlateout("$a0") FLAGS => tid, in("$a1") top, in("$a2") 0usize, in("$a3") 0usize,
            in("$a4") 0usize, in("$a5") mode, in("$a6") worker as extern "C" fn(usize) -> !);
    }
    tid
}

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

fn until_ready(mut op: impl FnMut() -> isize) -> isize {
    let deadline = get_monotonic_ms() + 4000;
    loop {
        let result = op();
        if result != -16 {
            // The old leader can still be switching out.
            return result;
        }
        assert!(
            get_monotonic_ms() < deadline,
            "retired leader still blocks exec"
        );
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
        exec(ELF, &argv),
        -16,
        "must not replace a sibling's live address space yet"
    );
    assert_eq!(fd_flags(CLOEXEC), 1);
    READY.store(true, Ordering::Release);

    assert_eq!(
        until_ready(|| exec("/bad-exec-image\0", &argv)),
        -8,
        "bad ELF is reversible"
    );
    assert_eq!(getpid(), pid as isize);
    assert_eq!(syscall(178, [0; 4]), old_tid as isize);
    assert_eq!(syscall(131, [pid, old_tid, 0, 0]), 0);
    assert_eq!(fd_flags(CLOEXEC), 1, "failed exec closed the caller's fd");
    println!("exec-prepare-rollback-abi-ok");
    let ret = until_ready(|| {
        if mode == 0 {
            exec(ELF, &argv)
        } else {
            exec_at(&argv)
        }
    });
    panic!("exec after leader exit returned {}", ret);
}

pub(super) fn run() {
    for mode in 0..2 {
        let pid = fork();
        if pid == 0 {
            let fd = open("/dev/null\0", 0);
            assert!(fd >= 0);
            assert_eq!(
                syscall(24, [fd as usize, LEADER_FD, 0, 0]),
                LEADER_FD as isize
            );
            assert!(spawn(mode) > 0);
            let deadline = get_monotonic_ms() + 4000;
            while !READY.load(Ordering::Acquire) {
                assert!(get_monotonic_ms() < deadline, "nonleader did not start");
                yield_();
            }
            assert_eq!(fd_flags(LEADER_FD), 0);
            assert_eq!(fd_flags(SURVIVES), -9);
            exit(0); // Only the original leader exits; the parent must not observe a zombie yet.
        }
        check_child(pid);
    }
    println!("exec-tgid-handoff-abi-ok");
}

pub(super) fn check_new_image(args: &[&str]) {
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
    println!("exec-new-leader-abi-ok");
}
