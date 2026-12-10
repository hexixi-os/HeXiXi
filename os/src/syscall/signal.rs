use crate::sync::{wait_for_event, PollEvents};
use hx_abi::SysResult;
use super::user_abi::{abi_bytes, read_abi, write_abi};
use hx_abi::{Errno, ITimerVal, SignalAction, Timeval, USEC_PER_SEC};
use crate::mm::{
    translated_byte_buffer, try_read_user, try_write_user, MapPermission, MemorySet, UserBuffer,
    UserValue, VirtAddr,
};
use crate::sync::IrqSpinLock;
use crate::task::{
    current_process, current_task, current_user_token, ProcessControlBlock,
    ProcessControlBlockInner,
};
use alloc::{collections::{BTreeMap, VecDeque}, sync::{Arc, Weak}};
use lazy_static::lazy_static;

mod frame;
pub(crate) use frame::AltStack;
pub use frame::{sys_rt_sigreturn, sys_sigaltstack};
use crate::task::{TaskControlBlock, TaskControlBlockInner};

pub(crate) const SIGCHLD: usize = 17;
const SIG_IGN: usize = 1;
const SA_NOCLDSTOP: usize = 1;
const SA_NOCLDWAIT: usize = 2;
const SA_SIGINFO: usize = 4;
const SA_ONSTACK: usize = 0x08000000;
const SA_RESTART: usize = 0x10000000;
const SA_NODEFER: usize = 0x40000000;

/// 可执行的信号返回 stub 页（li a7,139; ecall; j .）
pub const SIGSTUB_VA: usize = 0x00FF_E000;
/// Upper end of the signal VA reservation in the ELF loader.
pub const SIGCTX_VA: usize = 0x00FF_F000;

// The ABI is three aligned integer fields. A shared mapping may change between fields.
unsafe impl UserValue for SignalAction {
    unsafe fn load(src: *const Self) -> Self {
        Self {
            handler: usize::load(core::ptr::addr_of!((*src).handler)),
            flags: usize::load(core::ptr::addr_of!((*src).flags)),
            mask: u64::load(core::ptr::addr_of!((*src).mask)),
        }
    }

    unsafe fn store(dst: *mut Self, value: Self) {
        usize::store(core::ptr::addr_of_mut!((*dst).handler), value.handler);
        usize::store(core::ptr::addr_of_mut!((*dst).flags), value.flags);
        u64::store(core::ptr::addr_of_mut!((*dst).mask), value.mask);
    }
}

fn signal_bit(signo: usize) -> u64 {
    1u64 << (signo - 1)
}

const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
const ITIMER_SIGNALS: [usize; 3] = [14, 26, 27]; // SIGALRM, SIGVTALRM, SIGPROF
const CPU_LIMIT_SOFT_TIMER: usize = 3;
const CPU_LIMIT_HARD_TIMER: usize = 4;

lazy_static! {
    // Keyed by (deadline_us, pid, timer_kind) so wakeups and periodic timers stay ordered.
    static ref ALARMS: IrqSpinLock<BTreeMap<(u64, usize, usize), Weak<ProcessControlBlock>>> =
        IrqSpinLock::new_leveled(BTreeMap::new(), 6, "Signal timer deadlines");
}

/// Install the user-mode rt_sigreturn trampoline and legacy signal-context VMA.
pub fn setup_signal_pages(memory_set: &mut MemorySet) {
    if memory_set.translate(SIGSTUB_VA.into()).is_none() {
        memory_set.insert_data_page(
            VirtAddr::from(SIGSTUB_VA),
            MapPermission::U | MapPermission::R | MapPermission::X,
            crate::arch::SIGRETURN_CODE,
        );
    }
    let ctx_vpn = VirtAddr::from(SIGCTX_VA).floor();
    let ctx_range = ctx_vpn..VirtAddr::from(SIGCTX_VA + crate::config::PAGE_SIZE).floor();
    if memory_set.vacant(&ctx_range) {
        memory_set.insert_vma(
            ctx_range,
            MapPermission::U | MapPermission::R | MapPermission::W,
            crate::mm::VmaBacking::Anonymous,
        );
    }
}

fn itimer_value(interval_us: u64, deadline_us: u64, now_us: u64) -> ITimerVal {
    let rem_us = if deadline_us == 0 {
        0
    } else {
        deadline_us.saturating_sub(now_us).max(1)
    };
    ITimerVal {
        it_interval: Timeval::from_micros(interval_us),
        it_value: Timeval::from_micros(rem_us),
    }
}

pub fn sys_getitimer(which: usize, value: *mut u8) -> SysResult {
    if which > 2 {
        return Err(Errno::EINVAL);
    }
    if value.is_null() {
        return Err(Errno::EFAULT);
    }
    check_alarm();
    let now_us = crate::timer::get_time_us() as u64;
    let [interval_us, deadline_us] = current_process().inner_exclusive_access().itimers[which];
    let timer = itimer_value(interval_us, deadline_us, now_us);
    write_abi(current_user_token(), value, &timer).map(|()| 0)
}

