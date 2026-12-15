.altmacro
.macro SAVE_GP n
    sd x\n, \n*8(sp)
.endm
.macro LOAD_GP n
    ld x\n, \n*8(sp)
.endm
.macro SAVE_FP n
    # Pinned LLVM loses +d when assembling global_asm under release LTO.
    # fsd fN, offset(sp), S-type STORE-FP, funct3=011
    .insn s 0x27, 3, f\n, (38+\n)*8(sp)
.endm
.macro LOAD_FP n
    # fld fN, offset(sp), I-type LOAD-FP, funct3=011
    .insn i 0x07, 3, f\n, sp, (38+\n)*8
.endm
    .section .text.trampoline
    .globl __alltraps
    .globl __restore
    .align 2
__alltraps:
    csrrw sp, sscratch, sp
    # now sp->*TrapContext in user space, sscratch->user stack
    # save other general purpose registers
    sd x1, 1*8(sp)
    # skip sp(x2), we will save it later
    sd x3, 3*8(sp)
    # save tp(x4) —— pthread 需要每个线程有自己的线程指针
    sd x4, 4*8(sp)
    # save x5~x31
    .set n, 5
    .rept 27
        SAVE_GP %n
        .set n, n+1
    .endr
    # we can use t0/t1/t2 freely, because they have been saved in TrapContext
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    # read user stack from sscratch and save it in TrapContext
    csrr t2, sscratch
    sd t2, 2*8(sp)
    # FS=Off: this image has not used FP. Its frame is still zero.
    li t1, 0x6000
    and t1, t0, t1
    beqz t1, .Lfp_saved
    .set n, 0
    .rept 32
        SAVE_FP %n
        .set n, n+1
    .endr
    csrr t2, 0x003
    sd t2, 70*8(sp)
.Lfp_saved:
    # load kernel_satp into t0
    ld t0, 34*8(sp)
    # load trap_handler into t1
    ld t1, 36*8(sp)
    # Restore the kernel hart ID after saving the user TLS pointer.
    ld tp, 37*8(sp)
    # move to kernel_sp
    ld sp, 35*8(sp)
    # switch to kernel space
    csrw satp, t0
    sfence.vma
    # jump to trap_handler
    jr t1

__restore:
    # a0: *TrapContext in user space(Constant); a1: user space token
    # switch to user space
    csrw satp, a1
    sfence.vma
    csrw sscratch, a0
    mv sp, a0
    # now sp points to TrapContext in user space, start restoring based on it
    # restore sstatus/sepc
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    csrw sstatus, t0
    csrw sepc, t1
    # When FS=Off, hardware forbids any access to the previous task's
    # registers. The first access traps and retries after a full reload.
    li t2, 0x6000
    and t2, t0, t2
    beqz t2, .Lfp_restored
    .set n, 0
    .rept 32
        LOAD_FP %n
        .set n, n+1
    .endr
    ld t2, 70*8(sp)
    csrw 0x003, t2
.Lfp_restored:
    # restore general purpose registers except x0/sp/tp
    ld x1, 1*8(sp)
    ld x3, 3*8(sp)
    .set n, 5
    .rept 27
        LOAD_GP %n
        .set n, n+1
    .endr
    ld x4, 4*8(sp)
    # back to user stack
    ld sp, 2*8(sp)
    sret
