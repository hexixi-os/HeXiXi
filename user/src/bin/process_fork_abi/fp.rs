//! Use an FP scratch register across the trap itself. Keep the entire
//! write/syscall/read sequence in one asm block so Rust cannot reuse it.
use super::{check_child, syscall};
use core::{
    arch::asm,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

static HANDLED: AtomicBool = AtomicBool::new(false);
use user_lib::{exec, exit, getpid};

const CHILD: usize = 0x7ff8_0000_0000_0ace;
const PARENT: usize = 0x3ff0_0000_0000_0123;

fn trap(id: usize, arg: usize, second: usize, pattern: usize) -> isize {
    let result: isize;
    let observed: usize;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!(
            "fmv.d.x ft0, {input}", "ecall", "fmv.x.d {output}, ft0",
            input = in(reg) pattern, output = lateout(reg) observed,
            in("a7") id, inlateout("a0") arg => result, in("a1") second,
            in("a2") 0usize, in("a3") 0usize, in("a4") 0usize, out("ft0") _,
        );
        #[cfg(target_arch = "loongarch64")]
        asm!(
            "movgr2fr.d $f0, {input}", "syscall 0", "movfr2gr.d {output}, $f0",
            input = in(reg) pattern, output = lateout(reg) observed,
            in("$a7") id, inlateout("$a0") arg => result, in("$a1") second,
            in("$a2") 0usize, in("$a3") 0usize, in("$a4") 0usize,
        );
    }
    assert_eq!(observed, pattern);
    result
}

// Only the first yield follows an FP write. The other yields exercise
// unchanged FP state across context switches and check fcsr as well as ft0.
#[cfg(target_arch = "riscv64")]
fn clean_switch(pattern: usize, flags: usize) {
    let observed: usize;
    let observed_flags: usize;
    unsafe {
        asm!(
            "fmv.d.x ft0, {value}",
            "csrrw t0, fcsr, {flags}",
            "li t1, 64",
            "2:",
            "ecall",
            "addi t1, t1, -1",
            "bnez t1, 2b",
            "csrrw {observed_flags}, fcsr, t0",
            "fmv.x.d {observed}, ft0",
            value = in(reg) pattern, flags = in(reg) flags,
            observed = lateout(reg) observed, observed_flags = lateout(reg) observed_flags,
            in("a7") 124usize, inlateout("a0") 0usize => _,
            out("t0") _, out("t1") _, out("ft0") _,
        );
    }
    assert_eq!((observed, observed_flags), (pattern, flags));
}

extern "C" fn overwrite(_: usize) {
    assert_eq!(trap(124, 0, 0, CHILD), 0);
    HANDLED.store(true, Ordering::Release);
}

#[cfg(target_arch = "riscv64")]
fn check_illegal_instruction() {
    extern "C" fn caught(signo: usize) {
        exit(if signo == 4 { 0 } else { 99 });
    }
    let pid = user_lib::fork();
    if pid == 0 {
        let action = [caught as *const () as usize, 0, 0];
        assert_eq!(syscall(134, [4, action.as_ptr() as usize, 0, 8]), 0);
        // A genuine illegal instruction before first FP use must still
        // raise SIGILL, not loop forever or advance the PC.
        unsafe { asm!(".word 0"); }
        exit(97);
    }
    check_child(pid);
}

pub(super) fn run() {
    #[cfg(target_arch = "riscv64")]
    check_illegal_instruction();
    let child = trap(220, 17, 0, PARENT);
    let pattern = if child == 0 { CHILD } else { PARENT };
    #[cfg(target_arch = "riscv64")]
    clean_switch(pattern, if child == 0 { 1 } else { 2 });
    for i in 0..64 {
        assert_eq!(trap(124, 0, 0, pattern + i), 0);
    }
    if child == 0 {
        let path = "/process_fork_abi\0";
        let argv = [path.as_ptr(), b"fp-new-image\0".as_ptr(), ptr::null()];
        exec(path, &argv);
        exit(98);
    }
    check_child(child);
    let action = [overwrite as *const () as usize, 0, 0];
    let mut old = [0usize; 3];
    assert_eq!(
        syscall(
            134,
            [10, action.as_ptr() as usize, old.as_mut_ptr() as usize, 8]
        ),
        0
    );
    assert_eq!(trap(129, getpid() as usize, 10, PARENT), 0);
    assert!(HANDLED.load(Ordering::Acquire));
    assert_eq!(syscall(134, [10, old.as_ptr() as usize, 0, 8]), 0);
    println!("fp-fork-switch-signal-ok");
}

pub(super) fn new_image() {
    // This no_std startup uses only integer operations before reaching main.
    let value: usize;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("fmv.x.d {}, ft0", out(reg) value);
        #[cfg(target_arch = "loongarch64")]
        asm!("movfr2gr.d {}, $f0", out(reg) value);
    }
    assert_eq!(value, 0);
    println!("fp-exec-reset-ok");
}
