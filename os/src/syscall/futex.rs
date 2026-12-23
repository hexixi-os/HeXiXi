use hx_abi::SysResult;
use super::user_abi::read_timeout_ns;
use hx_abi::Errno;
use crate::mm::{futex_phys_addr, try_read_user, FrameTracker, PhysAddr, PhysAddrExt, UserValue, VirtAddr};
use crate::task::current_credentials;
use crate::sync::IrqSpinLock;
use crate::task::{
    current_process, current_task, current_user_token, park_current_unless_permitted,
    TaskControlBlock,
};
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::sync::atomic::Ordering;
use lazy_static::lazy_static;

#[derive(Copy, Clone, Eq, PartialEq)]
enum Key {
    Private { token: usize, address: usize },
    Shared { phys: usize },
}

struct Waiter {
    key: Key,
    bits: u32,
    deadline: Option<FutexDeadline>,
    task: Arc<TaskControlBlock>,
    frame: Option<Arc<FrameTracker>>,
}

#[derive(Clone, Copy)]
struct FutexDeadline {
    ns: u64,
    realtime: bool,
}

impl FutexDeadline {
    fn remaining_ns(self, monotonic: u64, realtime: u64) -> u64 {
        self.ns.saturating_sub(if self.realtime { realtime } else { monotonic })
    }
}

lazy_static! {
    static ref WAITERS: IrqSpinLock<VecDeque<Waiter>> = IrqSpinLock::new_leveled(VecDeque::new(), 6, "Futex waiters");
}

struct FutexWord {
    key: Key,
    phys: PhysAddr,
    frame: Arc<FrameTracker>,
}

impl FutexWord {
    fn load(&self) -> u32 {
        // The frame remains pinned while the bucket lock serializes this read with wake.
        unsafe { u32::load(self.phys.kernel_address() as *const u32) }
    }
}

fn resolve_futex_word(token: usize, address: usize, private: bool) -> Option<FutexWord> {
    let vpn = VirtAddr::from(address).floor();
    let process = current_process();
    let mut memory = process.memory_exclusive_access();
    if memory.space.token() != token {
        return None;
    }
    let frame = match memory.space.pin_present_readable_user_page(address) {
        Some(frame) => frame,
        None => {
            drop(memory);
            if crate::mm::fault_process_page(
                &process,
                Some(token),
                vpn,
                crate::mm::MapPermission::R,
                false,
            ) != crate::mm::PageFault::Resolved
            {
                return None;
            }
            memory = process.memory_exclusive_access();
            if memory.space.token() != token {
                return None;
            }
            memory.space.pin_present_readable_user_page(address)?
        }
    };
    let pa = PhysAddr(PhysAddr::from(frame.ppn).0 | (address % crate::config::PAGE_SIZE));
    let key = if !private && memory.space.is_shared_at(vpn) {
        Key::Shared { phys: pa.0 }
    } else {
        Key::Private { token, address }
    };
    Some(FutexWord { key, phys: pa, frame })
}

fn resume(waiter: Waiter, result: SysResult<()>) {
    waiter.task.inner_exclusive_access().futex_result = Some(result);
    waiter.task.wake_permit.store(true, Ordering::SeqCst);
    crate::task::wake_blocked_task(waiter.task);
}

fn take_matching(waiters: &mut VecDeque<Waiter>, key: Key) -> Option<Waiter> {
    let index = waiters.iter().position(|waiter| waiter.key == key)?;
    waiters.remove(index)
}

pub(crate) fn wake_one(token: usize, address: usize) {
    let word = resolve_futex_word(token, address, false);
    let private_key = Key::Private { token, address };
    let waiter = {
        let mut waiters = WAITERS.lock();
        word.as_ref().and_then(|word| take_matching(&mut waiters, word.key))
            .or_else(|| take_matching(&mut waiters, private_key))
    };
    if let Some(waiter) = waiter {
        resume(waiter, Ok(()));
    }
}

