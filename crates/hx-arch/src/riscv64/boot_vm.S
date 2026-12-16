    # Keep this offset in sync with linker-qemu.ld and the RV64 direct map.
    .equ KERNEL_OFFSET, 0xffffffc000000000
    .equ KERNEL_ROOT_SLOT, (KERNEL_OFFSET >> 30) & 511
    .section .text.boot_vm
    .align 2
    .globl __rv64_enter_high_half
__rv64_enter_high_half:
    # PC-relative addresses still refer to the physical image.
    lla t0, .Lboot_root
    srli t0, t0, 12
    li t1, 8 << 60
    or t0, t0, t1
    csrw satp, t0
    sfence.vma
    li t0, KERNEL_OFFSET
    add sp, sp, t0
    add ra, ra, t0
    ret

    .section .data.boot_vm, "aw"
    .balign 4096
.Lboot_root:
    # Sv39 1 GiB leaves with V/R/W/X/A/D. Keep the low boot PC mapped
    # and cover the boot stack, allocator and DTB through the high alias.
    .zero 2 * 8
    .dword (0x80000000 >> 2) | 0xcf
    .zero (KERNEL_ROOT_SLOT + 2 - 3) * 8
    .dword (0x80000000 >> 2) | 0xcf
    .dword (0xc0000000 >> 2) | 0xcf
    .zero (512 - KERNEL_ROOT_SLOT - 4) * 8
