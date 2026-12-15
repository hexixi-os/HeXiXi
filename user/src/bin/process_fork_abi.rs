#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;
extern crate alloc;

#[path = "process_fork_abi/fp.rs"]
mod fp;

#[path = "process_fork_abi/shared_vm.rs"]
mod shared_vm;

#[path = "process_fork_abi/vfork.rs"]
mod vfork;

#[path = "process_fork_abi/exec.rs"]
mod exec_handoff;

#[path = "process_fork_abi/fs_context.rs"]
mod fs_context;

#[path = "process_fork_abi/sighand.rs"]
mod sighand;

#[path = "process_fork_abi/wait_events.rs"]
mod wait_events;

#[path = "process_fork_abi/wait_usage.rs"]
mod wait_usage;

#[path = "process_fork_abi/wait_reap.rs"]
mod wait_reap;

#[path = "process_fork_abi/clone_exit.rs"]
mod clone_exit;

use core::{arch::asm, ptr};
use core::sync::atomic::{AtomicU32, Ordering};
use user_lib::{close, exit, fork, get_monotonic_ms, getpid, thread_create, waitpid, waittid, write, yield_};

const READY: u32 = 1;
const PROCEED: u32 = 2;
const WORKER_DONE: u32 = 3;
const STATE_TIMEOUT_MS: isize = 3000;
const PRIVATE_FD: usize = 61;
static STATE: AtomicU32 = AtomicU32::new(0);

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

const STACK_SIZE: usize = 4 * 4096;
#[repr(align(16))]
struct Stacks([u8; 2 * STACK_SIZE]);
static mut STACKS: Stacks = Stacks([0; 2 * STACK_SIZE]);

fn stack_base(slot: usize) -> usize {
    unsafe { ptr::addr_of_mut!(STACKS.0) as usize + slot * STACK_SIZE }
}

fn spawn(flags: usize, stack: usize, entry: extern "C" fn(usize) -> !, arg: usize) -> isize {
    spawn_on_stack(220, flags, stack_base(stack) + STACK_SIZE, entry, arg)
}

fn spawn_clone3(args: &mut [u64; 11], stack: usize, entry: extern "C" fn(usize) -> !, arg: usize) -> isize {
    args[5] = stack_base(stack) as u64;
    args[6] = STACK_SIZE as u64;
    spawn_on_stack(435, args.as_ptr() as usize, core::mem::size_of_val(args), entry, arg)
}

fn spawn_on_stack(id: usize, first: usize, second: usize, entry: extern "C" fn(usize) -> !, arg: usize) -> isize {
    let tid;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", "bnez a0, 2f", "mv a0, a5", "jalr a6", "2:", in("a7") id,
            inlateout("a0") first => tid, in("a1") second, in("a2") 0usize, in("a3") 0usize,
            in("a4") 0usize, in("a5") arg, in("a6") entry);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", "bnez $a0, 2f", "move $a0, $a5", "jirl $ra, $a6, 0", "2:", in("$a7") id,
            inlateout("$a0") first => tid, in("$a1") second, in("$a2") 0usize, in("$a3") 0usize,
            in("$a4") 0usize, in("$a5") arg, in("$a6") entry);
    }
    tid
}

fn thread_pointer() -> usize {
    let pointer;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("mv {}, tp", out(reg) pointer);
        #[cfg(target_arch = "loongarch64")]
        asm!("move {}, $tp", out(reg) pointer);
    }
    pointer
}

fn open(path: &str, flags: usize) -> isize {
    syscall(56, [(-100isize) as usize, path.as_ptr() as usize, flags, 0])
}

fn fd_flags(fd: usize) -> isize {
    syscall(25, [fd, 1, 0, 0])
}

fn assert_one_thread() {
    assert_eq!(syscall(178, [0; 4]), getpid());
    let dir = open("/proc/self/task\0", 0o200000);
    assert!(dir >= 0);
    let mut bytes = [0u8; 128];
    let mut count = 0;
    loop {
        let n = syscall(61, [dir as usize, bytes.as_mut_ptr() as usize, bytes.len(), 0]);
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        let mut offset = 0;
        while offset < n as usize {
            let len = u16::from_ne_bytes([bytes[offset + 16], bytes[offset + 17]]) as usize;
            assert!(len >= 20 && offset + len <= n as usize);
            if bytes[offset + 19] != b'.' {
                count += 1;
            }
            offset += len;
        }
    }
    assert_eq!(count, 1, "only the calling thread can survive in the child");
    assert_eq!(close(dir as usize), 0);
}

