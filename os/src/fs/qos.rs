//! I/O latency classes derived from the scheduler policy.
//!
//! The VFS and page-cache traits stay unchanged: block I/O always runs in the
//! calling task's context, so the storage layer can ask for the current class
//! without threading a parameter through every inode method.
//!
//! SCHED_BATCH (3) and SCHED_IDLE (5) are background work. RT/DEADLINE
//! policies and fair tasks with a negative latency_nice hint are Critical;
//! every remaining policy keeps the Normal foreground defaults.
//!
//! Experimental ablation switches (bitmask, default 0 = full mechanism):
//!   bit 0: ignore CPU slice hints in the scheduler (IoClass derivation stays)
//!   bit 1: flatten the block layer (no class queues/quotas/request caps)
//!   bit 2: disable dirty class reservation, class-ordered writeback and
//!          fsync foreground priority (a global dirty budget still applies)
//! The switches live in `/proc/sys/kernel/qos_ablation` and exist only so the
//! evaluation can attribute an effect to one layer. They are not a stable
//! user-facing control API.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SCHED_BATCH: u32 = 3;
const SCHED_IDLE: u32 = 5;

/// Ordered from lowest to highest latency priority: ordering helps the block
/// queue and dirty accounting compare classes with `max`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum IoClass {
    Background,
    Normal,
    Critical,
}

pub(crate) const FOREGROUND_MAX_REQUEST: usize = 64 * 1024;
pub(crate) const BACKGROUND_MAX_REQUEST: usize = 16 * 1024;
pub(crate) const CRITICAL_MAX_REQUEST: usize = FOREGROUND_MAX_REQUEST;

// ---------------------------------------------------------------------------
// Experimental per-layer ablation switches.
// ---------------------------------------------------------------------------

pub(crate) const ABLATE_CPU_SCHED: usize = 1 << 0;
pub(crate) const ABLATE_BLOCK_QOS: usize = 1 << 1;
pub(crate) const ABLATE_DIRTY_QOS: usize = 1 << 2;
/// WP2/H4 independent ablation: keep dirty reservation/class-ordered
/// writeback but make background batches hold the inode writeback reservation
/// for a whole batch (foreground fsync/msync waits the batch instead of one
/// page). Used only by the H4 foreground-priority experiment.
pub(crate) const ABLATE_FSYNC_PRIORITY: usize = 1 << 3;
pub(crate) const ABLATE_ALL: usize =
    ABLATE_CPU_SCHED | ABLATE_BLOCK_QOS | ABLATE_DIRTY_QOS | ABLATE_FSYNC_PRIORITY;

static ABLATION_MASK: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn ablation_mask() -> usize {
    ABLATION_MASK.load(Ordering::Relaxed)
}

/// Install an ablation mask. Returns false (and changes nothing) for bits
/// outside [`ABLATE_ALL`].
pub(crate) fn set_ablation_mask(mask: usize) -> bool {
    if mask & !ABLATE_ALL != 0 {
        return false;
    }
    ABLATION_MASK.store(mask, Ordering::Relaxed);
    true
}

/// CPU scheduling hints (`latency_nice`, `sched_runtime`, BATCH slice) active.
pub(crate) fn cpu_class_enabled() -> bool {
    ablation_mask() & ABLATE_CPU_SCHED == 0
}

/// Block-layer class queues, inflight quotas and request caps active.
pub(crate) fn block_class_enabled() -> bool {
    ablation_mask() & ABLATE_BLOCK_QOS == 0
}

/// Dirty reservation, class-ordered writeback and fsync foreground priority.
pub(crate) fn dirty_class_enabled() -> bool {
    ablation_mask() & ABLATE_DIRTY_QOS == 0
}

/// Per-page background yielding / fsync foreground priority active. Disabled
/// implicitly when the whole dirty layer is ablated (bit 2), or explicitly by
/// the independent H4 bit 3.
pub(crate) fn fsync_priority_enabled() -> bool {
    ablation_mask() & (ABLATE_DIRTY_QOS | ABLATE_FSYNC_PRIORITY) == 0
}