pub fn sys_setitimer(which: usize, new: *const u8, old: *mut u8) -> SysResult {
    if which > 2 {
        return Err(Errno::EINVAL);
    }
    if new.is_null() {
        return Err(Errno::EFAULT);
    }
    check_alarm();
    let token = current_user_token();
    let timer = match read_abi::<ITimerVal>(token, new) {
        Ok(timer) => timer,
        Err(err) => return Err(err),
    };
    let micros = |time: Timeval| {
        if time.tv_sec < 0 || !(0..USEC_PER_SEC as i64).contains(&time.tv_usec) {
            return Err(Errno::EINVAL);
        }
        Ok((time.tv_sec as u64).saturating_mul(USEC_PER_SEC).saturating_add(time.tv_usec as u64))
    };
    let (interval_us, value_us) = match (micros(timer.it_interval), micros(timer.it_value)) {
        (Ok(interval), Ok(value)) => (interval, value),
        (Err(err), _) | (_, Err(err)) => return Err(err),
    };
    let now_us = crate::timer::get_time_us() as u64;
    let process = current_process();
    let pid = process.getpid();
    if !old.is_null() {
        let [prev_interval, prev_deadline] = process.inner_exclusive_access().itimers[which];
        let previous = itimer_value(prev_interval, prev_deadline, now_us);
        if let Err(err) = write_abi(token, old, &previous) {
            return Err(err);
        }
    }
    let mut inner = process.inner_exclusive_access();
    let prev_deadline = inner.itimers[which][1];
    if prev_deadline != 0 {
        ALARMS.lock().remove(&(prev_deadline, pid, which));
    }
    if value_us == 0 {
        inner.itimers[which] = [0, 0];
    } else {
        let deadline_us = now_us.saturating_add(value_us);
        inner.itimers[which] = [interval_us, deadline_us];
        ALARMS
            .lock()
            .insert((deadline_us, pid, which), Arc::downgrade(&process));
        drop(inner);
        crate::timer::arm_within_ms(((value_us + 999) / 1000).max(1) as usize);
    }
    Ok(0)
}

pub(crate) fn arm_cpu_limit(process: &Arc<ProcessControlBlock>, cur_sec: usize, max_sec: usize) {
    let pid = process.getpid();
    let now_us = crate::timer::get_time_us() as u64;
    let mut inner = process.inner_exclusive_access();
    let mut alarms = ALARMS.lock();
    if inner.cpu_soft_deadline_us != 0 {
        alarms.remove(&(inner.cpu_soft_deadline_us, pid, CPU_LIMIT_SOFT_TIMER));
        inner.cpu_soft_deadline_us = 0;
    }
    if inner.cpu_hard_deadline_us != 0 {
        alarms.remove(&(inner.cpu_hard_deadline_us, pid, CPU_LIMIT_HARD_TIMER));
        inner.cpu_hard_deadline_us = 0;
    }
    let mut wake_ms = None;
    if cur_sec != usize::MAX {
        let delta_us = (cur_sec as u64).saturating_mul(1_000_000).max(1_000);
        let soft = now_us.saturating_add(delta_us);
        inner.cpu_soft_deadline_us = soft;
        alarms.insert((soft, pid, CPU_LIMIT_SOFT_TIMER), Arc::downgrade(process));
        wake_ms = Some(((delta_us + 999) / 1000) as usize);
    }
    if max_sec != usize::MAX {
        let delta_us = (max_sec as u64).saturating_mul(1_000_000).max(1_000);
        let hard = now_us.saturating_add(delta_us);
        inner.cpu_hard_deadline_us = hard;
        alarms.insert((hard, pid, CPU_LIMIT_HARD_TIMER), Arc::downgrade(process));
        let ms = ((delta_us + 999) / 1000) as usize;
        wake_ms = Some(wake_ms.map_or(ms, |w: usize| w.min(ms)));
    }
    drop(alarms);
    drop(inner);
    if let Some(ms) = wake_ms {
        crate::timer::arm_within_ms(ms.max(1));
    }
}

pub(crate) fn next_alarm_ms() -> Option<usize> {
    ALARMS
        .lock()
        .keys()
        .next()
        .map(|&(deadline_us, _, _)| ((deadline_us + 999) / 1000) as usize)
}

pub(crate) fn cancel_alarm(pid: usize, inner: &mut ProcessControlBlockInner) {
    let mut alarms = ALARMS.lock();
    for which in 0..3 {
        let deadline = inner.itimers[which][1];
        if deadline != 0 {
            alarms.remove(&(deadline, pid, which));
        }
        inner.itimers[which] = [0, 0];
    }
    if inner.cpu_soft_deadline_us != 0 {
        alarms.remove(&(inner.cpu_soft_deadline_us, pid, CPU_LIMIT_SOFT_TIMER));
        inner.cpu_soft_deadline_us = 0;
    }
    if inner.cpu_hard_deadline_us != 0 {
        alarms.remove(&(inner.cpu_hard_deadline_us, pid, CPU_LIMIT_HARD_TIMER));
        inner.cpu_hard_deadline_us = 0;
    }
}

