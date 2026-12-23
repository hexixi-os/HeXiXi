//! Exercise the raw vfork ABI without relying on libc's shared-stack wrapper.
use super::{check_child, syscall};
use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};
use user_lib::{
    close, exec, exit, fork, get_monotonic_ms, pipe, read, thread_create, waitpid, waittid, write,
    yield_,
};

const ELF: &str = "/process_fork_abi\0";
const VFORK_VM: usize = 0x4000 | 0x100;
const SIGCHLD: usize = 17;
const SIGUSR1: usize = 10;
const STACK_SIZE: usize = 4 * 4096;
const EXEC_READ_FD: usize = 75;
const SHARED: u32 = 0x43af_f021;

#[repr(align(16))]
struct Stack([u8; STACK_SIZE]);
static mut STACK: Stack = Stack([0; STACK_SIZE]);
static PHASE: AtomicU32 = AtomicU32::new(0);
static RETURNED: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
static HANDLED: AtomicBool = AtomicBool::new(false);
static PIPE_TO_EXEC: AtomicUsize = AtomicUsize::new(0);
static CANCEL_READY: AtomicUsize = AtomicUsize::new(0);
static CANCEL_GATE: AtomicUsize = AtomicUsize::new(0);
static CANCEL_ACK: AtomicUsize = AtomicUsize::new(0);

fn stack_base() -> usize {
    unsafe { ptr::addr_of_mut!(STACK.0) as usize }
}

fn spawn(id: usize, first: usize, second: usize, switch_sp: usize, mode: usize) -> isize {
    let ret;
    unsafe {
        // The zero-stack clone variant initially returns on the parent's stack.
        // Branch without spilling, then switch away before entering Rust.
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", "bnez a0, 2f", "beqz a4, 3f", "mv sp, a4", "3:",
            "mv a0, a5", "jalr a6", "2:", in("a7") id, inlateout("a0") first => ret,
            in("a1") second, in("a2") 0usize, in("a3") 0usize, in("a4") switch_sp,
            in("a5") mode, in("a6") child as extern "C" fn(usize) -> !);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", "bnez $a0, 2f", "beqz $a4, 3f", "move $sp, $a4", "3:",
            "move $a0, $a5", "jirl $ra, $a6, 0", "2:", in("$a7") id, inlateout("$a0") first => ret,
            in("$a1") second, in("$a2") 0usize, in("$a3") 0usize, in("$a4") switch_sp,
            in("$a5") mode, in("$a6") child as extern "C" fn(usize) -> !);
    }
    ret
}

fn raw(mode: usize) -> isize {
    spawn(220, VFORK_VM | SIGCHLD, 0, stack_base() + STACK_SIZE, mode)
}

fn clone3(args: &[u64; 11]) -> isize {
    spawn(
        435,
        args.as_ptr() as usize,
        core::mem::size_of_val(args),
        0,
        1,
    )
}

fn spin_until(mut test: impl FnMut() -> bool) {
    let deadline = get_monotonic_ms() + 4000;
    while !test() {
        assert!(get_monotonic_ms() < deadline, "vfork handshake timed out");
        yield_();
    }
}

fn make_pipe() -> [usize; 2] {
    let mut fds = [-1; 2];
    assert_eq!(pipe(&mut fds), 0);
    [fds[0] as usize, fds[1] as usize]
}

fn recv(fd: usize, value: u8) {
    let mut data = [0; 1];
    assert_eq!(read(fd, &mut data), 1);
    assert_eq!(data[0], value);
}

extern "C" fn child(mode: usize) -> ! {
    let local = 0u8;
    assert!((stack_base()..stack_base() + STACK_SIZE).contains(&(&local as *const u8 as usize)));
    if mode == 2 {
        PHASE.store(SHARED, Ordering::Release);
        assert_eq!(write(CANCEL_READY.load(Ordering::Acquire), b"r"), 1);
        recv(CANCEL_GATE.load(Ordering::Acquire), b'g');
        assert_eq!(PHASE.load(Ordering::Acquire), SHARED);
        assert_eq!(write(CANCEL_ACK.load(Ordering::Acquire), b"a"), 1);
        exit(0);
    }
    if mode == 3 {
        PHASE.store(SHARED, Ordering::Release);
        exit(0);
    }
    let argv = [ELF.as_ptr(), b"vfork-exec\0".as_ptr(), ptr::null()];
    assert_eq!(exec("/nonexistent-vfork-exec\0", &argv), -2);
    PHASE.store(1, Ordering::Release);
    spin_until(|| RELEASE.load(Ordering::Acquire));
    PHASE.store(2, Ordering::Release);
    if mode == 0 {
        exit(0);
    }
    panic!("vfork child exec returned {}", exec(ELF, &argv));
}

extern "C" fn caught_usr1(_: usize) {
    HANDLED.store(true, Ordering::Release);
}

fn witness(signal_tid: usize) {
    // Failed exec must leave the caller asleep; another user thread must run.
    spin_until(|| PHASE.load(Ordering::Acquire) == 1 || RETURNED.load(Ordering::Acquire));
    if signal_tid != 0 {
        assert_eq!(syscall(131, [signal_tid, signal_tid, SIGUSR1, 0]), 0);
    }
    let end = get_monotonic_ms() + 25;
    while get_monotonic_ms() < end {
        assert!(
            !RETURNED.load(Ordering::Acquire),
            "vfork returned before child release"
        );
        assert!(
            !HANDLED.load(Ordering::Acquire),
            "caught signal interrupted vfork"
        );
        yield_();
    }
    RELEASE.store(true, Ordering::Release);
}

