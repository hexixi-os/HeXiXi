use super::ProcessControlBlock;
use crate::config::{KERNEL_STACK_SIZE, PAGE_SIZE, TRAMPOLINE, USER_STACK_SIZE};
#[cfg(not(target_arch = "riscv64"))]
use crate::config::TRAP_CONTEXT_BASE;
#[cfg(target_arch = "riscv64")]
use crate::mm::{frame_alloc, FrameTracker};
use crate::mm::{MapPermission, MemorySet, PhysPageNum, VirtAddr, KERNEL_SPACE};
use crate::sync::IrqSpinLock;
use alloc::{
    collections::BTreeSet,
    sync::{Arc, Weak},
    vec::Vec,
};
use lazy_static::*;

pub struct RecycleAllocator {
    current: usize,
    recycled: Vec<usize>,
}

impl RecycleAllocator {
    pub fn new() -> Self {
        RecycleAllocator {
            current: 0,
            recycled: Vec::new(),
        }
    }
    pub fn alloc(&mut self) -> usize {
        if let Some(id) = self.recycled.pop() {
            id
        } else {
            self.current += 1;
            self.current - 1
        }
    }
    pub fn dealloc(&mut self, id: usize) {
        assert!(id < self.current);
        assert!(
            !self.recycled.iter().any(|i| *i == id),
            "id {} has been deallocated!",
            id
        );
        self.recycled.push(id);
    }
}

struct PidAllocator {
    sequential: RecycleAllocator,
    reserved: BTreeSet<usize>,
}

lazy_static! {
    static ref PID_ALLOCATOR: IrqSpinLock<PidAllocator> = IrqSpinLock::new_leveled(PidAllocator {
        sequential: RecycleAllocator::new(),
        reserved: BTreeSet::new(),
    }, 6, "PID allocator");
    static ref KSTACK_ALLOCATOR: IrqSpinLock<RecycleAllocator> =
        IrqSpinLock::new_leveled(RecycleAllocator::new(), 6, "Kernel stack allocator");
}

pub const IDLE_PID: usize = 0;

#[cfg(feature = "process_probe")]
pub(super) fn live_ids() -> usize {
    let ids = PID_ALLOCATOR.lock();
    ids.sequential.current - ids.sequential.recycled.len()
        + ids.reserved.range(ids.sequential.current..).count()
}
#[cfg(feature = "process_probe")]
pub(super) fn live_stacks() -> usize {
    // The current ProcessMemory branch has no live kernel-stack recycler;
    // the probe reports the single init task stack as its stable baseline.
    1
}


pub struct PidHandle(pub usize);

pub fn pid_alloc() -> PidHandle {
    let mut ids = PID_ALLOCATOR.lock();
    loop {
        let pid = ids.sequential.alloc();
        if !ids.reserved.contains(&pid) {
            return PidHandle(pid);
        }
    }
}

pub(crate) fn pid_alloc_exact(pid: usize) -> hx_abi::SysResult<PidHandle> {
    let mut ids = PID_ALLOCATOR.lock();
    if pid >= ids.sequential.current {
        if !ids.reserved.insert(pid) {
            return Err(hx_abi::Errno::EEXIST);
        }
    } else {
        let available = ids.sequential.recycled.iter().position(|&id| id == pid)
            .ok_or(hx_abi::Errno::EEXIST)?;
        ids.sequential.recycled.swap_remove(available);
    }
    Ok(PidHandle(pid))
}

impl Drop for PidHandle {
    fn drop(&mut self) {
        let mut ids = PID_ALLOCATOR.lock();
        ids.reserved.remove(&self.0);
        if self.0 < ids.sequential.current {
            ids.sequential.dealloc(self.0);
        }
    }
}

/// Return (bottom, top) of a kernel stack in kernel space.
pub fn kernel_stack_position(kstack_id: usize) -> (usize, usize) {
    let top = TRAMPOLINE - kstack_id * (KERNEL_STACK_SIZE + PAGE_SIZE);
    let bottom = top - KERNEL_STACK_SIZE;
    (bottom, top)
}

