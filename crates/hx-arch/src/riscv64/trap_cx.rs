use crate::traits::{impl_trap_frame_ops, TrapFrameOps};

/// RISC-V64 trap frame saved/restored by `riscv64/trap.S`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapContext {
    pub x: [usize; 32],
    pub status: usize,
    pub sepc: usize,
    pub kernel_satp: usize,
    pub kernel_sp: usize,
    pub trap_handler: usize,
    pub kernel_hart: usize,
    pub f: [usize; 32],
    pub fcsr: usize,
}

// trap.S uses slots 38..=69 for f0..f31 and slot 70 for fcsr.
const _: () = assert!(core::mem::size_of::<TrapContext>() == 71 * 8);

impl TrapFrameOps for TrapContext {
    impl_trap_frame_ops!(sp: 2, ra: 1, tp: 4, fp: 8, a0: 10, syscall: 17);

    fn retry_disabled_extension(&mut self) -> bool {
        // RV64 reports disabled FP as IllegalInstruction. Retry at the
        // original PC once with the initialized register image. A genuine
        // illegal instruction will trap again with FS enabled and get SIGILL.
        if self.status & (3 << 13) != 0 {
            return false;
        }
        self.status |= 1 << 13;
        true
    }

    fn new_user(
        entry: usize,
        sp: usize,
        kernel_token: usize,
        kernel_sp: usize,
        trap_entry: usize,
    ) -> Self {
        let mut cx = Self {
            x: [0; 32],
            status: super::user_status(),
            sepc: entry,
            kernel_satp: kernel_token,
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
