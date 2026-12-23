#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".section .text.entry, \"ax\"",
    ".globl _start",
    "_start:",
    "mv a2, a1",
    "mv a1, a0",
    "mv a0, sp",
    "tail check_entry",
);

#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".section .text.entry, \"ax\"",
    ".globl _start",
    "_start:",
    "move $a2, $a1",
    "move $a1, $a0",
    "move $a0, $sp",
    "b check_entry",
);

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".text",
    ".attribute arch, \"rv64imafdc\"",
    ".globl check_clone_context",
    "check_clone_context:",
    "li t0, 0x3ff0000000000000",
    "fmv.d.x ft0, t0",
    "csrwi fcsr, 1",
    "mv a2, a1", // Shared result word.
    "mv a1, a0", // Exact child stack pointer.
    "li a0, 0x10f00", // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD.
    "li a7, 220",
    "ecall",
    "bltz a0, 5f",
    "beqz a0, 2f",
    "1:",
    "lw a0, (a2)",
    "bnez a0, 3f",
    "li a7, 124",
    "ecall",
    "j 1b",
    "2:",
    "li t0, 1",
    "bne sp, a1, 4f",
    "li t0, 3",
    "li t1, 0x3ff0000000000000",
    "fmv.x.d t2, ft0",
    "bne t1, t2, 4f",
    "csrr t1, fcsr",
    "li t2, 1",
    "bne t1, t2, 4f",
    "li t0, 2",
    "4:",
    "fmv.d.x ft0, zero",
    "csrwi fcsr, 2",
    "fence rw, w",
    "sw t0, (a2)",
    "li a0, 0",
    "li a7, 93",
    "ecall",
    "unimp",
    "3:",
    "li t1, 0x3ff0000000000000",
    "fmv.x.d t2, ft0",
    "bne t1, t2, 6f",
    "csrr t1, fcsr",
    "li t2, 1",
    "beq t1, t2, 5f",
    "6:",
    "li a0, 4",
    "5:",
    "csrwi fcsr, 0",
    "ret",
);

const PROGRAM: &[u8] = b"./exec_entry\0";
const ARG: &[u8] = b"entry-arg\0";

unsafe fn check_arg(stack: *const usize, index: usize, expected: &[u8]) {
    let arg = stack.add(1 + index).read() as *const u8;
    assert_eq!(core::slice::from_raw_parts(arg, expected.len()), expected);
}

unsafe fn syscall(number: usize, first: usize, second: usize, third: usize) -> usize {
    syscall5(number, first, second, third, 0, 0)
}

unsafe fn syscall5(
    number: usize, mut first: usize, second: usize, third: usize, fourth: usize, fifth: usize,
) -> usize {
    #[cfg(target_arch = "riscv64")]
    asm!("ecall", in("a7") number, inout("a0") first, in("a1") second, in("a2") third,
         in("a3") fourth, in("a4") fifth);
    #[cfg(target_arch = "loongarch64")]
    asm!("syscall 0", in("$a7") number, inout("$a0") first, in("$a1") second, in("$a2") third,
         in("$a3") fourth, in("$a4") fifth);
    first
}

fn exit(code: usize) -> ! {
    unsafe { syscall(94, code, 0, 0) };
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(2)
}

#[no_mangle]
unsafe extern "C" fn check_entry(stack: *const usize, a0: usize, a1: usize) -> ! {
    assert_eq!((a0, a1), (0, 0));
    assert_eq!(stack as usize % 16, 0);
    let argc = stack.read();
    if argc == 3 {
        // The embedded runner started this probe in place of BusyBox.
        check_arg(stack, 0, b"busybox\0");
        check_arg(stack, 1, b"sh\0");
        check_arg(stack, 2, b"basic_testcode.sh\0");
        let argv = [PROGRAM.as_ptr(), ARG.as_ptr(), core::ptr::null()];
        let empty = b"\0".as_ptr() as usize;
        let exec_by_fd = |fd| syscall5(281, fd, empty, argv.as_ptr() as usize, 0, 0x1000);
        if exec_by_fd(usize::MAX) as isize != -9 {
            let message = b"execveat AT_EMPTY_PATH did not return EBADF\n";
            syscall(64, 1, message.as_ptr() as usize, message.len());
            exit(3);
        }
        let fd = syscall(56, (-100isize) as usize, PROGRAM.as_ptr() as usize, 0x280000);
        assert!(fd as isize >= 0); // O_PATH | O_CLOEXEC
        exec_by_fd(fd);
        exit(3);
    }
    assert_eq!(argc, 2);
    check_arg(stack, 0, PROGRAM);
    check_arg(stack, 1, ARG);
    assert_eq!(stack.add(3).read(), 0);
    assert_eq!(stack.add(4).read(), 0);

    #[cfg(target_arch = "riscv64")]
    {
        #[repr(C, align(16))]
        struct Stack([u8; 64]);
        extern "C" {
            fn check_clone_context(stack: *const u8, result: *mut u32) -> isize;
        }
        let stack = Stack([0; 64]);
        let mut result = 0;
        let context = check_clone_context(stack.0.as_ptr().add(56), &mut result);
        if context != 2 {
            let message = match context {
                1 => &b"child stack pointer changed\n"[..],
                3 => &b"child did not inherit FP registers or fcsr\n"[..],
                4 => &b"parent FP registers or fcsr changed across yield\n"[..],
                _ => &b"clone failed\n"[..],
            };
            syscall(64, 1, message.as_ptr() as usize, message.len());
            exit(4);
        }
    }

    let output = b"exec-entry-test-ok\n";
    syscall(64, 1, output.as_ptr() as usize, output.len());
    exit(0)
}