fn wait_state(value: u32) {
    let end = get_monotonic_ms() + STATE_TIMEOUT_MS;
    while STATE.load(Ordering::Acquire) != value {
        assert!(get_monotonic_ms() < end, "thread handshake timed out");
        yield_();
    }
}

fn check_child(pid: isize) {
    assert!(pid > 0);
    let mut status = -1;
    assert_eq!(waitpid(pid as usize, &mut status), pid);
    assert_eq!(status, 0);
}

fn clone3(args: &[u64; 11]) -> isize {
    syscall(435, [args.as_ptr() as usize, core::mem::size_of_val(args), 0, 0])
}

extern "C" fn worker(fd: usize) -> ! {
    assert_ne!(syscall(178, [0; 4]), getpid());
    assert_eq!(syscall(436, [PRIVATE_FD, PRIVATE_FD, 2, 0]), 0); // UNSHARE
    assert_eq!(syscall(24, [fd, PRIVATE_FD, 0, 0]), PRIVATE_FD as isize);
    STATE.store(READY, Ordering::Release);
    wait_state(PROCEED);

    const PARENT_SENTINEL: i32 = -77;
    const CHILD_SENTINEL: i32 = -88;
    const TLS: usize = 0x4a11_5000;
    let mut parent_tid = PARENT_SENTINEL;
    let mut child_tid = CHILD_SENTINEL;
    let exact_pid = 23456i32;
    let mut args = [0u64; 11];
    args[0] = 0x80000 | 0x100000 | 0x1000000; // SETTLS | PARENT_SETTID | CHILD_SETTID
    args[2] = &mut child_tid as *mut i32 as u64;
    args[3] = 1; // misaligned parent address, fault before child publication
    args[4] = 17; // SIGCHLD
    args[7] = TLS as u64;
    args[8] = &exact_pid as *const i32 as u64;
    args[9] = 1;
    assert_eq!(clone3(&args), -14);
    assert_eq!(syscall(260, [usize::MAX, 0, 1, 0]), -10); // wait4(-1, ..., WNOHANG): ECHILD

    args[3] = &mut parent_tid as *mut i32 as u64;
    let child = clone3(&args);
    if child == 0 {
        assert_eq!(thread_pointer(), TLS);
        assert_eq!(getpid(), exact_pid as isize);
        assert_eq!(parent_tid, PARENT_SENTINEL, "parent copyout broke CoW");
        assert_eq!(child_tid, exact_pid);
        assert_one_thread();
        assert_eq!(fd_flags(PRIVATE_FD), 0, "child inherited leader's table instead of caller's");
        assert_eq!(close(PRIVATE_FD), 0);
        exit(0);
    }
    assert_eq!(child, exact_pid as isize, "rollback did not free the requested PID");
    assert_eq!(parent_tid, exact_pid);
    assert_eq!(child_tid, CHILD_SENTINEL, "child copyout broke CoW");
    check_child(child);
    assert_eq!(fd_flags(PRIVATE_FD), 0);
    assert_eq!(close(PRIVATE_FD), 0);
    STATE.store(WORKER_DONE, Ordering::Release);
    exit(0);
}

