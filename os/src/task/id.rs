use super::ProcessControlBlock;
use crate::config::{KERNEL_STACK_SIZE, PAGE_SIZE, TRAMPOLINE, USER_STACK_SIZE};
use crate::mm::{MapPermission, MemorySet, PhysPageNum, UserContextLease, VirtAddr, KERNEL_SPACE};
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
    let (kstack_bottom, kstack_top) = kernel_stack_position(kstack_id);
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

pub struct TaskUserRes {
    pub tid: usize,
    pub ustack_base: usize,
    process: Weak<ProcessControlBlock>,
    owns_stack: bool,
    context: Option<UserContextLease>,
}

impl TaskUserRes {
    pub(super) fn new(process: &Arc<ProcessControlBlock>, ustack_base: usize) -> Self {
        let mut inner = process.inner_exclusive_access();
        let context = Self::map_user_res(&mut inner.memory_set, ustack_base)
            .expect("out of frames for initial user context");
        let tid = inner.alloc_tid();
        Self { tid, ustack_base, process: Arc::downgrade(process), owns_stack: true, context: Some(context) }
    }

    pub(super) fn for_fork(
        process: &Arc<ProcessControlBlock>, ustack_base: usize, owns_stack: bool, context: UserContextLease,
    ) -> Self {
        let tid = process.inner_exclusive_access().alloc_tid();
        Self { tid, ustack_base, process: Arc::downgrade(process), owns_stack, context: Some(context) }
    }

    pub(super) fn try_for_thread(process: &Arc<ProcessControlBlock>, stack_hint: Option<usize>) -> Option<Self> {
        let mut res = Self {
            tid: process.inner_exclusive_access().alloc_tid(),
            ustack_base: 0,
            process: Arc::downgrade(process),
            owns_stack: false,
            context: None,
        };
        // On failure release the PCB guard before `res` returns its tid/slot.
        let mut inner = process.inner_exclusive_access();
        res.context = Some(inner.memory_set.try_user_context()?);
        if let Some(hint) = stack_hint {
            // Skip existing mappings and leave space for a guard page.
            let pages = USER_STACK_SIZE / PAGE_SIZE;
            let range = inner.memory_set.find_vacant((hint / PAGE_SIZE).into(), pages + 2)?;
            res.ustack_base = (range.start.0 + 1) * PAGE_SIZE;
            res.owns_stack = inner.memory_set.try_insert_framed_area(
                res.ustack_base.into(), res.ustack_top().into(),
                MapPermission::R | MapPermission::W | MapPermission::U,
            );
            if !res.owns_stack {
                return None;
            }
        }
        drop(inner);
        Some(res)
    }

    pub(super) fn map_user_res(memory: &mut MemorySet, ustack_bottom: usize) -> Option<UserContextLease> {
        let context = memory.try_user_context()?;
        if !memory.try_insert_framed_area(
            ustack_bottom.into(), (ustack_bottom + USER_STACK_SIZE).into(),
            MapPermission::R | MapPermission::W | MapPermission::U,
        ) {
            memory.release_user_context(context);
            return None;
        }
        Some(context)
    }

    pub(super) fn release_mappings(&mut self, memory: &mut MemorySet) {
        if let Some(context) = self.context.take() {
            // Never unmap based solely on a TID, or from a newer exec image.
            if memory.owns_user_context(&context) {
                if self.owns_stack {
                    memory.remove_area_with_start_vpn(VirtAddr::from(self.ustack_base).into());
                }
                memory.release_user_context(context);
            }
            self.owns_stack = false;
        }
    }

    /// Replace the lease explicitly during exec. The entire previous image,
    /// including its context mapping, is retired by the exec caller.
    pub(super) fn replace_image(&mut self, stack: usize, context: UserContextLease) {
        self.ustack_base = stack;
        self.owns_stack = true;
        self.context = Some(context);
    }

    pub fn trap_cx_user_va(&self) -> usize {
        self.context.as_ref().unwrap().user_va()
    }

    pub(super) fn trap_cx_ppn(&self) -> PhysPageNum {
        self.context.as_ref().unwrap().ppn()
    }

    pub(super) fn stack_for_fork(&self) -> (usize, bool) {
        (self.ustack_base, self.owns_stack)
    }

    pub fn ustack_top(&self) -> usize {
        self.ustack_base + USER_STACK_SIZE
    }
}

impl Drop for TaskUserRes {
    fn drop(&mut self) {
        if let Some(process) = self.process.upgrade() {
            let mut inner = process.inner_exclusive_access();
            self.release_mappings(&mut inner.memory_set);
            inner.dealloc_tid(self.tid);
        }
    }
}
