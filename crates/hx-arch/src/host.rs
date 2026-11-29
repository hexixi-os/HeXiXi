//! Host compilation stub so `cargo test -p hx-arch` can compile and exercise
//! architecture-independent codecs, boot parsing, and trait signatures on the host.

use crate::boot::BootInfo;
use crate::codec::{
    rv64_decode_mcontext, rv64_decode_pte, rv64_encode_dir, rv64_encode_mcontext, rv64_encode_pte,
    rv64_root_to_token, rv64_token_to_root, RV64_FRAME_SIZE, RV64_MINSIGSTKSZ, RV64_PA_BITS,
    RV64_SIGRETURN_TRAMPOLINE,
};
use crate::traits::{
    ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame, ArchUserAccess, KernelRegions,
    KernelSectionBounds, TrapCause, TrapFrameOps, MAX_CPUS,
};
use hx_abi::SysResult;
use hx_mm_types::{PhysAddr, PhysPageNum, PteFlags, VirtAddr};

pub struct CurrentArch;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapContext {
    pub x: [usize; 32],
    pub status: usize,
    pub sepc: usize,
    pub kernel_satp: usize,
    pub kernel_sp: usize,
    pub trap_handler: usize,
}

impl TrapContext {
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
    fn pc(&self) -> usize {
        self.sepc
    }
    fn set_pc(&mut self, pc: usize) {
        self.sepc = pc;
    }
    fn sp(&self) -> usize {
        self.x[2]
    }
    fn set_sp(&mut self, sp: usize) {
        self.x[2] = sp;
    }
    fn ra(&self) -> usize {
        self.x[1]
    }
    fn set_ra(&mut self, ra: usize) {
        self.x[1] = ra;
    }
    fn fp(&self) -> usize {
        self.x[8]
    }
    fn tls(&self) -> usize {
        self.x[4]
    }
    fn set_tls(&mut self, tp: usize) {
        self.x[4] = tp;
    }
    fn syscall_id(&self) -> usize {
        self.x[17]
    }
    fn syscall_args(&self) -> [usize; 6] {
        [
            self.x[10], self.x[11], self.x[12], self.x[13], self.x[14], self.x[15],
        ]
    }
    fn set_syscall_args(&mut self, args: &[usize; 6]) {
        self.x[10..16].copy_from_slice(args);
    }
    fn set_return_value(&mut self, ret: usize) {
        self.x[10] = ret;
    }
    fn set_arg(&mut self, index: usize, value: usize) {
        self.x[10 + index] = value;
    }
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
            status: 0,
            sepc: entry,
            kernel_satp: kernel_token,
            kernel_sp,
            trap_handler: trap_entry,
        };
        cx.set_sp(sp);
        cx
    }
}

impl ArchSignalFrame for CurrentArch {
    type Context = TrapContext;

    const MINSIGSTKSZ: usize = RV64_MINSIGSTKSZ;
    const FRAME_SIZE: usize = RV64_FRAME_SIZE;
    const SIGRETURN_TRAMPOLINE: &'static [u8] = &RV64_SIGRETURN_TRAMPOLINE;

    fn encode_mcontext(tf: &Self::Context, dst: &mut [u8]) {
        rv64_encode_mcontext(tf.sepc, &tf.x, dst);
    }

    fn decode_mcontext(src: &[u8], tf: &mut Self::Context) -> SysResult<()> {
        rv64_decode_mcontext(src, &mut tf.sepc, &mut tf.x)
    }
}

impl ArchCpu for CurrentArch {
    const NAME: &'static str = "host";
    const ELF_MACHINE: u16 = 0;
    const MAX_CPUS: usize = MAX_CPUS;
    const OFFICIAL_BASIC_INTERPRETER: &'static str = "";
    const CLONE_CHILD_TID_FIRST: bool = false;

    fn cpu_id() -> usize {
        0
    }
    fn irq_enabled() -> bool {
        false
    }
    fn irq_disable() -> bool {
        false
    }
    fn irq_restore(_was_enabled: bool) {}
    fn wait_for_interrupt() {}
    fn send_ipi(_cpu_mask: usize) {}
    fn boot_secondary_cpus(_: usize, _: usize, _: fn(usize) -> !) {}
    fn shutdown() -> ! {
        unreachable!("host stub shutdown")
    }
    fn shutdown_with_status(_: bool) -> ! {
        unreachable!("host stub shutdown")
    }
}

impl ArchMmu for CurrentArch {
    const PA_BITS: usize = RV64_PA_BITS;
    const PAGE_LEVELS: usize = 3;
    const RAM_BASE: usize = 0;
    const DEFAULT_MEMORY_END: usize = 0;
    const NEEDS_TRAMPOLINE: bool = false;
    const FLUSH_TLB_ON_DROP: bool = false;