fn check_sparse_stack() {
    // Probe well below the current frame, still inside the 1 MiB image
    // stack. A first read must fault in a zero page, then fork must COW it.
    const PAGE: usize = 4096;
    let mut resident = 0u8;
    let addr = (&resident as *const u8 as usize & !(PAGE - 1)) - 128 * PAGE;
    let vec = &mut resident as *mut u8 as usize;
    assert_eq!(syscall(232, [addr, PAGE, vec, 0]), 0);
    assert_eq!(resident, 0);
    assert_eq!(syscall(215, [addr, PAGE, 0, 0]), -22); // munmap
    assert_eq!(syscall6(222, [addr, PAGE, 3, 0x32, usize::MAX, 0]), -22); // MAP_FIXED
    assert_eq!(syscall6(222, [addr, PAGE, 3, 0x100022, usize::MAX, 0]), -17); // NOREPLACE
    assert_eq!(syscall6(216, [addr, PAGE, PAGE, 0, 0, 0]), -22); // mremap source
    let other = syscall6(222, [0, PAGE, 3, 0x22, usize::MAX, 0]);
    assert!(other > 0);
    assert_eq!(syscall6(216, [other as usize, PAGE, PAGE, 3, addr, 0]), -22); // fixed target
    assert_eq!(syscall(215, [other as usize, PAGE, 0, 0]), 0);
    assert_eq!(syscall(226, [addr, PAGE, 1, 0]), 0);
    assert_eq!(unsafe { ptr::read_volatile(addr as *const u8) }, 0);
    assert_eq!(syscall(226, [addr, PAGE, 3, 0]), 0);
    unsafe { ptr::write_volatile(addr as *mut u8, 42) };
    assert_eq!(syscall(232, [addr, PAGE, vec, 0]), 0);
    assert_eq!(resident, 1);
    let child = fork();
    if child == 0 {
        assert_eq!(unsafe { ptr::read_volatile(addr as *const u8) }, 42);
        unsafe { ptr::write_volatile(addr as *mut u8, 99) };
        exit(0);
    }
    check_child(child);
    assert_eq!(unsafe { ptr::read_volatile(addr as *const u8) }, 42);
    println!("image-stack-demand-cow-ok");
}

#[no_mangle]
fn main(_argc: usize, args: &[&str]) -> i32 {
    if getpid() == 0 {
        wait_reap::run_as_init();
        return 0;
    }
    if args.get(1) == Some(&"stack-pages") {
        assert_eq!(args.len(), 9);
        assert_eq!(args[2], "");
        for arg in &args[3..8] {
            assert_eq!(arg.len(), 4094);
            assert!(arg.bytes().all(|c| c == b'x'));
        }
        assert_eq!(args[8], "last");
        return 0;
    }
    if args.get(1) == Some(&"fp-new-image") {
        fp::new_image();
        return 0;
    }
    if args.get(1) == Some(&"clone-new-image") {
        clone_exit::new_image();
    }
    if args.get(1) == Some(&"wait-usage-exec") {
        wait_usage::check_new_image();
    }
    if args.get(1) == Some(&"sighand-exec") {
        sighand::check_new_image();
        return 0;
    }
    if args.get(1) == Some(&"fs-context-exec") {
        fs_context::check_new_image();
        return 0;
    }
    if args.get(1) == Some(&"shared-vm-exec") {
        shared_vm::check_new_image();
        return 0;
    }
    if args.get(1) == Some(&"vfork-exec") {
        vfork::check_new_image();
        return 0;
    }
    if args.get(1) == Some(&"exec-adopt-tgid") {
        exec_handoff::check_new_image(args);
        return 0;
    }
    if matches!(args.get(1).copied(), Some("exec-blocked" | "exec-vfork-sibling" | "exec-shared-files" | "exec-contended" | "exec-race" | "exec-kill")) {
        exec_handoff::check_convergence(args);
        return 0;
    }
    check_sparse_stack();
    fp::run();
    clone_exit::run();
    let fd = open("/dev/null\0", 0);
    assert!(fd >= 0);
    let tid = thread_create(worker as *const () as usize, fd as usize);
    assert!(tid > 0);
    wait_state(READY);
    let child = fork();
    if child == 0 {
        assert_one_thread();
        assert_eq!(fd_flags(fd as usize), 0);
        assert_eq!(fd_flags(PRIVATE_FD), -9, "child inherited sibling's table");
        STATE.store(0, Ordering::Release);
        exit(0);
    }
    check_child(child);
    assert_eq!(STATE.load(Ordering::Acquire), READY);
    STATE.store(PROCEED, Ordering::Release);
    assert_eq!(waittid(tid as usize), 0);
    assert_eq!(STATE.load(Ordering::Acquire), WORKER_DONE);
    // Emit both results from the joined caller and check the write. Do not
    // silently lose a worker println while still passing the join assertion.
    let marker = b"fork-nonleader-abi-ok\nfork-leader-with-sibling-abi-ok\n";
    assert_eq!(write(1, marker), marker.len() as isize);
    assert_eq!(fd_flags(PRIVATE_FD), -9);
    assert_eq!(close(fd as usize), 0);
    fs_context::run();
    sighand::run();
    shared_vm::run();
    vfork::run();
    exec_handoff::run();
    wait_events::run();
    wait_usage::run();
    wait_reap::run();
    0
}
