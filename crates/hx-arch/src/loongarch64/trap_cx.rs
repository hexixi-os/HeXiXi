use crate::traits::{impl_trap_frame_ops, TrapFrameOps};

/// LoongArch64 trap frame saved/restored by `loongarch64/trap.S`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapContext {
    pub x: [usize; 32],
    pub status: usize,
    pub sepc: usize,
    pub kernel_satp: usize,
    pub kernel_sp: usize,
    pub trap_handler: usize,
    pub f: [usize; 32],
    pub fcsr: usize,
    pub fcc: usize,
}

// The LoongArch exception entry uses these exact slot offsets before Rust can run.
const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(TrapContext, status) == 32 * 8);
    assert!(offset_of!(TrapContext, sepc) == 33 * 8);
    assert!(offset_of!(TrapContext, kernel_sp) == 35 * 8);
    assert!(offset_of!(TrapContext, trap_handler) == 36 * 8);
    assert!(offset_of!(TrapContext, f) == 37 * 8);
    assert!(offset_of!(TrapContext, fcsr) == 69 * 8);
    assert!(offset_of!(TrapContext, fcc) == 70 * 8);
};

impl TrapFrameOps for TrapContext {
    impl_trap_frame_ops!(sp: 3, ra: 1, tp: 2, fp: 22, a0: 4, syscall: 11);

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
            f: [0; 32],
            fcsr: 0,
            fcc: 0,
        };
        cx.set_sp(sp);
        cx
    }
}
