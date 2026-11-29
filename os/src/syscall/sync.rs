use super::user_abi::{read_abi, write_abi};
use hx_abi::{
    Errno, SysResult, Timespec, CLOCK_BOOTTIME, CLOCK_BOOTTIME_ALARM, CLOCK_MONOTONIC,
    CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC_RAW, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_REALTIME_ALARM, CLOCK_REALTIME_COARSE, CLOCK_TAI, CLOCK_THREAD_CPUTIME_ID,
    NSEC_PER_SEC,
};
use crate::sync::{Condvar, Mutex, MutexBlocking, MutexSpin, Semaphore};
use crate::task::{block_current_and_run_next, current_process, current_task};
use crate::timer::{add_timer, get_time_ms};
use alloc::sync::Arc;

pub fn sys_sleep(ms: usize) -> SysResult {
    crate::console::flush_current_tty();
    let expire_ms = get_time_ms() + ms;
    let task = current_task().unwrap();
    add_timer(expire_ms, task);
    block_current_and_run_next();
    Ok(0)
}

pub fn sys_mutex_create(blocking: bool) -> SysResult {
    let process = current_process();
    let mutex: Option<Arc<dyn Mutex>> = if !blocking {
        Some(Arc::new(MutexSpin::new()))
    } else {
        Some(Arc::new(MutexBlocking::new()))
    };
    let mut process_inner = process.inner_exclusive_access();
    if let Some(id) = process_inner
        .mutex_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.mutex_list[id] = mutex;
        Ok(id as usize)
    } else {
        process_inner.mutex_list.push(mutex);
        Ok(process_inner.mutex_list.len() - 1)
    }
}

pub fn sys_mutex_lock(mutex_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    mutex.lock();
    Ok(0)
}

pub fn sys_mutex_unlock(mutex_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    mutex.unlock();
    Ok(0)
}

pub fn sys_semaphore_create(res_count: usize) -> SysResult {
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .semaphore_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.semaphore_list[id] = Some(Arc::new(Semaphore::new(res_count)));
        id
    } else {
        process_inner
            .semaphore_list
            .push(Some(Arc::new(Semaphore::new(res_count))));
        process_inner.semaphore_list.len() - 1
    };
    Ok(id as usize)
}

pub fn sys_semaphore_up(sem_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    sem.up();
    Ok(0)
}

pub fn sys_semaphore_down(sem_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    sem.down();
    Ok(0)
}

pub fn sys_condvar_create(_arg: usize) -> SysResult {
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .condvar_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.condvar_list[id] = Some(Arc::new(Condvar::new()));
        id
    } else {
        process_inner
            .condvar_list
            .push(Some(Arc::new(Condvar::new())));
        process_inner.condvar_list.len() - 1
    };
    Ok(id as usize)
}

pub fn sys_condvar_signal(condvar_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    drop(process_inner);
    condvar.signal();
    Ok(0)
}

pub fn sys_condvar_wait(condvar_id: usize, mutex_id: usize) -> SysResult {
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    condvar.wait(mutex);
    Ok(0)
}

fn sleep_until_ns(expire_ns: usize, rem: usize) -> SysResult {
    loop {
        crate::task::check_kill_current();
        let now_ns = crate::timer::get_time_ns();
        if now_ns >= expire_ns {
            return Ok(0);
        }
        if super::signal::current_wait_interrupted() {
            if rem != 0 {
                let left_ns = expire_ns.saturating_sub(crate::timer::get_time_ns());
                let token = crate::task::current_user_token();
                let _ = write_abi(token, rem as *mut u8, &Timespec::from_nanos(left_ns as u64));
            }
            return Err(Errno::EINTR);
        }
        let wake_ms = (expire_ns + 999_999) / 1_000_000;
        crate::console::flush_current_tty();
        let task = current_task().unwrap();
        add_timer(wake_ms.max(get_time_ms() + 1), task);
        block_current_and_run_next();
    }
}

fn read_clock_request(ptr: *const u8) -> SysResult<u64> {
    let time = read_abi::<Timespec>(crate::task::current_user_token(), ptr)?;
    if time.tv_sec >= i64::MAX / NSEC_PER_SEC as i64 {
        return Err(Errno::EINVAL);
    }
    time.to_nanos_checked()
}

/// Linux nanosleep(101)：参数是 struct timespec { i64 sec; i64 nsec; }
/// 兼容旧写法：参数很小（< 4096）时按毫秒处理
pub fn sys_nanosleep(req: usize, rem: usize) -> SysResult {
    if (1..4096).contains(&req) {
        return sys_sleep(req);
    }
    let dur_ns = match read_clock_request(req as *const u8) {
        Ok(ns) => ns as usize,
        Err(err) => return Err(err),
    };
    sleep_until_ns(crate::timer::get_time_ns().saturating_add(dur_ns), rem)
}

