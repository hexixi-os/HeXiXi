.attribute arch, "rv64imafdc"
.altmacro
.equ SSTATUS_FS_SHIFT, 13
.equ SSTATUS_FS_MASK, 3 << SSTATUS_FS_SHIFT
.macro SAVE_GP n
    sd x\n, \n*8(sp)
.endm
.macro LOAD_GP n
    ld x\n, \n*8(sp)
.endm
.macro SAVE_FP n
    fsd f\n, (37+\n)*8(sp)
.endm
.macro LOAD_FP n
    fld f\n, (37+\n)*8(sp)
.endm
    .section .text.trap
    .globl __alltraps
    .globl __restore
    .align 2
__alltraps:
    csrrw sp, sscratch, sp
    # sp points into the shared kernel direct map; sscratch holds the user stack.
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
    # The temporary registers have been saved in TrapContext.
    csrr t0, sstatus
    csrr t1, sepc
    sd t1, 33*8(sp)
    li t2, SSTATUS_FS_MASK
    and t3, t0, t2
    bne t3, t2, .Lsave_status
    # Dirty user FP state must reach the frame before another thread can run.
    .set n, 0
    .rept 32
        SAVE_FP %n
        .set n, n+1
    .endr
    csrr t2, fcsr
    sd t2, 69*8(sp)
    # The low bit is set in Dirty (11). Clear it to record Clean (10).
    li t2, 1 << SSTATUS_FS_SHIFT
    xor t0, t0, t2
.Lsave_status:
    sd t0, 32*8(sp)
    # read user stack from sscratch and save it in TrapContext
    csrr t2, sscratch
    sd t2, 2*8(sp)
    # load trap_handler into t1
    ld t1, 35*8(sp)
    # Restore the kernel hart ID after saving the user TLS pointer.
    ld tp, 36*8(sp)
    # move to kernel_sp
    ld sp, 34*8(sp)
    # jump to trap_handler
    jr t1

__restore:
    # a0 points to the trap frame in the shared kernel direct map.
    csrw sscratch, a0
    mv sp, a0
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    li t2, SSTATUS_FS_MASK
    and t3, t0, t2
    beqz t3, .Lrestore_status
    # A different task or signal frame may supply the FP state on any return.
    # Enable FP for the loads if the live FS is Off.
    csrr t3, sstatus
    and t3, t3, t2
    bnez t3, .Lrestore_fp
    csrs sstatus, t2
.Lrestore_fp:
    .set n, 0
    .rept 32
        LOAD_FP %n
        .set n, n+1
    .endr
    ld t2, 69*8(sp)
    csrw fcsr, t2
.Lrestore_status:
    # FP loads and fcsr writes dirty FS. Restore the saved status after them.
    csrw sstatus, t0
    csrw sepc, t1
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