    fn phys_to_virt(pa: PhysAddr) -> VirtAddr {
        VirtAddr::new_raw(pa.0)
    }
    fn kernel_virt_to_phys(va: usize) -> PhysAddr {
        PhysAddr::from_masked(va, Self::PA_BITS)
    }
    fn mmio_phys_to_virt(pa: PhysAddr, _size: usize) -> VirtAddr {
        VirtAddr::new_raw(pa.0)
    }
    fn encode_pte(ppn: PhysPageNum, flags: PteFlags, is_leaf: bool) -> usize {
        if is_leaf {
            rv64_encode_pte(ppn.0, flags, false)
        } else {
            rv64_encode_dir(ppn.0)
        }
    }
    fn decode_pte(raw: usize) -> (PhysPageNum, PteFlags) {
        rv64_decode_pte(raw)
    }
    fn root_to_token(root_ppn: PhysPageNum) -> usize {
        rv64_root_to_token(root_ppn.0)
    }
    fn token_to_root(token: usize) -> PhysPageNum {
        PhysPageNum(rv64_token_to_root(token))
    }
    fn activate_table(_root_ppn: PhysPageNum) {}
    fn flush_tlb_local(_va: Option<VirtAddr>) {}
    fn flush_tlb_all(_va: Option<VirtAddr>) {}
    fn fence_icache() {}
    fn trampoline_paddr() -> Option<PhysAddr> {
        None
    }
    fn kernel_regions(_ram_end: usize) -> KernelRegions {
        KernelRegions::empty()
    }
    fn kernel_section_bounds() -> Option<KernelSectionBounds> {
        None
    }
}

impl ArchUserAccess for CurrentArch {
    unsafe fn copy_from_user_raw(src_phys: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy(src_phys, dst, len);
    }
    unsafe fn copy_to_user_raw(src: *const u8, dst_phys: *mut u8, len: usize) {
        core::ptr::copy(src, dst_phys, len);
    }
    unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy(src, dst, len);
    }
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize) {
        dst_phys.write_bytes(0, len);
    }
    unsafe fn load_user_u8(src_phys: *const u8) -> u8 {
        src_phys.read()
    }
    unsafe fn store_user_u8(dst_phys: *mut u8, val: u8) {
        dst_phys.write(val);
    }
    unsafe fn load_user_u16(src_phys: *const u16) -> u16 {
        src_phys.read()
    }
    unsafe fn store_user_u16(dst_phys: *mut u16, val: u16) {
        dst_phys.write(val);
    }
    unsafe fn load_user_u32(src_phys: *const u32) -> u32 {
        src_phys.read()
    }
    unsafe fn store_user_u32(dst_phys: *mut u32, val: u32) {
        dst_phys.write(val);
    }
    unsafe fn load_user_i32(src_phys: *const i32) -> i32 {
        src_phys.read()
    }
    unsafe fn store_user_i32(dst_phys: *mut i32, val: i32) {
        dst_phys.write(val);
    }
    unsafe fn load_user_u64(src_phys: *const u64) -> u64 {
        src_phys.read()
    }
    unsafe fn store_user_u64(dst_phys: *mut u64, val: u64) {
        dst_phys.write(val);
    }
    unsafe fn load_user_i64(src_phys: *const i64) -> i64 {
        src_phys.read()
    }
    unsafe fn store_user_i64(dst_phys: *mut i64, val: i64) {
        dst_phys.write(val);
    }
    unsafe fn load_user_usize(src_phys: *const usize) -> usize {
        src_phys.read()
    }
    unsafe fn store_user_usize(dst_phys: *mut usize, val: usize) {
        dst_phys.write(val);
    }
}

impl ArchIrqController for CurrentArch {
    fn init_boot_cpu() {}
    fn init_secondary_cpu(_cpu_id: usize) {}
    fn enable_irq(_irq: u32) {}
    fn disable_irq(_irq: u32) {}
    fn claim_irq() -> Option<u32> {
        None
    }
    fn complete_irq(_irq: u32) {}
}

pub fn boot_info() -> BootInfo {
    BootInfo::default()
}
pub fn console_putchar(_ch: usize) {}
pub fn console_getchar() -> usize {
    usize::MAX
}
pub fn read_ticks() -> usize {
    0
}
pub fn timer_frequency() -> usize {
    1_000_000
}
pub fn set_timer_frequency(_freq: usize) {}
pub fn set_timer(_deadline: usize) {}
pub fn enable_timer_interrupt() {}
pub fn frame_pointer() -> usize {
    0
}
pub fn write_panic_message(_w: &mut dyn core::fmt::Write, _info: &core::panic::PanicInfo) {}
pub fn install_kernel_trap(_handler: usize) {}
pub fn trap_info() -> (TrapCause, usize, usize) {
    (TrapCause::Unknown(0), 0, 0)
}
pub unsafe fn return_to_user(_: *mut TrapContext, _: usize, _: usize, _: fn()) -> ! {
    unreachable!("host stub return_to_user")
}
pub fn mmio_address(pa: usize) -> usize {
    pa
}
pub fn mark_cpu_online(_cpu: usize) {}
pub fn online_hart_mask() -> usize {
    1
}
pub fn next_hart() -> usize {
    0
}
