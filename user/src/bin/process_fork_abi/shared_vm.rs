//! Independent TGIDs sharing an address space are not Linux threads.
use super::{check_child, syscall};
use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering},
};
use user_lib::{exec, exit, get_monotonic_ms, getpid, yield_};

const CLONE_VM: usize = 0x100;
const PARENT_SETTID: usize = 0x100000;
const SIGCHLD: usize = 17;
const PAGE: usize = 4096;
const STACK_SIZE: usize = 4 * PAGE;
const VALUE: u32 = 0x6500_aba5;
const ELF: &str = "/process_fork_abi\0";

#[repr(align(16))]
struct Stack([u8; STACK_SIZE]);
static mut STACK: Stack = Stack([0; STACK_SIZE]);
static STATE: AtomicU32 = AtomicU32::new(0);
static PARENT: AtomicUsize = AtomicUsize::new(0);
static HEAP: AtomicUsize = AtomicUsize::new(0);
static MAPPING: AtomicUsize = AtomicUsize::new(0);
static SHM: AtomicUsize = AtomicUsize::new(0);

fn stack_base() -> usize {
    unsafe { ptr::addr_of_mut!(STACK.0) as usize }
}

// No Rust epilogue runs in the child: the kernel changes its SP before return.
fn spawn(id: usize, first: usize, second: usize, ptid: usize, mode: usize) -> isize {
    let ret;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", "bnez a0, 2f", "mv a0, a5", "jalr a6", "2:",
            in("a7") id, inlateout("a0") first => ret, in("a1") second,
            in("a2") ptid, in("a3") 0usize, in("a4") 0usize, in("a5") mode,
            in("a6") child as extern "C" fn(usize) -> !);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", "bnez $a0, 2f", "move $a0, $a5", "jirl $ra, $a6, 0", "2:",
            in("$a7") id, inlateout("$a0") first => ret, in("$a1") second,
            in("$a2") ptid, in("$a3") 0usize, in("$a4") 0usize, in("$a5") mode,
            in("$a6") child as extern "C" fn(usize) -> !);
    }
    ret
}

fn mmap() -> usize {
    let ret: isize;
    unsafe {
        // mmap(NULL, PAGE, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0).
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") 222usize, inlateout("a0") 0usize => ret, in("a1") PAGE,
            in("a2") 3usize, in("a3") 0x22usize, in("a4") usize::MAX, in("a5") 0usize);
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") 222usize, inlateout("$a0") 0usize => ret, in("$a1") PAGE,
            in("$a2") 3usize, in("$a3") 0x22usize, in("$a4") usize::MAX, in("$a5") 0usize);
    }
    assert!(ret > 0);
    ret as usize
}

fn spin_until(mut test: impl FnMut() -> bool) {
    let deadline = get_monotonic_ms() + 4000;
    while !test() {
        assert!(
            get_monotonic_ms() < deadline,
            "shared-VM handshake timed out"
        );
        yield_();
    }
}

fn futex(op: usize) -> isize {
    syscall(98, [&STATE as *const _ as usize, op | 128, 1, 0])
}

fn shm_attachments(id: usize) -> usize {
    let mut stat = [0u64; 14]; // Linux LP64 shmid_ds; shm_nattch at byte 88.
    assert_eq!(syscall(195, [id, 2, stat.as_mut_ptr() as usize, 0]), 0); // IPC_STAT
    stat[11] as usize
}

extern "C" fn child(mode: usize) -> ! {
    let stack_local = 1u8;
    let address = &stack_local as *const u8 as usize;
    assert!((stack_base()..stack_base() + STACK_SIZE).contains(&address));
    let pid = getpid();
    assert!(pid > 0);
    assert_ne!(pid as usize, PARENT.load(Ordering::Acquire));
    assert_eq!(syscall(178, [0; 4]), pid); // TID == new TGID
    if mode == 0 {
        let shm = SHM.load(Ordering::Acquire) as *mut u32;
        assert_eq!(unsafe { ptr::read_volatile(shm) }, VALUE);
        unsafe { ptr::write_volatile(shm, !VALUE) };
        let heap = HEAP.load(Ordering::Acquire);
        assert_eq!(syscall(214, [heap + PAGE, 0, 0, 0]), (heap + PAGE) as isize);
        let mapping = mmap();
        unsafe { ptr::write_volatile(mapping as *mut u32, VALUE) };
        MAPPING.store(mapping, Ordering::Relaxed);
        STATE.store(1, Ordering::Release);
        assert_eq!(
            futex(0),
            0,
            "private futex belongs to the shared Mm, not the TGID"
        );
        spin_until(|| STATE.load(Ordering::Acquire) == 2);
        assert_eq!(unsafe { ptr::read_volatile(mapping as *const u32) }, !VALUE);
        exit(0);
    }

    let argv = [ELF.as_ptr(), b"shared-vm-exec\0".as_ptr(), ptr::null()];
    assert_eq!(exec("/nonexistent-shared-vm-exec\0", &argv), -2);
    assert_eq!(STATE.load(Ordering::Acquire), 2);
    STATE.store(3, Ordering::Release);
    panic!("shared-VM exec returned {}", exec(ELF, &argv));
}