/// Class the block layer should *schedule with*. Accounting still uses the
/// caller's derived class separately so a disabled block layer shows that
/// every request was treated as Normal.
pub(crate) const fn block_sched_class(class: IoClass, enabled: bool) -> IoClass {
    if enabled {
        class
    } else {
        IoClass::Normal
    }
}

// ---------------------------------------------------------------------------
// Class derivation.
// ---------------------------------------------------------------------------

impl IoClass {
    pub(crate) const fn from_sched(policy: u32, latency_nice: i32) -> Self {
        if matches!(policy, SCHED_BATCH | SCHED_IDLE) {
            Self::Background
        } else if matches!(policy, 1 | 2 | 6) || latency_nice < 0 {
            Self::Critical
        } else {
            Self::Normal
        }
    }

    pub(crate) const fn is_background(self) -> bool {
        matches!(self, Self::Background)
    }

    pub(crate) const fn is_critical(self) -> bool {
        matches!(self, Self::Critical)
    }

    pub(crate) const fn order_code(self) -> u8 {
        match self {
            Self::Background => 1,
            Self::Normal => 2,
            Self::Critical => 3,
        }
    }

    pub(crate) const fn from_order_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Background),
            2 => Some(Self::Normal),
            3 => Some(Self::Critical),
            _ => None,
        }
    }
}

/// Largest single device request for a class. Large requests are split
/// by the block layer so a bulk background transfer cannot monopolize a
/// hardware descriptor or delay a short foreground request. With the block
/// layer ablated every class uses the same 64 KiB cap.
pub(crate) fn max_request_bytes(class: IoClass) -> usize {
    if !block_class_enabled() {
        return FOREGROUND_MAX_REQUEST;
    }
    if class.is_background() {
        BACKGROUND_MAX_REQUEST
    } else if class.is_critical() {
        CRITICAL_MAX_REQUEST
    } else {
        FOREGROUND_MAX_REQUEST
    }
}

/// Reads the current task's scheduling policy; boot/kernel contexts without a
/// task are treated as foreground so bring-up I/O is never throttled.
#[cfg(target_os = "none")]
pub(crate) fn current_io_class() -> IoClass {
    crate::task::current_task()
        .map(|task| {
            let override_code = task.io_class_override.load(Ordering::Relaxed);
            if let Some(class) = IoClass::from_order_code(override_code) {
                return class;
            }
            let inner = task.inner_exclusive_access();
            IoClass::from_sched(inner.sched.policy, inner.sched.latency_nice)
        })
        .unwrap_or(IoClass::Normal)
}

/// Install the submitting task's I/O class while the EXT4 worker runs a job.
/// The previous encoded override (0 when none) is returned for restoration.
#[cfg(target_os = "none")]
pub(crate) fn enter_worker_io_class(class: IoClass) -> u8 {
    crate::task::current_task()
        .map(|task| {
            task.io_class_override
                .swap(class.order_code(), Ordering::Relaxed)
        })
        .unwrap_or(0)
}

#[cfg(target_os = "none")]
pub(crate) fn restore_worker_io_class(previous: u8) {
    if let Some(task) = crate::task::current_task() {
        task.io_class_override.store(previous, Ordering::Relaxed);
    }
}

#[cfg(not(target_os = "none"))]
pub(crate) fn current_io_class() -> IoClass {
    IoClass::Normal
}

// ---------------------------------------------------------------------------
// Block-layer request counters.
// ---------------------------------------------------------------------------