pub struct KernelStack(pub usize);

pub fn kstack_alloc() -> KernelStack {
    try_kstack_alloc().expect("out of kernel stack frames")
}

pub(super) fn try_kstack_alloc() -> Option<KernelStack> {
    let kstack_id = KSTACK_ALLOCATOR.lock().alloc();
    #[cfg(target_arch = "riscv64")]
    if kstack_id >= (1 << 30) / (KERNEL_STACK_SIZE + PAGE_SIZE) {
        // User roots share the pinned top Sv39 slot for the stack arena.
        KSTACK_ALLOCATOR.lock().dealloc(kstack_id);
        return None;
    }
    let (kstack_bottom, kstack_top) = kernel_stack_position(kstack_id);
    #[cfg(feature = "process_probe")]
    if super::probe::fail(super::probe::STACK) {
        KSTACK_ALLOCATOR.lock().dealloc(kstack_id);
        return None;
    }
    let mapped = KERNEL_SPACE.lock().try_insert_framed_area(
        kstack_bottom.into(),
        kstack_top.into(),
        MapPermission::R | MapPermission::W,
    );
    if mapped {
        // Harts may have cached an invalid translation before this stack existed.
        #[cfg(feature = "smp")]
        crate::arch::flush_tlb();
        Some(KernelStack(kstack_id))
    } else {
        KSTACK_ALLOCATOR.lock().dealloc(kstack_id);
        None
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let (kernel_stack_bottom, _) = kernel_stack_position(self.0);
        let kernel_stack_bottom_va: VirtAddr = kernel_stack_bottom.into();
        KERNEL_SPACE
            .lock()
            .remove_area_with_start_vpn(kernel_stack_bottom_va.into());
        KSTACK_ALLOCATOR.lock().dealloc(self.0);
    }
}

impl KernelStack {
    pub fn get_top(&self) -> usize {
        let (_, kernel_stack_top) = kernel_stack_position(self.0);
        kernel_stack_top
    }
}

#[cfg(not(target_arch = "riscv64"))]
lazy_static::lazy_static! {
    static ref SHARED_TRAP_FREE: crate::sync::IrqSpinLock<alloc::vec::Vec<usize>> =
        crate::sync::IrqSpinLock::new(alloc::vec::Vec::new());
}

#[cfg(not(target_arch = "riscv64"))]
fn alloc_shared_trap_slot() -> usize {
    static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1024);
    if let Some(slot) = SHARED_TRAP_FREE.lock().pop() {
        return slot;
    }
    NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_arch = "riscv64"))]
fn free_shared_trap_slot(slot: usize) {
    let mut free = SHARED_TRAP_FREE.lock();
    if !free.contains(&slot) {
        free.push(slot);
    }
}

pub struct TaskUserRes {
    pub tid: usize,
    pub ustack_base: usize,
    #[cfg(not(target_arch = "riscv64"))]
    pub(super) trap_slot: usize,
    #[cfg(not(target_arch = "riscv64"))]
    pub(super) shared_trap_slot: bool,
    pub process: Weak<ProcessControlBlock>,
    owns_stack: bool,
    #[cfg(not(target_arch = "riscv64"))]
    owns_trap: bool,
    #[cfg(target_arch = "riscv64")]
    trap_frame: FrameTracker,
}

#[cfg(not(target_arch = "riscv64"))]
fn trap_cx_bottom_from_tid(tid: usize) -> usize {
    TRAP_CONTEXT_BASE - tid * PAGE_SIZE
}

impl TaskUserRes {
    pub fn new(
        process: Arc<ProcessControlBlock>,
        ustack_base: usize,
        alloc_user_res: bool,
        #[cfg(target_arch = "riscv64")] trap_frame: FrameTracker,
    ) -> Self {
        let tid = process.inner_exclusive_access().alloc_tid();
        let task_user_res = Self {
            tid,
            ustack_base,
            #[cfg(not(target_arch = "riscv64"))]
            trap_slot: tid,
            #[cfg(not(target_arch = "riscv64"))]
            shared_trap_slot: false,
            process: Arc::downgrade(&process),
            owns_stack: true,
            #[cfg(not(target_arch = "riscv64"))]
            owns_trap: true,
            #[cfg(target_arch = "riscv64")]
            trap_frame,
        };
        if alloc_user_res {
            task_user_res.alloc_user_res();
        }
        task_user_res
    }