pub fn sys_rt_sigaction(signo: usize, act: usize, old: usize, size: usize) -> SysResult {
    if !(1..=64).contains(&signo) || size != 8 || (act != 0 && matches!(signo, 9 | 19)) {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let action = if act == 0 {
        None
    } else {
        match try_read_user(token, act as *const SignalAction) {
            Some(action) => Some(action),
            None => return Err(Errno::EFAULT),
        }
    };
    // Validate and retain output pages before changing the disposition. No
    // faulting user access while the group or shared table is locked.
    let output = if old == 0 {
        None
    } else {
        let bytes = translated_byte_buffer(
            token, old as *const u8, core::mem::size_of::<SignalAction>(), MapPermission::W,
        ).ok_or(Errno::EFAULT)?;
        Some(UserBuffer::new(bytes))
    };
    let process = current_process();
    let previous = {
        let mut inner = process.inner_exclusive_access();
        let table = inner.sighand().unwrap();
        match action {
            None => table.action(signo),
            Some(action) => {
                let previous = table.replace(signo, action);
                // Only this group's pending queues are affected; the table
                // does not own (or walk) the pending queues of other groups.
                if action.handler == 1 || (action.handler == 0 && matches!(signo, 17 | 23 | 28)) {
                    discard_pending(&mut inner, signo);
                }
                previous
            }
        }
    };
    if let Some(output) = output {
        output.copy_from(abi_bytes(&previous));
    }
    Ok(0)
}

pub fn sys_rt_sigprocmask(how: usize, set: usize, old: usize, size: usize) -> SysResult {
    if size != 8 || (set != 0 && how > 2) {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let task = current_task().unwrap();
    let previous = task.inner_exclusive_access().signal_mask;
    let requested = if set == 0 {
        previous
    } else {
        match try_read_user(token, set as *const u64) {
            Some(mask) => match how {
                0 => previous | mask,
                1 => previous & !mask,
                _ => mask,
            },
            None => return Err(Errno::EFAULT),
        }
    };
    if old != 0 && try_write_user(token, old as *mut u64, previous).is_none() {
        return Err(Errno::EFAULT);
    }
    task.inner_exclusive_access().signal_mask = requested & !UNBLOCKABLE;
    Ok(0)
}

pub(super) fn sys_rt_sigpending(set: usize, size: usize) -> SysResult {
    if size > core::mem::size_of::<u64>() {
        return Err(Errno::EINVAL);
    }
    check_alarm();
    let pending = {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        let task = current_task().unwrap();
        let thread = task.inner_exclusive_access();
        (inner.signal_pending | thread.pending_signals) & thread.signal_mask
    };
    frame::copy_out(current_user_token(), set, &pending.to_ne_bytes()[..size]).map(|()| 0).ok_or(Errno::EFAULT)
}

pub(super) fn sys_rt_sigsuspend(set: usize, size: usize) -> SysResult {
    if size != core::mem::size_of::<u64>() {
        return Err(Errno::EINVAL);
    }
    let Some(next) = frame::copy_in(current_user_token(), set, size) else { return Err(Errno::EFAULT) };
    let next = u64::from_ne_bytes(next.as_slice().try_into().unwrap());
    {
        let task = current_task().unwrap();
        let mut thread = task.inner_exclusive_access();
        thread.saved_signal_mask = Some(thread.signal_mask);
        thread.signal_mask = next & !UNBLOCKABLE;
    }
    // Signal delivery saves the original mask in the handler's sigreturn frame.
    loop {
        wait_for_event(crate::task::poll_waiters().clone(), None)?;
    }
}

// Standard signals coalesce, while each real-time occurrence retains its own siginfo.
pub(crate) type PendingInfo = BTreeMap<usize, VecDeque<PendingSignal>>;

const RLIMIT_SIGPENDING: usize = 11;

lazy_static! {
    static ref SIGPENDING_COUNTS: IrqSpinLock<BTreeMap<u32, usize>> =
        IrqSpinLock::new(BTreeMap::new());
}

pub(crate) struct PendingSignal {
    info: SignalInfo,
    charged_uid: Option<u32>,
}

impl Drop for PendingSignal {
    fn drop(&mut self) {
        if let Some(uid) = self.charged_uid {
            let mut counts = SIGPENDING_COUNTS.lock();
            let count = counts.get_mut(&uid).unwrap();
            *count -= 1;
            if *count == 0 {
                counts.remove(&uid);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SignalSource {
    Sender { pid: u32, uid: u32 },
    Child { pid: u32, status: i32 },
    Fault(usize),
    Kernel,
}

#[derive(Clone, Copy)]
pub(crate) struct SignalInfo {
    pub(crate) signo: usize,
    code: i32,
    source: SignalSource,
}

impl SignalInfo {
    fn kernel(signo: usize) -> Self {
        Self { signo, code: 128, source: SignalSource::Kernel }
    }

    fn sender(signo: usize, code: i32, pid: usize, uid: u32) -> Self {
        Self { signo, code, source: SignalSource::Sender { pid: pid as u32, uid } }
    }

    pub(crate) fn child(pid: usize, code: i32, status: i32) -> Self {
        Self::child_exit(17, pid, code, status)
    }

    pub(crate) fn child_exit(signo: usize, pid: usize, code: i32, status: i32) -> Self {
        Self { signo, code, source: SignalSource::Child { pid: pid as u32, status } }
    }

    pub(crate) fn code(self) -> i32 {
        self.code
    }

    pub(crate) fn sender_pid(self) -> u32 {
        match self.source {
            SignalSource::Sender { pid, .. } | SignalSource::Child { pid, .. } => pid,
            _ => 0,
        }
    }

    pub(crate) fn sender_uid(self) -> u32 {
        match self.source {
            SignalSource::Sender { uid, .. } => uid,
            _ => 0,
        }
    }

    pub(crate) fn child_status(self) -> i32 {
        match self.source {
            SignalSource::Child { status, .. } => status,
            _ => 0,
        }
    }

    fn encode(self, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&(self.signo as i32).to_ne_bytes());
        bytes[8..12].copy_from_slice(&self.code.to_ne_bytes());
        match self.source {
            SignalSource::Sender { pid, uid } => {
                bytes[16..20].copy_from_slice(&pid.to_ne_bytes());
                bytes[20..24].copy_from_slice(&uid.to_ne_bytes());
            }
            SignalSource::Child { pid, status } => {
                bytes[16..20].copy_from_slice(&pid.to_ne_bytes());
                bytes[24..28].copy_from_slice(&status.to_ne_bytes());
            }
            SignalSource::Fault(address) => bytes[16..24].copy_from_slice(&address.to_ne_bytes()),
            SignalSource::Kernel => {}
        }
    }

    pub(crate) fn write_to(self, token: usize, address: usize) -> Option<()> {
        let mut bytes = [0; frame::INFO_SIZE];
        self.encode(&mut bytes);
        frame::copy_out(token, address, &bytes)
    }
}

fn enqueue(
    signals: &mut u64,
    details: &mut PendingInfo,
    info: SignalInfo,
    charge: Option<(u32, usize)>,
) -> SysResult<()> {
    let bit = signal_bit(info.signo);
    if *signals & bit != 0 && info.signo < 32 {
        return Ok(());
    }
    if let Some((uid, limit)) = charge {
        let mut counts = SIGPENDING_COUNTS.lock();
        if counts.get(&uid).copied().unwrap_or(0) >= limit {
            return Err(Errno::EAGAIN);
        }
        *counts.entry(uid).or_default() += 1;
    }
    details.entry(info.signo).or_default().push_back(PendingSignal {
        info,
        charged_uid: charge.map(|(uid, _)| uid),
    });
    *signals |= bit;
    Ok(())
}

fn dequeue(signals: &mut u64, details: &mut PendingInfo, signo: usize) -> SignalInfo {
    let entries = details.get_mut(&signo).expect("pending signal has info");
    let info = entries.pop_front().unwrap();
    if entries.is_empty() {
        details.remove(&signo);
        *signals &= !signal_bit(signo);
    }
    info.info
}

fn discard_pending(inner: &mut ProcessControlBlockInner, signo: usize) {
    let bit = signal_bit(signo);
    inner.signal_pending &= !bit;
    inner.signal_info.remove(&signo);
    for task in inner.tasks.iter().flatten() {
        let mut thread = task.inner_exclusive_access();
        thread.pending_signals &= !bit;
        thread.signal_info.remove(&signo);
    }
}

fn interrupt_sleep(task: &Arc<TaskControlBlock>) {
    crate::task::interrupt_blocked_wait(task);
    crate::timer::interrupt_sleep(task);
    super::futex::interrupt_waiter(task);
}

pub(crate) fn wake_terminating_task(task: &Arc<TaskControlBlock>) {
    // The PCB lock serializes this with checking termination and job-parking.
    let stopped = core::mem::take(&mut task.inner_exclusive_access().job_parked);
    interrupt_sleep(task);
    if stopped {
        crate::task::wake_blocked_task(Arc::clone(task));
    }
}

fn wake_signal_fd_readers(inner: &ProcessControlBlockInner, signo: usize) {
    let bit = signal_bit(signo);
    let tables = inner.file_tables();
    for file in tables.iter().flat_map(|table| {
        table.open_files(|file| file.as_any().is::<super::eventfd::SignalFdFile>())
    }) {
        if let Some(signalfd) = file.as_any().downcast_ref::<super::eventfd::SignalFdFile>() {
            signalfd.notify_signal(bit);
        }
    }
}

pub(crate) fn queue_process_signal(inner: &mut ProcessControlBlockInner, info: SignalInfo) {
    let action = inner.signal_action(info.signo);
    enqueue_process_signal(inner, info, action);
}

/// Return true for automatic reap and report the signal using the same
/// disposition snapshot (Sighand can be shared with other groups).
pub(crate) fn notify_child_exit(
    parent: &mut ProcessControlBlockInner, signo: usize, pid: usize, wait_status: i32,
) -> bool {
    if signo == 0 {
        return false;
    }
    let action = parent.signal_action(signo);
    let (code, status) = if wait_status & 0x7f == 0 {
        (1, (wait_status >> 8) & 0xff) // CLD_EXITED
    } else {
        (2, wait_status & 0x7f) // CLD_KILLED
    };
    // SIG_IGN suppresses the signal; SA_NOCLDWAIT alone doesn't. Clone
    // children with a different exit signal remain waitable with __WCLONE.
    enqueue_process_signal(parent, SignalInfo::child_exit(signo, pid, code, status), action);
    signo == SIGCHLD && (action.handler == SIG_IGN || action.flags & SA_NOCLDWAIT != 0)
}

fn enqueue_process_signal(inner: &mut ProcessControlBlockInner, info: SignalInfo, action: SignalAction) {
    if inner.is_zombie || action.handler == SIG_IGN {
        return;
    }
    if info.signo == 9 {
        // Select the group exit before waking anyone. If another group exit
        // already won, retain its status. A stop must not swallow this wake.
        inner.begin_group_exit((-9, 9));
        inner.job_stopped = false;
        for task in inner.tasks.iter().flatten() {
            wake_terminating_task(task);
        }
        return;
    }
    let _ = enqueue(&mut inner.signal_pending, &mut inner.signal_info, info,
                    Some((inner.uid, usize::MAX)));
    wake_signal_fd_readers(inner, info.signo);
    if interrupts_for_action(action, info.signo) {
        let bit = signal_bit(info.signo);
        for task in inner.tasks.iter().flatten() {
            if task.inner_exclusive_access().signal_mask & bit == 0 {
                interrupt_sleep(task);
            }
        }
    }
}

fn change_job_state(inner: &mut ProcessControlBlockInner, stopped: bool, signo: usize) -> Option<Arc<ProcessControlBlock>> {
    if inner.group_exit.is_some() || inner.job_stopped == stopped {
        return None;
    }
    inner.job_stopped = stopped;
    if !stopped {
        for task in inner.tasks.iter().flatten() {
            if core::mem::take(&mut task.inner_exclusive_access().job_parked) {
                task.wake_permit.store(true, core::sync::atomic::Ordering::SeqCst);
                crate::task::wake_blocked_task(Arc::clone(task));
            }
        }
    }
    let usage = inner.self_cpu_usage() + inner.waited_children_cpu;
    inner.child_events.publish_job(if stopped { (signo as i32) << 8 | 0x7f } else { 0xffff }, usage);
    inner.parent.as_ref().and_then(Weak::upgrade)
}

fn report_job_state(pid: usize, parent: Option<Arc<ProcessControlBlock>>, stopped: bool, signo: usize) {
    if let Some(parent) = parent {
        let waiters = {
            let mut inner = parent.inner_exclusive_access();
            let action = inner.signal_action(17);
            if action.flags & SA_NOCLDSTOP == 0 {
                let code = if stopped { 5 } else { 6 }; // CLD_STOPPED / CLD_CONTINUED
                // A peer in another group can write this table at any time.
                // Use one disposition for both the flags and handler decision.
                enqueue_process_signal(&mut inner, SignalInfo::child(pid, code, signo as i32), action);
            }
            inner.child_waiters.clone()
        };
        waiters.wake_all(PollEvents::all());
    }
}

fn set_job_state(process: &ProcessControlBlock, stopped: bool, signo: usize) {
    let parent = change_job_state(&mut process.inner_exclusive_access(), stopped, signo);
    report_job_state(process.getpid(), parent, stopped, signo);
}

fn generate(process: &ProcessControlBlock, target: Option<(&Arc<TaskControlBlock>, usize)>, info: SignalInfo) -> SysResult<()> {
    let signo = info.signo;
    let mut inner = process.inner_exclusive_access();
    if let Some((task, tid)) = target {
        // A lookup can predate exec's TID handoff. Revalidate even signal 0
        // and group-wide SIGKILL/stop before acting on that stale identity.
        if task.linux_tid() != tid || task.inner_exclusive_access().exit_code.is_some() {
            return Err(Errno::ESRCH);
        }
    }
    if signo == 0 || inner.is_zombie {
        return Ok(());
    }
    let continued = match signo {
        18 => {
            for stop in 19..=22 {
                discard_pending(&mut inner, stop);
            }
            change_job_state(&mut inner, false, signo)
        }
        19..=22 => {
            discard_pending(&mut inner, 18);
            if signo == 19 {
                let parent = change_job_state(&mut inner, true, signo);
                drop(inner);
                report_job_state(process.getpid(), parent, true, signo);
                return Ok(());
            }
            None
        }
        _ => None,
    };
    if let Some((task, _)) = target.filter(|_| signo != 9) {
        let action = inner.signal_action(signo);
        if action.handler == 1 {
            drop(inner);
            report_job_state(process.getpid(), continued, false, signo);
            return Ok(());
        }
        let limit = if signo >= 32 { inner.resource_limits[RLIMIT_SIGPENDING][0] } else { usize::MAX };
        let uid = inner.uid;
        let interrupt = {
            let mut inner = task.inner_exclusive_access();
            let thread = &mut *inner;
            enqueue(&mut thread.pending_signals, &mut thread.signal_info, info,
                    Some((uid, limit)))?;
            thread.signal_mask & signal_bit(signo) == 0 && interrupts_for_action(action, signo)
        };
        if interrupt {
            interrupt_sleep(task);
        }
        wake_signal_fd_readers(&inner, signo);
    } else {
        queue_process_signal(&mut inner, info);
    }
    drop(inner);
    report_job_state(process.getpid(), continued, false, signo);
    Ok(())
}

pub(crate) fn send_process_signal(process: &ProcessControlBlock, signo: usize, pid: usize, uid: u32) {
    if process.getpid() == crate::task::IDLE_PID && signo > 0 && signo <= 64 {
        if process.inner_exclusive_access().signal_action(signo).handler == 0 {
            return;
        }
    }
    let _ = generate(process, None, SignalInfo::sender(signo, 0, pid, uid));
}

pub(crate) fn terminate_thread_group(process: &ProcessControlBlock) {
    // SIGKILL stops each sibling at a trap boundary and wakes interruptible waits.
    let _ = generate(process, None, SignalInfo::kernel(9));
}

pub fn sys_thread_kill(tgid: Option<i32>, tid: i32, signo: u32) -> SysResult {
    if tid <= 0 || tgid.map_or(false, |id| id <= 0) || signo > 64 {
        return Err(Errno::EINVAL);
    }
    let Some(task) = crate::task::tid2task(tid as usize) else { return Err(Errno::ESRCH) };
    let Some(process) = task.process.upgrade() else { return Err(Errno::ESRCH) };
    if tgid.map_or(false, |pid| pid as usize != process.getpid()) || task.inner_exclusive_access().exit_code.is_some() {
        return Err(Errno::ESRCH);
    }
    let caller = current_process();
    let (uid, euid, sid, can_kill) = {
        let cred = caller.inner_exclusive_access();
        (cred.uid, cred.euid, cred.sid.0, cred.caps[0][0] & (1 << 5) != 0)
    };
    if !can_kill && !Arc::ptr_eq(&caller, &process) {
        let target = process.inner_exclusive_access();
        let matches_uid = [target.uid, target.suid].contains(&uid)
            || [target.uid, target.suid].contains(&euid);
        if !matches_uid && !(signo == 18 && target.sid.0 == sid) {
            return Err(Errno::EPERM);
        }
    }
    generate(&process, Some((&task, tid as usize)), SignalInfo::sender(signo as usize, -6, caller.getpid(), uid))?;
    Ok(0)
}

fn take_signal(process: &mut ProcessControlBlockInner, thread: &mut TaskControlBlockInner, set: u64) -> Option<SignalInfo> {
    let pending = (thread.pending_signals | process.signal_pending) & set;
    if pending == 0 {
        return None;
    }
    let signo = pending.trailing_zeros() as usize + 1;
    if thread.pending_signals & signal_bit(signo) != 0 {
        Some(dequeue(&mut thread.pending_signals, &mut thread.signal_info, signo))
    } else {
        Some(dequeue(&mut process.signal_pending, &mut process.signal_info, signo))
    }
}

pub(super) fn take_pending_info(set: u64) -> Option<SignalInfo> {
    check_alarm();
    let process = current_process();
    let task = current_task().unwrap();
    let mut process_inner = process.inner_exclusive_access();
    let mut thread = task.inner_exclusive_access();
    take_signal(&mut process_inner, &mut thread, set & !UNBLOCKABLE)
}

/// Deliver due alarms even if the recipient has no runnable thread.
pub fn check_alarm() {
    let now_us = crate::timer::get_time_us() as u64;
    loop {
        let (key, process) = {
            let mut alarms = ALARMS.lock();
            let key = match alarms.keys().next() {
                Some(&key) if key.0 <= now_us => key,
                _ => return,
            };
            let proc = alarms.remove(&key).unwrap();
            (key, proc)
        };
        if let Some(process) = process.upgrade() {
            let (_, pid, which) = key;
            let mut rearm_ms = None;
            if which < 3 {
                let mut inner = process.inner_exclusive_access();
                let interval_us = inner.itimers[which][0];
                if interval_us > 0 {
                    let next = now_us.saturating_add(interval_us);
                    inner.itimers[which][1] = next;
                    ALARMS
                        .lock()
                        .insert((next, pid, which), Arc::downgrade(&process));
                    rearm_ms = Some(((interval_us + 999) / 1000).max(1) as usize);
                } else {
                    inner.itimers[which][1] = 0;
                }
                queue_process_signal(&mut inner, SignalInfo::kernel(ITIMER_SIGNALS[which]));
            } else if which == CPU_LIMIT_SOFT_TIMER {
                let mut inner = process.inner_exclusive_access();
                let next = now_us.saturating_add(1_000_000);
                inner.cpu_soft_deadline_us = next;
                ALARMS
                    .lock()
                    .insert((next, pid, CPU_LIMIT_SOFT_TIMER), Arc::downgrade(&process));
                rearm_ms = Some(1000);
                queue_process_signal(&mut inner, SignalInfo::kernel(24)); // SIGXCPU
            } else if which == CPU_LIMIT_HARD_TIMER {
                process.inner_exclusive_access().cpu_hard_deadline_us = 0;
                let _ = generate(&process, None, SignalInfo::kernel(9)); // SIGKILL
            }
            if let Some(ms) = rearm_ms {
                crate::timer::arm_within_ms(ms);
            }
        }
    }
}

pub(crate) fn current_wait_interrupted() -> bool {
    check_alarm();
    interrupts_wait(&current_task().unwrap(), crate::timer::get_time_ms())
}

/// Unlike normal interruptible waits, a published vfork (and exec's
/// convergence wait) can be abandoned only when this task is going to exit.
pub(crate) fn current_termination_pending() -> bool {
    let process = current_process();
    let task = current_task().unwrap();
    let group = process.inner_exclusive_access();
    group.group_exit.is_some() || group.exec_retires(&task)
        || task.inner_exclusive_access().pending_signals & signal_bit(9) != 0
}

fn queue_thread(info: SignalInfo) {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let thread = &mut *inner;
    let _ = enqueue(&mut thread.pending_signals, &mut thread.signal_info, info, None);
}

pub(crate) fn queue_current(signo: usize) {
    queue_thread(SignalInfo::kernel(signo));
}

pub(crate) fn queue_fault(signo: usize, code: i32, address: usize) {
    let process = current_process();
    let task = current_task().unwrap();
    let process_inner = process.inner_exclusive_access();
    let bit = signal_bit(signo);
    let blocked = task.inner_exclusive_access().signal_mask & bit != 0;
    let force_default = process_inner.sighand().unwrap().force_default(signo, blocked);
    let mut inner = task.inner_exclusive_access();
    let thread = &mut *inner;
    if force_default {
        thread.signal_mask &= !bit;
    }
    let _ = enqueue(
        &mut thread.pending_signals,
        &mut thread.signal_info,
        SignalInfo { signo, code, source: SignalSource::Fault(address) },
        None,
    );
}

pub(crate) fn interrupts_wait(task: &Arc<TaskControlBlock>, now_ms: usize) -> bool {
    let Some(process) = task.process.upgrade() else { return true };
    let process_inner = process.inner_exclusive_access();
    if process_inner.group_exit.is_some() || process_inner.exec_retires(task)
        || process_inner.signals.check_error().is_some()
    {
        return true;
    }
    let inner = task.inner_exclusive_access();
    let now_us = (now_ms as u64).saturating_mul(1000);
    let mut pending = inner.pending_signals | process_inner.signal_pending;
    for which in 0..3 {
        let d = process_inner.itimers[which][1];
        if d != 0 && d <= now_us {
            pending |= signal_bit(ITIMER_SIGNALS[which]);
        }
    }
    if process_inner.cpu_soft_deadline_us != 0 && process_inner.cpu_soft_deadline_us <= now_us {
        pending |= signal_bit(24);
    }
    if process_inner.cpu_hard_deadline_us != 0 && process_inner.cpu_hard_deadline_us <= now_us {
        pending |= signal_bit(9);
    }
    let ready = pending & !inner.signal_mask;
    drop(inner);
    process_inner.sighand().and_then(|table| table.first_matching(ready, interrupts_for_action)).is_some()
}

fn interrupts_for_action(action: SignalAction, signo: usize) -> bool {
    action.handler > 1 || (action.handler == 0 && (terminating_default(signo) || matches!(signo, 20..=22)))
}

pub(crate) fn check_fatal_current() {
    let (fatal, retiring) = {
        let process = current_process();
        let task = current_task().unwrap();
        let inner = process.inner_exclusive_access();
        let thread = task.inner_exclusive_access();
        let pending = (thread.pending_signals | inner.signal_pending) & !thread.signal_mask;
        drop(thread);
        let fatal = inner.group_exit.map(|_| 9).or_else(|| {
            inner.sighand().unwrap().first_matching(pending, |action, signo| {
                action.handler == 0 && terminating_default(signo)
            })
        });
        (fatal, inner.exec_retires(&task))
    };
    if let Some(signo) = fatal {
        crate::task::exit_current_by_signal(signo as i32);
    } else if retiring {
        crate::task::retire_current_for_exec();
    }
}

fn terminating_default(signo: usize) -> bool {
    !matches!(signo, 17..=23 | 28)
}

pub(crate) fn check_stop_or_fatal_current() {
    let task = current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let fast_clear = {
        let inner = process.inner_exclusive_access();
        let thread = task.inner_exclusive_access();
        inner.group_exit.is_none() && !inner.exec_retires(&task) && !inner.job_stopped
            && ((thread.pending_signals | inner.signal_pending) & !thread.signal_mask) == 0
    };
    drop((process, task));
    if !fast_clear {
        park_while_stopped();
        check_fatal_current();
    }
}

pub(crate) fn park_while_stopped() {
    loop {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        let task = current_task().unwrap();
        if inner.group_exit.is_some() || inner.exec_retires(&task) || !inner.job_stopped {
            return;
        }
        task.wake_permit.store(false, core::sync::atomic::Ordering::SeqCst);
        task.inner_exclusive_access().job_parked = true;
        drop(inner);
        drop((process, task));
        crate::task::park_current_unless_permitted();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Restart {
    pub pc: usize,
    pub args: [usize; 6],
    pub when_caught: bool,
}

impl Restart {
    fn apply(self) {
        use crate::arch::TrapFrameOps;
        let cx = crate::task::current_trap_cx();
        cx.set_pc(self.pc);
        cx.set_syscall_args(&self.args);
    }
}

pub(crate) fn with_signal_mask<T>(
    mask_ptr: usize,
    mask_size: usize,
    f: impl FnOnce() -> SysResult<T>,
) -> SysResult<T> {
    if mask_ptr == 0 {
        return f();
    }
    if mask_size != core::mem::size_of::<u64>() {
        return Err(Errno::EINVAL);
    }
    let token = current_user_token();
    let new_mask = try_read_user(token, mask_ptr as *const u64).ok_or(Errno::EFAULT)? & !UNBLOCKABLE;
    let task = current_task().unwrap();
    let old_mask = {
        let mut thread = task.inner_exclusive_access();
        let old = thread.signal_mask;
        thread.saved_signal_mask = Some(old);
        thread.signal_mask = new_mask;
        old
    };
    let result = f();
    if result.as_ref().err() != Some(&Errno::EINTR) {
        let mut thread = task.inner_exclusive_access();
        thread.signal_mask = thread.saved_signal_mask.take().unwrap_or(old_mask);
    }
    result
}

pub(crate) fn deliver_signal(restart: Option<Restart>) -> bool {
    if restart.is_none() {
        let task = current_task().unwrap();
        let process = task.process.upgrade().unwrap();
        let process_inner = process.inner_exclusive_access();
        let thread = task.inner_exclusive_access();
        if process_inner.group_exit.is_none() && !process_inner.exec_retires(&task)
            && !process_inner.job_stopped
            && process_inner.signal_pending == 0
            && thread.pending_signals == 0
            && thread.saved_signal_mask.is_none()
        {
            return !process_inner.signals.is_empty();
        }
    }
    loop {
        park_while_stopped();
        check_fatal_current();
        let process = current_process();
        let task = current_task().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        let mut thread = task.inner_exclusive_access();
        let active_mask = thread.signal_mask;
        let Some(info) = take_signal(&mut process_inner, &mut thread, !active_mask) else {
            if let Some(saved) = thread.saved_signal_mask.take() {
                thread.signal_mask = saved;
            }
            // A different thread may have accepted the process-directed signal.
            if let Some(restart) = restart { restart.apply(); }
            return !process_inner.signals.is_empty();
        };
        drop(thread);
        let action = process_inner.sighand().unwrap().take_for_delivery(info.signo);
        let restore_mask = if action.handler > 1 {
            let mut thread = task.inner_exclusive_access();
            let base_mask = thread.saved_signal_mask.take().unwrap_or(active_mask);
            let self_mask = if action.flags & SA_NODEFER == 0 { signal_bit(info.signo) } else { 0 };
            thread.signal_mask = (active_mask | action.mask | self_mask) & !UNBLOCKABLE;
            base_mask
        } else {
            active_mask
        };
        drop(process_inner);
        drop(task);
        if action.handler == 0 && matches!(info.signo, 19..=22) {
            set_job_state(&process, true, info.signo);
            continue;
        }
        if action.handler == 0 && terminating_default(info.signo) {
            drop(process);
            crate::task::exit_current_by_signal(info.signo as i32);
            unreachable!("exited task resumed");
        }
        if action.handler <= 1 {
            continue;
        }
        drop(process);
        if action.flags & SA_RESTART != 0 {
            if let Some(restart) = restart.filter(|restart| restart.when_caught) {
                restart.apply();
            }
        }
        if frame::install(action, info, restore_mask).is_none() {
            crate::task::exit_current_by_signal(11);
        }
        return true;
    }
}
