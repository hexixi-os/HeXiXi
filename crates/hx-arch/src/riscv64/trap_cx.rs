use crate::traits::{impl_trap_frame_ops, TrapFrameOps};

const SSTATUS_FS_MASK: usize = 0b11 << 13;
const SSTATUS_FS_CLEAN: usize = 0b10 << 13;

/// RISC-V64 trap frame saved/restored by `riscv64/trap.S`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapContext {
    pub x: [usize; 32],
    pub status: usize,
    pub sepc: usize,
    pub kernel_sp: usize,
    pub trap_handler: usize,
    pub kernel_hart: usize,
    pub f: [usize; 32],
    pub fcsr: usize,
}

impl TrapFrameOps for TrapContext {
    impl_trap_frame_ops!(sp: 2, ra: 1, tp: 4, fp: 8, a0: 10, syscall: 17);

    fn new_user(
        entry: usize,
        sp: usize,
        _kernel_token: usize,
        kernel_sp: usize,
        trap_entry: usize,
    ) -> Self {
        let mut cx = Self {
            x: [0; 32],
            status: (super::user_status() & !SSTATUS_FS_MASK) | SSTATUS_FS_CLEAN,
            sepc: entry,
            kernel_sp,
            trap_handler: trap_entry,
            kernel_hart: 0,
            f: [0; 32],
            fcsr: 0,
        };
        cx.set_sp(sp);
        cx
    }
}