pub(crate) fn remove_task(task: &Arc<TaskControlBlock>) {
    WAITERS
        .lock()
        .retain(|waiter| !Arc::ptr_eq(&waiter.task, task));
}

pub(crate) fn sys_set_robust_list(head: usize, len: usize) -> SysResult {
    if len != 3 * core::mem::size_of::<usize>() {
        return Err(Errno::EINVAL);
    }
    current_task().unwrap().inner_exclusive_access().robust_list = head;
    Ok(0)
}

pub(crate) fn sys_get_robust_list(pid: i32, head_ptr: usize, len_ptr: usize) -> SysResult {
    use crate::mm::try_write_user;
    if pid < 0 {
        return Err(Errno::EINVAL);
    }
    let caller = current_process();
    let (caller_pid, caller_euid) = {
        (caller.getpid(), current_credentials().euid)
    };
    let task = if pid == 0 {
        current_task().unwrap()
    } else if let Some(task) = crate::task::tid2task(pid as usize) {
        if task.inner_exclusive_access().exit_code.is_some() {
            return Err(Errno::ESRCH);
        }
        task
    } else if let Some(proc) = crate::task::pid2process(pid as usize) {
        let inner = proc.inner_exclusive_access();
        if inner.is_zombie {
            return Err(Errno::ESRCH);
        }
        inner.get_task(0)
    } else {
        return Err(Errno::ESRCH);
    };
    if let Some(target_proc) = task.process.upgrade() {
        let target_inner = target_proc.inner_exclusive_access();
        if caller_euid != 0
            && target_proc.getpid() != caller_pid
            && caller_euid != target_inner.leader_cred.uid
            && caller_euid != target_inner.leader_cred.euid
        {
            return Err(Errno::EPERM);
        }
    } else {
        return Err(Errno::ESRCH);
    }
    let head = task.inner_exclusive_access().robust_list;
    let token = current_user_token();
    let size = 3 * core::mem::size_of::<usize>();
    if head_ptr == 0
        || len_ptr == 0
        || try_write_user(token, head_ptr as *mut usize, head).is_none()
        || try_write_user(token, len_ptr as *mut usize, size).is_none()
    {
        return Err(Errno::EFAULT);
    }
    Ok(0)
}

pub(crate) fn exit_robust_list(task: &Arc<TaskControlBlock>, token: usize) {
    const FUTEX_TID_MASK: u32 = 0x3fff_ffff;
    const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
    const FUTEX_WAITERS: u32 = 0x8000_0000;
    const ROBUST_LIST_LIMIT: usize = 1024;

    let head = {
        let mut inner = task.inner_exclusive_access();
        core::mem::replace(&mut inner.robust_list, 0)
    };
    if head == 0 {
        return;
    }
    let tid = task.linux_tid() as u32;
    let word_size = core::mem::size_of::<usize>();
    let Some(mut entry) = try_read_user(token, head as *const usize) else { return };
    let Some(futex_offset) = head
        .checked_add(word_size)
        .and_then(|p| try_read_user(token, p as *const usize).map(|v| v as isize))
    else {
        return;
    };
    let pending = head
        .checked_add(2 * word_size)
        .and_then(|p| try_read_user(token, p as *const usize))
        .unwrap_or(0);

    let handle_entry = |node: usize| {
        let futex_addr = (node as isize).wrapping_add(futex_offset) as usize;
        if futex_addr % 4 != 0 {
            return;
        }
        let Some(pa) = futex_phys_addr(token, futex_addr) else { return };
        let ptr = pa.kernel_address() as *mut u32;
        let current = unsafe { u32::load(ptr) };
        if (current & FUTEX_TID_MASK) == tid {
            let next_val = (current & FUTEX_WAITERS) | FUTEX_OWNER_DIED;
            let _ = crate::mm::try_write_user(token, futex_addr as *mut u32, next_val);
            if current & FUTEX_WAITERS != 0 {
                wake_one(token, futex_addr);
            }
        }
    };

    let mut count = 0;
    while entry != 0 && entry != head && count < ROBUST_LIST_LIMIT {
        let next = try_read_user(token, entry as *const usize);
        if entry != pending {
            handle_entry(entry);
        }
        let Some(next_entry) = next else { break };
        entry = next_entry;
        count += 1;
    }
    if pending != 0 && pending != head {
        handle_entry(pending);
    }
}