fn clone3(args: &[u64; 11], mode: usize) -> isize {
    spawn(
        435,
        args.as_ptr() as usize,
        core::mem::size_of_val(args),
        0,
        mode,
    )
}

pub(super) fn run() {
    PARENT.store(getpid() as usize, Ordering::Release);
    let heap = syscall(214, [0; 4]);
    assert!(heap > 0);
    HEAP.store(heap as usize, Ordering::Release);
    let shmid = syscall(194, [0, PAGE, 0o600, 0]); // IPC_PRIVATE
    assert!(shmid >= 0);
    let shmid = shmid as usize;
    let shm = syscall(196, [shmid, 0, 0, 0]);
    assert!(shm > 0);
    let shm = shm as *mut u32;
    unsafe { ptr::write_volatile(shm, VALUE) };
    SHM.store(shm as usize, Ordering::Release);
    assert_eq!(syscall(195, [shmid, 0, 0, 0]), 0); // IPC_RMID, delete after last detach
    assert_eq!(shm_attachments(shmid), 1);

    let mut args = [0u64; 11];
    args[0] = (CLONE_VM | PARENT_SETTID) as u64;
    args[4] = SIGCHLD as u64;
    assert_eq!(clone3(&args, 0), -22, "shared clone3 requires a stack");
    args[5] = stack_base() as u64;
    args[6] = STACK_SIZE as u64;
    args[3] = 1; // Bad parent TID pointer after trap allocation; must not publish a child.
    let exact_pid = 23457i32;
    args[8] = &exact_pid as *const i32 as u64;
    args[9] = 1;
    for _ in 0..64 {
        assert_eq!(
            clone3(&args, 0),
            -14,
            "shared clone3 must roll back TID and trap allocation"
        );
    }
    assert_eq!(syscall(260, [usize::MAX, 0, 1, 0]), -10); // wait4(-1, ..., WNOHANG)

    let pid = spawn(220, CLONE_VM, stack_base() + STACK_SIZE, 0, 0);
    assert!(pid > 0, "independent raw CLONE_VM rejected: {}", pid);
    spin_until(|| STATE.load(Ordering::Acquire) == 1);
    assert_eq!(shm_attachments(shmid), 1, "a shared Mm only attaches once");
    assert_eq!(unsafe { ptr::read_volatile(shm) }, !VALUE);
    let mapping = MAPPING.load(Ordering::Relaxed) as *mut u32;
    assert_eq!(unsafe { ptr::read_volatile(mapping) }, VALUE);
    assert_eq!(syscall(214, [0; 4]), heap + PAGE as isize);
    unsafe { ptr::write_volatile(mapping, !VALUE) };
    spin_until(|| futex(1) == 1);
    STATE.store(2, Ordering::Release);
    assert_eq!(syscall(260, [pid as usize, 0, 1, 0]), -10); // no SIGCHLD: not a normal child
    let mut status = -1i32;
    assert_eq!(
        syscall(
            260,
            [
                pid as usize,
                &mut status as *mut i32 as usize,
                0x8000_0000,
                0
            ]
        ),
        pid
    );
    assert_eq!(status, 0);
    assert_eq!(shm_attachments(shmid), 1);
    assert_eq!(unsafe { ptr::read_volatile(mapping) }, !VALUE);
    println!("shared-vm-exit-abi-ok");

    let mut parent_tid = -1i32;
    args[3] = &mut parent_tid as *mut i32 as u64;
    let pid = clone3(&args, 1);
    assert_eq!(pid, exact_pid as isize);
    assert_eq!(parent_tid, exact_pid);
    check_child(pid);
    assert_eq!(STATE.load(Ordering::Acquire), 3);
    assert_eq!(shm_attachments(shmid), 1);
    assert_eq!(unsafe { ptr::read_volatile(shm) }, !VALUE);
    assert_eq!(syscall(197, [shm as usize, 0, 0, 0]), 0);
    let mut stat = [0u64; 14];
    assert_eq!(syscall(195, [shmid, 2, stat.as_mut_ptr() as usize, 0]), -22);
    assert_eq!(unsafe { ptr::read_volatile(mapping) }, !VALUE);
    assert_eq!(syscall(214, [0; 4]), heap + PAGE as isize);
    assert_eq!(syscall(215, [mapping as usize, PAGE, 0, 0]), 0);
    assert_eq!(syscall(214, [heap as usize, 0, 0, 0]), heap);
    println!("shared-vm-parent-survives-exec-abi-ok");
}

pub(super) fn check_new_image() {
    assert_eq!(
        STATE.load(Ordering::Acquire),
        0,
        "exec kept the shared image"
    );
    assert_eq!(syscall(178, [0; 4]), getpid());
    println!("shared-vm-new-image-abi-ok");
}