static FOREGROUND_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static CRITICAL_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_THROTTLED: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_WORKER_PASSES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn record_inline_flush_attempt() {
    INLINE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn record_inline_flush_success() {
    INLINE_SUCCESS.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn record_inline_flush_busy_fallback() {
    INLINE_BUSY_FALLBACK.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn record_inline_flush_shape_fallback() {
    INLINE_SHAPE_FALLBACK.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_block_request(class: IoClass) {
    match class {
        IoClass::Background => {
            BACKGROUND_REQUESTS.fetch_add(1, Ordering::Relaxed);
        }
        IoClass::Normal => {
            FOREGROUND_REQUESTS.fetch_add(1, Ordering::Relaxed);
        }
        IoClass::Critical => {
            CRITICAL_REQUESTS.fetch_add(1, Ordering::Relaxed);
        }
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

// ---------------------------------------------------------------------------
// Dirty / writeback mechanism counters (WP1 observability).
// ---------------------------------------------------------------------------

static DIRTY_THROTTLE_BACKGROUND: AtomicUsize = AtomicUsize::new(0);
static DIRTY_THROTTLE_NORMAL: AtomicUsize = AtomicUsize::new(0);
static DIRTY_THROTTLE_CRITICAL: AtomicUsize = AtomicUsize::new(0);
static CRITICAL_OVER_BUDGET: AtomicUsize = AtomicUsize::new(0);
static DIRTY_OWNER_DOWNGRADES: AtomicUsize = AtomicUsize::new(0);

static RESERVATION_FOREGROUND_IMMEDIATE: AtomicUsize = AtomicUsize::new(0);
static RESERVATION_FOREGROUND_WAITS: AtomicUsize = AtomicUsize::new(0);
static RESERVATION_BACKGROUND_TAKEN: AtomicUsize = AtomicUsize::new(0);
static RESERVATION_BACKGROUND_YIELDS: AtomicUsize = AtomicUsize::new(0);

static INLINE_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
static INLINE_SUCCESS: AtomicUsize = AtomicUsize::new(0);
static INLINE_BUSY_FALLBACK: AtomicUsize = AtomicUsize::new(0);
static INLINE_SHAPE_FALLBACK: AtomicUsize = AtomicUsize::new(0);

static WRITEBACK_BACKGROUND: AtomicUsize = AtomicUsize::new(0);
static WRITEBACK_NORMAL: AtomicUsize = AtomicUsize::new(0);
static WRITEBACK_CRITICAL: AtomicUsize = AtomicUsize::new(0);
static WRITEBACK_ORDER: AtomicU64 = AtomicU64::new(0);
static WRITEBACK_EVENTS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn record_dirty_throttle(class: IoClass) {
    match class {
        IoClass::Background => DIRTY_THROTTLE_BACKGROUND.fetch_add(1, Ordering::Relaxed),
        IoClass::Normal => DIRTY_THROTTLE_NORMAL.fetch_add(1, Ordering::Relaxed),
        IoClass::Critical => DIRTY_THROTTLE_CRITICAL.fetch_add(1, Ordering::Relaxed),
    };
}

pub(crate) fn record_critical_over_budget() {
    CRITICAL_OVER_BUDGET.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_owner_downgrade() {
    DIRTY_OWNER_DOWNGRADES.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)] // host ext4_probe assertions
pub(crate) fn dirty_owner_downgrades() -> usize {
    DIRTY_OWNER_DOWNGRADES.load(Ordering::Relaxed)
}

pub(crate) fn record_foreground_reservation_immediate() {
    RESERVATION_FOREGROUND_IMMEDIATE.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_foreground_reservation_wait() {
    RESERVATION_FOREGROUND_WAITS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_background_reservation_taken() {
    RESERVATION_BACKGROUND_TAKEN.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_background_reservation_yield() {
    RESERVATION_BACKGROUND_YIELDS.fetch_add(1, Ordering::Relaxed);
}

/// One page finished writeback under `class`. Also append the class to a
/// lock-free 32-entry FIFO encoded as 2-bit symbols (1=B, 2=N, 3=C) in a
/// wrapping u64, so "actual writeback order" is observable, not inferred.
pub(crate) fn record_writeback_page(class: IoClass) {
    match class {
        IoClass::Background => {
            WRITEBACK_BACKGROUND.fetch_add(1, Ordering::Relaxed);
        }
        IoClass::Normal => {
            WRITEBACK_NORMAL.fetch_add(1, Ordering::Relaxed);
        }
        IoClass::Critical => {
            WRITEBACK_CRITICAL.fetch_add(1, Ordering::Relaxed);
        }
    }
    let code = u64::from(class.order_code());
    let _ = WRITEBACK_ORDER.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
        Some((old << 2) | code)
    });
    WRITEBACK_EVENTS.fetch_add(1, Ordering::Relaxed);
}

fn writeback_recent_order() -> alloc::string::String {
    use alloc::string::String;
    let events = WRITEBACK_EVENTS.load(Ordering::Relaxed);
    let encoded = WRITEBACK_ORDER.load(Ordering::Relaxed);
    let visible = events.min(32);
    let mut out = String::with_capacity(visible);
    for slot in (0..visible).rev() {
        let code = (encoded >> (slot * 2)) & 0b11;
        out.push(match code {
            1 => 'B',
            2 => 'N',
            3 => 'C',
            _ => '?',
        });
    }
    out
}

/// Runtime view of the QoS counters, appended after the original `/proc/io_qos`
/// fields so existing parsers keep working.
pub(crate) fn snapshot() -> Vec<u8> {
    let mask = ablation_mask();
    alloc::format!(
        concat!(
            "foreground_requests={}\nbackground_requests={}\ncritical_requests={}\n",
            "background_throttled={}\n",
            "foreground_max_request={}\nbackground_max_request={}\ncritical_max_request={}\n",
            "background_worker_passes={}\n",
            "inline_flush_attempts={}\ninline_flush_success={}\ninline_flush_busy_fallback={}\ninline_flush_shape_fallback={}\n",
            "ablation_mask={}\ncpu_class_enabled={}\nblock_class_enabled={}\ndirty_class_enabled={}\nfsync_priority_enabled={}\n",
            "dirty_throttle_background={}\ndirty_throttle_normal={}\ndirty_throttle_critical={}\n",
            "critical_over_budget={}\ndirty_owner_downgrades={}\n",
            "reservation_foreground_immediate={}\nreservation_foreground_waits={}\n",
            "reservation_background_taken={}\nreservation_background_yields={}\n",
            "writeback_pages_background={}\nwriteback_pages_normal={}\nwriteback_pages_critical={}\n",
            "writeback_recent_order={}\n",
        ),
        FOREGROUND_REQUESTS.load(Ordering::Relaxed),
        BACKGROUND_REQUESTS.load(Ordering::Relaxed),
        CRITICAL_REQUESTS.load(Ordering::Relaxed),
        BACKGROUND_THROTTLED.load(Ordering::Relaxed),
        max_request_bytes(IoClass::Normal),
        max_request_bytes(IoClass::Background),
        max_request_bytes(IoClass::Critical),
        BACKGROUND_WORKER_PASSES.load(Ordering::Relaxed),
        INLINE_ATTEMPTS.load(Ordering::Relaxed),
        INLINE_SUCCESS.load(Ordering::Relaxed),
        INLINE_BUSY_FALLBACK.load(Ordering::Relaxed),
        INLINE_SHAPE_FALLBACK.load(Ordering::Relaxed),
        mask,
        usize::from(cpu_class_enabled()),
        usize::from(block_class_enabled()),
        usize::from(dirty_class_enabled()),
        usize::from(fsync_priority_enabled()),
        DIRTY_THROTTLE_BACKGROUND.load(Ordering::Relaxed),
        DIRTY_THROTTLE_NORMAL.load(Ordering::Relaxed),
        DIRTY_THROTTLE_CRITICAL.load(Ordering::Relaxed),
        CRITICAL_OVER_BUDGET.load(Ordering::Relaxed),
        DIRTY_OWNER_DOWNGRADES.load(Ordering::Relaxed),
        RESERVATION_FOREGROUND_IMMEDIATE.load(Ordering::Relaxed),
        RESERVATION_FOREGROUND_WAITS.load(Ordering::Relaxed),
        RESERVATION_BACKGROUND_TAKEN.load(Ordering::Relaxed),
        RESERVATION_BACKGROUND_YIELDS.load(Ordering::Relaxed),
        WRITEBACK_BACKGROUND.load(Ordering::Relaxed),
        WRITEBACK_NORMAL.load(Ordering::Relaxed),
        WRITEBACK_CRITICAL.load(Ordering::Relaxed),
        writeback_recent_order(),
    )
    .into_bytes()
}