pub(crate) fn interrupt_waiter(task: &Arc<TaskControlBlock>) {
    let waiter = {
        let mut waiters = WAITERS.lock();
        let index = waiters.iter().position(|waiter| Arc::ptr_eq(&waiter.task, task));
        index.and_then(|index| waiters.remove(index))
    };
    if let Some(waiter) = waiter {
        resume(waiter, Err(Errno::EINTR));
    }
}

pub(crate) fn next_waiter_ms() -> Option<usize> {
    let mono = crate::timer::get_time_ns() as u64;
    let real = crate::timer::get_realtime_ns();
    WAITERS
        .lock()
        .iter()
        .filter_map(|w| w.deadline)
        .map(|deadline| {
            let end = mono.saturating_add(deadline.remaining_ns(mono, real));
            (end.saturating_add(999_999) / 1_000_000) as usize
        })
        .min()
}

pub(crate) fn check_waiters() {
    let mono = crate::timer::get_time_ns() as u64;
    let real = crate::timer::get_realtime_ns();
    loop {
        let waiter = {
            let mut waiters = WAITERS.lock();
            let index = waiters.iter().position(|waiter| {
                waiter.deadline.map_or(false, |deadline| deadline.remaining_ns(mono, real) == 0)
            });
            index.and_then(|index| waiters.remove(index))
        };
        let Some(waiter) = waiter else { break };
        resume(waiter, Err(Errno::ETIMEDOUT));
    }
}

fn deadline(token: usize, pointer: usize, relative: bool, realtime: bool) -> SysResult<Option<FutexDeadline>> {
    if pointer == 0 {
        return Ok(None);
    }
    let time = read_timeout_ns(token, pointer as *const u8)? as u64;
    let ns = if relative {
        (crate::timer::get_time_ns() as u64).saturating_add(time)
    } else {
        time
    };
    Ok(Some(FutexDeadline { ns, realtime }))
}