fn resolve_clock_ns(clockid: i32) -> SysResult<u64> {
    match clockid {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE | CLOCK_REALTIME_ALARM | CLOCK_TAI => Ok(crate::timer::get_realtime_ns()),
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME
        | CLOCK_BOOTTIME_ALARM | CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => Ok(crate::timer::get_time_ns() as u64),
        _ if clockid < 0 => {
            // Dynamic process/thread CPU clock encoding: (~clockid) >> 3 == pid/tid, low 3 bits < 6
            let low = clockid & 7;
            if low >= 6 {
                return Err(Errno::EINVAL);
            }
            let id = ((!clockid) >> 3) as usize;
            if id != 0 {
                let per_thread = (low & 4) != 0;
                let exists = if per_thread {
                    crate::task::tid2task(id).is_some()
                } else {
                    crate::task::pid2process(id).map_or(false, |p| !p.inner_exclusive_access().is_zombie)
                };
                if !exists {
                    return Err(Errno::EINVAL);
                }
            }
            Ok(crate::timer::get_time_ns() as u64)
        }
        _ => Err(Errno::EINVAL),
    }
}

/// clock_settime(112)：支持 CLOCK_REALTIME(0)
pub fn sys_clock_settime(clockid: i32, tp: *const u8) -> SysResult {
    if clockid != CLOCK_REALTIME {
        return Err(Errno::EINVAL);
    }
    let target_ns = match read_clock_request(tp) {
        Ok(ns) => ns,
        Err(err) => return Err(err),
    };
    if current_process().inner_exclusive_access().euid != 0 {
        return Err(Errno::EPERM); // EPERM
    }
    crate::timer::set_realtime_ns(target_ns);
    Ok(0)
}

/// clock_gettime(113)：填 timespec 的秒/纳秒
pub fn sys_clock_gettime(clockid: i32, tp: *mut u8) -> SysResult {
    let ns = match resolve_clock_ns(clockid) {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    let time = Timespec::from_nanos(ns);
    write_abi(crate::task::current_user_token(), tp, &time).map(|()| 0)
}

/// clock_getres(114)：报告 1ns 分辨率
pub fn sys_clock_getres(clockid: i32, ts: *mut u8) -> SysResult {
    if let Err(e) = resolve_clock_ns(clockid) {
        return Err(e);
    }
    if ts.is_null() {
        return Ok(0);
    }
    let time = Timespec::new(0, 1);
    write_abi(crate::task::current_user_token(), ts, &time).map(|()| 0)
}

/// clock_nanosleep(115)：支持相对睡眠与 TIMER_ABSTIME，可被信号唤醒中断
pub fn sys_clock_nanosleep(clockid: i32, flags: usize, req: *const u8, rem: usize) -> SysResult {
    const TIMER_ABSTIME: usize = 1;
    // POSIX/Linux: CLOCK_THREAD_CPUTIME_ID(3) returns EINVAL; COARSE/MONOTONIC_RAW return EOPNOTSUPP(-95)
    match clockid {
        CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_PROCESS_CPUTIME_ID | CLOCK_BOOTTIME
        | CLOCK_REALTIME_ALARM | CLOCK_BOOTTIME_ALARM | CLOCK_TAI => {}
        CLOCK_MONOTONIC_RAW | CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => return Err(Errno::EOPNOTSUPP),
        _ => return Err(Errno::EINVAL),
    }
    if flags & !TIMER_ABSTIME != 0 {
        return Err(Errno::EINVAL);
    }
    let req_ns = match read_clock_request(req) {
        Ok(ns) => ns,
        Err(err) => return Err(err),
    };
    let (deadline_ns, out_rem) = if flags & TIMER_ABSTIME != 0 {
        let now_clock = if matches!(clockid, CLOCK_REALTIME | CLOCK_REALTIME_ALARM | CLOCK_TAI) {
            crate::timer::get_realtime_ns()
        } else {
            crate::timer::get_time_ns() as u64
        };
        if req_ns <= now_clock {
            return Ok(0);
        }
        let delta_ns = (req_ns - now_clock) as usize;
        (crate::timer::get_time_ns().saturating_add(delta_ns), 0)
    } else {
        (crate::timer::get_time_ns().saturating_add(req_ns as usize), rem)
    };
    sleep_until_ns(deadline_ns, out_rem)
}