extern "C" fn witness_thread(signal_tid: usize) -> ! {
    witness(signal_tid);
    exit(0);
}

fn reset() {
    PHASE.store(0, Ordering::Release);
    RETURNED.store(false, Ordering::Release);
    RELEASE.store(false, Ordering::Release);
    HANDLED.store(false, Ordering::Release);
}

extern "C" fn clone3_caller(_: usize) -> ! {
    let mut args = [0u64; 11];
    args[0] = (VFORK_VM | 0x100000) as u64; // bad PARENT_SETTID must never start child
    args[3] = 1;
    args[4] = SIGCHLD as u64;
    args[5] = stack_base() as u64;
    args[6] = STACK_SIZE as u64;
    assert_eq!(clone3(&args), -14);
    assert_eq!(syscall(260, [usize::MAX, 0, 1, 0]), -10);
    args[0] = VFORK_VM as u64;
    let pid = clone3(&args);
    RETURNED.store(true, Ordering::Release);
    assert!(pid > 0, "clone3 vfork rejected: {}", pid);
    assert_eq!(PHASE.load(Ordering::Acquire), 2);
    // The new program can't exit until the caller returns from clone3.
    assert_eq!(write(PIPE_TO_EXEC.load(Ordering::Acquire), b"e"), 1);
    check_child(pid);
    println!("vfork-exec-caller-abi-ok");
    exit(0);
}

fn cancellation() {
    let [gate_rx, gate_tx] = make_pipe();
    let [ready_rx, ready_tx] = make_pipe();
    let [ack_rx, ack_tx] = make_pipe();
    CANCEL_GATE.store(gate_rx, Ordering::Relaxed);
    CANCEL_READY.store(ready_tx, Ordering::Relaxed);
    CANCEL_ACK.store(ack_tx, Ordering::Relaxed);
    let caller = fork();
    if caller == 0 {
        panic!("cancelled vfork returned {}", raw(2));
    }
    assert!(caller > 0);
    recv(ready_rx, b'r');
    assert_eq!(syscall(129, [caller as usize, 9, 0, 0]), 0);
    let mut exit_status = 0;
    assert_eq!(waitpid(caller as usize, &mut exit_status), caller);
    assert_eq!(exit_status, -9);
    assert_eq!(write(gate_tx, b"g"), 1);
    recv(ack_rx, b'a'); // Borrowing child survived the caller's fatal cancellation.
    for fd in [gate_rx, gate_tx, ready_rx, ready_tx, ack_rx, ack_tx] {
        assert_eq!(close(fd), 0);
    }
    println!("vfork-kill-caller-abi-ok");
}

pub(super) fn run() {
    reset();
    let act = [caught_usr1 as *const () as usize, 0, 0]; // handler, flags, mask
    let mut orig = [0usize; 3];
    assert_eq!(
        syscall(
            134,
            [
                SIGUSR1,
                act.as_ptr() as usize,
                orig.as_mut_ptr() as usize,
                8
            ]
        ),
        0
    );
    let witness_tid = thread_create(
        witness_thread as *const () as usize,
        user_lib::getpid() as usize,
    );
    assert!(witness_tid > 0);
    let pid = raw(0);
    RETURNED.store(true, Ordering::Release);
    assert!(pid > 0, "raw vfork rejected: {}", pid);
    assert_eq!(
        PHASE.load(Ordering::Acquire),
        2,
        "raw vfork returned before child release"
    );
    assert!(HANDLED.load(Ordering::Acquire));
    assert_eq!(syscall(134, [SIGUSR1, orig.as_ptr() as usize, 0, 8]), 0);
    check_child(pid);
    assert_eq!(waittid(witness_tid as usize), 0);
    println!("vfork-exit-caller-abi-ok");

    reset();
    let [rx, tx] = make_pipe();
    assert_eq!(syscall(24, [rx, EXEC_READ_FD, 0, 0]), EXEC_READ_FD as isize);
    assert_eq!(close(rx), 0);
    PIPE_TO_EXEC.store(tx, Ordering::Release);
    let caller_tid = thread_create(clone3_caller as *const () as usize, 0);
    assert!(caller_tid > 0);
    witness(0);
    assert_eq!(waittid(caller_tid as usize), 0);
    assert_eq!(close(tx), 0);
    assert_eq!(close(EXEC_READ_FD), 0);
    cancellation();

    // Fast exits can race the caller's transition into park on another hart.
    for _ in 0..12 {
        PHASE.store(0, Ordering::Release);
        let pid = raw(3);
        assert_eq!(PHASE.load(Ordering::Acquire), SHARED);
        check_child(pid);
    }
    PHASE.store(0, Ordering::Release);
    let pid = spawn(220, 0x4000 | SIGCHLD, 0, stack_base() + STACK_SIZE, 3);
    check_child(pid);
    assert_eq!(
        PHASE.load(Ordering::Acquire),
        0,
        "CLONE_VFORK alone is still CoW"
    );
    println!("vfork-fast-exit-abi-ok");
}

pub(super) fn check_new_image() {
    assert_eq!(PHASE.load(Ordering::Acquire), 0);
    recv(EXEC_READ_FD, b'e');
    println!("vfork-new-image-abi-ok");
}