pub(super) fn sys_futex([address, op, value, arg4, address2, arg6]: [usize; 6]) -> SysResult {
    const WAIT: usize = 0;
    const WAKE: usize = 1;
    const REQUEUE: usize = 3;
    const CMP_REQUEUE: usize = 4;
    const WAIT_BITSET: usize = 9;
    const WAKE_BITSET: usize = 10;
    const PRIVATE_FLAG: usize = 128;
    const FUTEX_CLOCK_REALTIME: usize = 256;
    let private = op & PRIVATE_FLAG != 0;
    let command = (op as u32 as usize) & !(PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
    if op & FUTEX_CLOCK_REALTIME != 0 && command != WAIT_BITSET {
        return Err(Errno::ENOSYS);
    }
    if address % 4 != 0 {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let bits = if matches!(command, WAIT_BITSET | WAKE_BITSET) {
        arg6 as u32
    } else {
        u32::MAX
    };
    if bits == 0 {
        return Err(Errno::EINVAL);
    }
    match command {
        WAIT | WAIT_BITSET => {
            let deadline = deadline(token, arg4, command == WAIT, op & FUTEX_CLOCK_REALTIME != 0)?;
            let word = resolve_futex_word(token, address, private).ok_or(Errno::EFAULT)?;
            let task = current_task().unwrap();
            task.wake_permit.store(false, Ordering::SeqCst);
            task.inner_exclusive_access().futex_result = None;
            {
                // Compare and enqueue under the same lock used by FUTEX_WAKE.
                let mut waiters = WAITERS.lock();
                if word.load() != value as u32 {
                    return Err(Errno::EAGAIN);
                }
                if deadline.map_or(false, |end| {
                    end.remaining_ns(crate::timer::get_time_ns() as u64, crate::timer::get_realtime_ns()) == 0
                }) {
                    return Err(Errno::ETIMEDOUT);
                }
                waiters.push_back(Waiter {
                    key: word.key,
                    bits,
                    deadline,
                    frame: matches!(word.key, Key::Shared { .. }).then(|| Arc::clone(&word.frame)),
                    task: Arc::clone(&task),
                });
            }
            // A signal can arrive before registration. Check again outside the futex lock
            // because signal delivery acquires the process lock before waking futex waiters.
            if super::signal::current_wait_interrupted() {
                interrupt_waiter(&task);
            }
            drop(task);
            if let Some(end) = deadline {
                let delta_ms = end.remaining_ns(crate::timer::get_time_ns() as u64,
                                                crate::timer::get_realtime_ns()) as usize / 1_000_000;
                crate::timer::arm_within_ms(delta_ms.max(1));
            }
            loop {
                park_current_unless_permitted();
                if let Some(result) = current_task().unwrap().inner_exclusive_access().futex_result.take() {
                    return result.map(|()| 0);
                }
            }
        }
        WAKE | WAKE_BITSET | REQUEUE | CMP_REQUEUE => {
            let count = value as i32;
            let requeue = matches!(command, REQUEUE | CMP_REQUEUE);
            if count < 0
                || (requeue && ((arg4 as i32) < 0 || address2 % 4 != 0))
            {
                return Err(Errno::EINVAL);
            }
            let key_and_pin = |addr| -> SysResult<(Key, Option<Arc<FrameTracker>>)> {
                if private {
                    if addr >= crate::mm::USER_END {
                        return Err(Errno::EFAULT);
                    }
                    Ok((Key::Private { token, address: addr }, None))
                } else {
                    let word = resolve_futex_word(token, addr, false).ok_or(Errno::EFAULT)?;
                    Ok((word.key, Some(word.frame)))
                }
            };
            let source = if command == CMP_REQUEUE {
                Some(resolve_futex_word(token, address, private).ok_or(Errno::EFAULT)?)
            } else {
                None
            };
            let (key, _pin) = match &source {
                Some(word) => (word.key, None),
                None => key_and_pin(address)?,
            };
            let target = if requeue { Some(key_and_pin(address2)?) } else { None };
            let mut waiters = WAITERS.lock();
            if let Some(word) = &source {
                if word.load() != arg6 as u32 {
                    return Err(Errno::EAGAIN);
                }
            }
            let mut wake = Vec::new();
            let mut index = 0;
            while index < waiters.len() && wake.len() < count as usize {
                if waiters[index].key == key && waiters[index].bits & bits != 0 {
                    wake.push(waiters.remove(index).unwrap());
                } else {
                    index += 1;
                }
            }
            let mut moved = 0;
            if let Some((target_key, target_pin)) = target {
                let limit = arg4 as u32 as usize;
                if target_key == key {
                    moved = waiters.iter().filter(|waiter| waiter.key == key).take(limit).count();
                } else {
                    // Put moved waiters after the destination's existing waiters.
                    while index < waiters.len() - moved && moved < limit {
                        if waiters[index].key == key {
                            let mut waiter = waiters.remove(index).unwrap();
                            waiter.key = target_key;
                            waiter.frame = target_pin.clone();
                            waiters.push_back(waiter);
                            moved += 1;
                        } else {
                            index += 1;
                        }
                    }
                }
            }
            drop(waiters);
            let woken = wake.len();
            for waiter in wake {
                resume(waiter, Ok(()));
            }
            Ok(woken + moved)
        }
        _ => Err(Errno::ENOSYS),
    }
}