    pub(super) fn try_for_thread(process: &Arc<ProcessControlBlock>, stack_hint: Option<usize>) -> Option<Self> {
        #[cfg(target_arch = "riscv64")]
        let trap_frame = frame_alloc()?;
        let tid = process.inner_exclusive_access().alloc_tid();
        let mut res = Self {
            tid,
            ustack_base: 0,
            #[cfg(not(target_arch = "riscv64"))]
            trap_slot: tid,
            #[cfg(not(target_arch = "riscv64"))]
            shared_trap_slot: false,
            process: Arc::downgrade(process),
            owns_stack: false,
            #[cfg(not(target_arch = "riscv64"))]
            owns_trap: false,
            #[cfg(target_arch = "riscv64")]
            trap_frame,
        };
        let (mut memory, limit) = process.memory_for_mapping();
        #[cfg(not(target_arch = "riscv64"))]
        {
            let trap = trap_cx_bottom_from_tid(tid);
            res.owns_trap = memory.space.try_insert_framed_area(
                trap.into(),
                (trap + PAGE_SIZE).into(),
                MapPermission::R | MapPermission::W,
            );
            if !res.owns_trap {
                return None;
            }
        }
        if let Some(hint) = stack_hint {
            // Skip existing mappings and leave space for a guard page.
            let pages = USER_STACK_SIZE / PAGE_SIZE;
            let range = memory.space.find_vacant((hint / PAGE_SIZE).into(), pages + 2)?;
            res.ustack_base = (range.start.0 + 1) * PAGE_SIZE;
            let stack = VirtAddr::from(res.ustack_base).floor()..VirtAddr::from(res.ustack_top()).floor();
            memory.space.check_future(&stack, limit).ok()?;
            res.owns_stack = memory.space.try_insert_framed_area(
                res.ustack_base.into(),
                res.ustack_top().into(),
                MapPermission::R | MapPermission::W | MapPermission::U,
            );
            if !res.owns_stack {
                return None;
            }
        }
        drop(memory);
        Some(res)
    }

    fn alloc_user_res(&self) {
        let process = self.process.upgrade().unwrap();
        #[cfg(target_arch = "riscv64")]
        assert!(Self::map_user_stack(
            &mut process.memory_exclusive_access().space,
            self.ustack_base,
            PAGE_SIZE,
        ));
        #[cfg(not(target_arch = "riscv64"))]
        let _ = Self::map_user_res(
            &mut process.memory_exclusive_access().space,
            self.ustack_base,
            self.tid,
            PAGE_SIZE,
        );
    }

    pub(super) fn set_owns_stack(&mut self, owns: bool) {
        self.owns_stack = owns;
    }

    pub(super) fn map_user_stack(memory: &mut MemorySet, ustack_bottom: usize, required: usize) -> bool {
        memory.prepare_image_stack(ustack_bottom, required)
    }

    /// Reserve and map a shared trap-context slot while holding only the
    /// process address-space lock.  The caller installs the returned slot
    /// into the task under the TaskInner lock, avoiding holding both locks
    /// across the rest of fork setup.
    #[cfg(not(target_arch = "riscv64"))]
    pub(super) fn prepare_shared_trap_slot(
        process: &Arc<ProcessControlBlock>,
    ) -> Option<(usize, PhysPageNum)> {
        let mut memory = process.memory_exclusive_access();
        let slot = alloc_shared_trap_slot();
        let va = trap_cx_bottom_from_tid(slot);
        if !memory.space.try_insert_framed_area(
            VirtAddr::from(va),
            VirtAddr::from(va + PAGE_SIZE),
            MapPermission::R | MapPermission::W,
        ) {
            free_shared_trap_slot(slot);
            return None;
        }
        let trap_cx_bottom_va = VirtAddr::from(va);
        let Some(ppn) = memory.space.translate(trap_cx_bottom_va.into()) else {
            free_shared_trap_slot(slot);
            return None;
        };
        drop(memory);
        Some((slot, ppn))
    }

