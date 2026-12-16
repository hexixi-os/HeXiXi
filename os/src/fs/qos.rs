//! I/O latency classes derived from the scheduler policy.
//!
//! The VFS and page-cache traits stay unchanged: block I/O always runs in the
//! calling task's context, so the storage layer can ask for the current class
//! without threading a parameter through every inode method.
//!
//! SCHED_BATCH (3) and SCHED_IDLE (5) are background work; every other policy
//! (SCHED_NORMAL and the privileged classes) keeps the foreground defaults.
//! A finer Critical/Normal split will arrive with the scheduler latency hints.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

const SCHED_BATCH: u32 = 3;
const SCHED_IDLE: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IoClass {
    Normal,
    Background,
}

pub(crate) const FOREGROUND_MAX_REQUEST: usize = 64 * 1024;
pub(crate) const BACKGROUND_MAX_REQUEST: usize = 16 * 1024;

impl IoClass {
    pub(crate) const fn from_sched_policy(policy: u32) -> Self {
        if matches!(policy, SCHED_BATCH | SCHED_IDLE) {
            Self::Background
        } else {
            Self::Normal
        }
    }

    pub(crate) const fn is_background(self) -> bool {
        matches!(self, Self::Background)
    }
}

/// Largest single device request for a class. Large requests are split
/// by the block layer so a bulk background transfer cannot monopolize a
/// hardware descriptor or delay a short foreground request.
pub(crate) const fn max_request_bytes(class: IoClass) -> usize {
    if class.is_background() {
        BACKGROUND_MAX_REQUEST
    } else {
        FOREGROUND_MAX_REQUEST
    }
}

/// Reads the current task's scheduling policy; boot/kernel contexts without a
/// task are treated as foreground so bring-up I/O is never throttled.
#[cfg(target_os = "none")]
pub(crate) fn current_io_class() -> IoClass {
    crate::task::current_task()
        .map(|task| IoClass::from_sched_policy(task.inner_exclusive_access().sched.policy))
        .unwrap_or(IoClass::Normal)
}

#[cfg(not(target_os = "none"))]
pub(crate) fn current_io_class() -> IoClass {
    IoClass::Normal
}

static FOREGROUND_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_THROTTLED: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_WORKER_PASSES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn record_block_request(class: IoClass) {
    if class.is_background() {
        BACKGROUND_REQUESTS.fetch_add(1, Ordering::Relaxed);
    } else {
        FOREGROUND_REQUESTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// A background submission was held back because the device's background
/// in-flight budget was full.
pub(crate) fn record_background_throttled() {
    BACKGROUND_THROTTLED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_background_worker_pass() {
    BACKGROUND_WORKER_PASSES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn snapshot() -> Vec<u8> {
    alloc::format!(
        concat!(
            "foreground_requests={}\nbackground_requests={}\nbackground_throttled={}\n",
            "foreground_max_request={}\nbackground_max_request={}\n",
            "background_worker_passes={}\n",
        ),
        FOREGROUND_REQUESTS.load(Ordering::Relaxed),
        BACKGROUND_REQUESTS.load(Ordering::Relaxed),
        BACKGROUND_THROTTLED.load(Ordering::Relaxed),
        FOREGROUND_MAX_REQUEST,
        BACKGROUND_MAX_REQUEST,
        BACKGROUND_WORKER_PASSES.load(Ordering::Relaxed),
    )
    .into_bytes()
}
