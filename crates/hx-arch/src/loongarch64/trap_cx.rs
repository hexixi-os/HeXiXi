use crate::traits::TrapFrameOps;

pub const REG_RA: usize = 1;
pub const REG_TP: usize = 2;
pub const REG_SP: usize = 3;
pub const REG_A0: usize = 4;
pub const REG_SYSCALL: usize = 11;
pub const REG_FP: usize = 22;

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

impl TrapContext {
    #[inline]
    pub fn app_init_context(
        entry: usize,
        sp: usize,
        kernel_satp: usize,
        kernel_sp: usize,
        trap_handler: usize,
    ) -> Self {
        Self::new_user(entry, sp, kernel_satp, kernel_sp, trap_handler)
    }
}

impl TrapFrameOps for TrapContext {
    #[inline]
    fn pc(&self) -> usize {
        self.sepc
    }

    #[inline]
    fn set_pc(&mut self, pc: usize) {
        self.sepc = pc;
    }

    #[inline]
    fn sp(&self) -> usize {
        self.x[REG_SP]
    }

    #[inline]
    fn set_sp(&mut self, sp: usize) {
        self.x[REG_SP] = sp;
    }

    #[inline]
    fn ra(&self) -> usize {
        self.x[REG_RA]
    }

    #[inline]
    fn set_ra(&mut self, ra: usize) {
        self.x[REG_RA] = ra;
    }

    #[inline]
    fn fp(&self) -> usize {
        self.x[REG_FP]
    }

    #[inline]
    fn tls(&self) -> usize {
        self.x[REG_TP]
    }

    #[inline]
    fn set_tls(&mut self, tp: usize) {
        self.x[REG_TP] = tp;
    }

    #[inline]
    fn syscall_id(&self) -> usize {
        self.x[REG_SYSCALL]
    }

    #[inline]
    fn syscall_args(&self) -> [usize; 6] {
        [
            self.x[REG_A0],
            self.x[REG_A0 + 1],
            self.x[REG_A0 + 2],
            self.x[REG_A0 + 3],
            self.x[REG_A0 + 4],
            self.x[REG_A0 + 5],
        ]
    }

    #[inline]
    fn set_syscall_args(&mut self, args: &[usize; 6]) {
        self.x[REG_A0..REG_A0 + 6].copy_from_slice(args);
    }

    #[inline]
    fn set_return_value(&mut self, ret: usize) {
        self.x[REG_A0] = ret;
    }

    #[inline]
    fn set_arg(&mut self, index: usize, value: usize) {
        debug_assert!(index < 6);
        self.x[REG_A0 + index] = value;
    }

    #[inline]
    fn set_kernel_sp(&mut self, kernel_sp: usize) {
        self.kernel_sp = kernel_sp;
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
            f: [0; 32],
            fcsr: 0,
            fcc: 0,
        };
        cx.set_sp(sp);
        cx
    }
}