    #[cfg(not(target_arch = "riscv64"))]
    pub(super) fn install_shared_trap_slot(&mut self, slot: usize) {
        self.trap_slot = slot;
        self.owns_trap = true;
        self.shared_trap_slot = true;
    }

    #[cfg(not(target_arch = "riscv64"))]
    pub(super) fn map_user_res(memory: &mut MemorySet, ustack_bottom: usize, tid: usize, required: usize) -> PhysPageNum {
        assert!(Self::map_user_stack(memory, ustack_bottom, required));
        let trap_cx_bottom = trap_cx_bottom_from_tid(tid);
        let trap_cx_top = trap_cx_bottom + PAGE_SIZE;
        memory.insert_framed_area(
            trap_cx_bottom.into(),
            trap_cx_top.into(),
            MapPermission::R | MapPermission::W,
        );
        memory.translate(VirtAddr::from(trap_cx_bottom).into()).unwrap()
    }

    pub(super) fn release_mappings(&mut self, memory: &mut MemorySet) {
        if self.owns_stack {
            memory.remove_area_with_start_vpn(VirtAddr::from(self.ustack_base).into());
            self.owns_stack = false;
        }
        #[cfg(not(target_arch = "riscv64"))]
        if self.owns_trap {
            memory.remove_area_with_start_vpn(VirtAddr::from(self.trap_cx_user_va()).into());
            self.owns_trap = false;
            if self.shared_trap_slot {
                free_shared_trap_slot(self.trap_slot);
                self.shared_trap_slot = false;
            }
        }
    }

    #[cfg(not(target_arch = "riscv64"))]
    pub fn trap_cx_user_va(&self) -> usize {
        trap_cx_bottom_from_tid(self.trap_slot)
    }

    #[cfg(target_arch = "riscv64")]
    pub fn trap_cx_ppn(&self) -> PhysPageNum {
        self.trap_frame.ppn
    }

    #[cfg(not(target_arch = "riscv64"))]
    pub(super) fn trap_cx_ppn_in(&self, memory: &mut MemorySet) -> PhysPageNum {
        let trap_cx_bottom_va: VirtAddr = trap_cx_bottom_from_tid(self.trap_slot).into();
        if let Some(ppn) = memory.translate(trap_cx_bottom_va.into()) {
            return ppn;
        }
        // A private fork child inherits the parent's trap slot; shared/exec
        // paths may install a new slot and populate the trap context later.
        // Materialize the missing framed context page on demand.
        let top = trap_cx_bottom_va.0 + crate::config::PAGE_SIZE;
        assert!(memory.try_insert_framed_area(
            trap_cx_bottom_va, VirtAddr::from(top), MapPermission::R | MapPermission::W,
        ));
        memory.translate(trap_cx_bottom_va.into()).unwrap()
    }

    #[cfg(not(target_arch = "riscv64"))]
    pub fn trap_cx_ppn(&self) -> PhysPageNum {
        let process = self.process.upgrade().unwrap();
        let mut memory = process.memory_exclusive_access();
        self.trap_cx_ppn_in(&mut memory.space)
    }

    pub fn ustack_base(&self) -> usize {
        self.ustack_base
    }
    pub fn ustack_top(&self) -> usize {
        self.ustack_base + USER_STACK_SIZE
    }
}

impl Drop for TaskUserRes {
    fn drop(&mut self) {
        // 延迟回收 TCB 时进程可能已经析构（Weak 升级失败），此时直接跳过
        if let Some(process) = self.process.upgrade() {
            let mut inner = process.inner_exclusive_access();
            self.release_mappings(&mut process.memory_exclusive_access().space);
            // TID 0 is the process leader slot, owned by the process PID
            // handle. After exec promotion the old leader's retired task and
            // the promoted caller both carry tid 0; neither may free it here.
            if self.tid != 0 {
                inner.dealloc_tid(self.tid);
            }
        }
    }
}
