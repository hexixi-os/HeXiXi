use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::fmt;
use hx_abi::{Errno, SysResult};

use crate::hooks;
#[cfg(not(feature = "lockdep"))]
use crate::current_irq_depth;
use crate::IrqSpinLock;

bitflags::bitflags! {
    /// Unified readiness bitmask matching POSIX `poll` / Linux `epoll` event flags
    /// (`docs/ARCHITECTURE.md` §3.2).
    #[derive(Default)]
    pub struct PollEvents: u32 {
        const IN    = 0x0001;
        const PRI   = 0x0002;
        const OUT   = 0x0004;
        const ERR   = 0x0008;
        const HUP   = 0x0010;
        const NVAL  = 0x0020;
        const RDHUP = 0x2000;
    }
}

/// Callback invoked when a [`WaitQueue`] signals readiness.
///
/// Implementations must be IRQ-safe (must not acquire `SleepMutex` or allocate large buffers;
/// only Level 6/7 `IrqSpinLock` operations are permitted inside `wake`).
pub trait WakeCallback: Send + Sync {
    fn wake(&self, events: PollEvents);
}

struct WaitEntry {
    id: u64,
    events: PollEvents,
    one_shot: bool,
    callback: Arc<dyn WakeCallback>,
}

struct WaitQueueState {
    next_id: u64,
    entries: VecDeque<WaitEntry>,
}

impl WaitQueueState {
    fn new() -> Self {
        Self {
            next_id: 1,
            entries: VecDeque::new(),
        }
    }

    fn insert(
        &mut self,
        events: PollEvents,
        one_shot: bool,
        callback: Arc<dyn WakeCallback>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.entries.push_back(WaitEntry {
            id,
            events,
            one_shot,
            callback,
        });
        id
    }

    fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }
}

#[inline]
fn entry_matches(watched: PollEvents, fired: PollEvents) -> bool {
    if fired.is_empty() {
        return true;
    }
    // Per POSIX poll/epoll semantics, ERR, HUP, and NVAL always notify registered waiters.
    let effective = watched | PollEvents::ERR | PollEvents::HUP | PollEvents::NVAL;
    effective.intersects(fired)
}

/// Auto-unregistering registration handle returned by [`WaitQueue::register_callback`].
///
/// Dropping `WaitToken` removes the callback from its `WaitQueue` if still registered.
pub struct WaitToken {
    queue: Weak<IrqSpinLock<WaitQueueState>>,
    id: u64,
}

impl WaitToken {
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Explicitly cancels and drops this registration.
    #[inline]
    pub fn cancel(self) {
        drop(self);
    }
}

impl fmt::Debug for WaitToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitToken").field("id", &self.id).finish()
    }
}

impl Drop for WaitToken {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.upgrade() {
            queue.lock().remove(self.id);
        }
    }
}

/// Callback-based wait queue protected by a Level 6 [`IrqSpinLock`] (`docs/ARCHITECTURE.md` §3.2).
///
/// Safe to wake from both syscall context and interrupt handlers: callbacks are collected
/// in fixed-size stack batches and invoked *after* releasing the internal spinlock, avoiding
/// both heap allocation in IRQ context and lock-order inversions.
#[derive(Clone)]
pub struct WaitQueue {
    inner: Arc<IrqSpinLock<WaitQueueState>>,
}

impl WaitQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(IrqSpinLock::new_leveled(WaitQueueState::new(), 6, "WaitQueue")),
        }
    }

    /// Returns the number of currently registered waiters/callbacks.
    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    /// Returns `true` if no waiters or callbacks are currently registered.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().entries.is_empty()
    }

    /// Registers a persistent callback (used by `epoll` / `ppoll`) and returns a [`WaitToken`]
    /// that automatically unregisters the callback when dropped.
    pub fn register_callback(&self, events: PollEvents, cb: Arc<dyn WakeCallback>) -> WaitToken {
        let id = self.inner.lock().insert(events, false, cb);
        WaitToken {
            queue: Arc::downgrade(&self.inner),
            id,
        }
    }

    /// Registers a one-shot callback that is automatically removed on its first matching wakeup
    /// (or when the returned [`WaitToken`] is dropped).
    pub fn register_oneshot(&self, events: PollEvents, cb: Arc<dyn WakeCallback>) -> WaitToken {
        let id = self.inner.lock().insert(events, true, cb);
        WaitToken {
            queue: Arc::downgrade(&self.inner),
            id,
        }
    }

    /// Blocks the current task until `cond()` becomes `true`, a signal interrupts (`EINTR`),
    /// or `timeout_ns` expires (`ETIMEDOUT`).
    pub fn wait_until<F>(&self, timeout_ns: Option<u64>, mut cond: F) -> SysResult<()>
    where
        F: FnMut() -> bool,
    {
        self.wait_until_inner(timeout_ns, true, &mut cond)
    }

    /// Uninterruptible variant of [`WaitQueue::wait_until`] used by kernel-internal
    /// synchronization such as [`crate::SleepMutex::lock`].
    pub fn wait_until_uninterruptible<F>(&self, mut cond: F)
    where
        F: FnMut() -> bool,
    {
        let _ = self.wait_until_inner(None, false, &mut cond);
    }

    fn wait_until_inner<F>(
        &self,
        timeout_ns: Option<u64>,
        interruptible: bool,
        cond: &mut F,
    ) -> SysResult<()>
    where
        F: FnMut() -> bool,
    {
        #[cfg(feature = "lockdep")]
        crate::lockdep::assert_can_block("WaitQueue::wait_until");
        #[cfg(not(feature = "lockdep"))]
        debug_assert_eq!(
            current_irq_depth(),
            0,
            "ARCHITECTURE.md Redline 1 violation: cannot sleep in WaitQueue while holding a spinlock"
        );

        if cond() {
            return Ok(());
        }
        if timeout_ns == Some(0) {
            return Err(Errno::ETIMEDOUT);
        }

        let deadline_ns = timeout_ns.map(|d| hooks::monotonic_time_ns().saturating_add(d));

        loop {
            if interruptible && hooks::check_interrupted() {
                return Err(Errno::EINTR);
            }

            let waker = match hooks::current_waker() {
                Some(w) => w,
                None => {
                    if cond() {
                        return Ok(());
                    }
                    if let Some(dl) = deadline_ns {
                        if hooks::monotonic_time_ns() >= dl {
                            return Err(Errno::ETIMEDOUT);
                        }
                    }
                    core::hint::spin_loop();
                    continue;
                }
            };

            // Register BEFORE re-evaluating `cond()` so no concurrent wakeup can be lost.
            let token = self.register_oneshot(PollEvents::all(), waker);

            if cond() {
                return Ok(());
            }
            if interruptible && hooks::check_interrupted() {
                return Err(Errno::EINTR);
            }

            let remaining_ns = match deadline_ns {
                Some(dl) => {
                    let now = hooks::monotonic_time_ns();
                    if now >= dl {
                        return if cond() {
                            Ok(())
                        } else {
                            Err(Errno::ETIMEDOUT)
                        };
                    }
                    Some(dl - now)
                }
                None => None,
            };

            match hooks::park_current(remaining_ns, interruptible, token) {
                Ok(()) => {
                    if cond() {
                        return Ok(());
                    }
                }
                Err(Errno::ETIMEDOUT) => {
                    return if cond() {
                        Ok(())
                    } else {
                        Err(Errno::ETIMEDOUT)
                    };
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Wakes the first registered entry matching `events`, returning `true` if one was notified.
    pub fn wake_one(&self, events: PollEvents) -> bool {
        let target = {
            let mut state = self.inner.lock();
            let pos = state
                .entries
                .iter()
                .position(|e| entry_matches(e.events, events));
            match pos {
                Some(idx) => {
                    if state.entries[idx].one_shot {
                        let entry = state.entries.remove(idx).unwrap();
                        Some(entry.callback)
                    } else {
                        Some(Arc::clone(&state.entries[idx].callback))
                    }
                }
                None => None,
            }
        };

        if let Some(cb) = target {
            cb.wake(events);
            true
        } else {
            false
        }
    }

    /// Wakes all currently registered entries matching `events`.
    ///
    /// Uses an 8-slot stack batch so zero heap allocation occurs even in IRQ handlers,
    /// and invokes callbacks outside the internal `IrqSpinLock`.
    pub fn wake_all(&self, events: PollEvents) {
        const BATCH_SIZE: usize = 8;

        // Snapshot the registration boundary with the first batch. Later
        // batches must not pick up registrations made by wake callbacks.
        let mut boundary = None;
        let mut min_id = 0u64;

        loop {
            let mut batch: [Option<Arc<dyn WakeCallback>>; BATCH_SIZE] =
                [None, None, None, None, None, None, None, None];
            let mut count = 0usize;
            let mut has_more = false;

            {
                let mut state = self.inner.lock();
                let max_id = *boundary.get_or_insert(state.next_id);
                let mut i = 0usize;
                while i < state.entries.len() {
                    let entry_id = state.entries[i].id;
                    if entry_id < min_id || entry_id >= max_id {
                        i += 1;
                        continue;
                    }
                    if !entry_matches(state.entries[i].events, events) {
                        i += 1;
                        continue;
                    }
                    if count == BATCH_SIZE {
                        has_more = true;
                        break;
                    }
                    min_id = entry_id.saturating_add(1);
                    if state.entries[i].one_shot {
                        let removed = state.entries.remove(i).unwrap();
                        batch[count] = Some(removed.callback);
                    } else {
                        batch[count] = Some(Arc::clone(&state.entries[i].callback));
                        i += 1;
                    }
                    count += 1;
                }
            }

            for slot in batch.iter_mut().take(count) {
                if let Some(cb) = slot.take() {
                    cb.wake(events);
                }
            }

            if !has_more {
                break;
            }
        }
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WaitQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitQueue")
            .field("len", &self.len())
            .finish()
    }
}

/// Unified event-readiness contract implemented by `Pipe`, `Socket`, `UnixSocket`,
/// `Eventfd`, `Timerfd`, `Signalfd`, and `TTY` (`docs/ARCHITECTURE.md` §3.2).
pub trait Pollable: Send + Sync {
    /// Queries currently ready events and optionally registers `waiter` in underlying `WaitQueue`s.
    fn poll(
        &self,
        events: PollEvents,
        waiter: Option<(&Arc<dyn WakeCallback>, &mut Vec<WaitToken>)>,
    ) -> PollEvents;

    /// Monotonic readiness generation counters `(in_gen, out_gen)` for `EPOLLET` edge-triggered epoll.
    fn poll_generations(&self) -> (u64, u64) {
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_mock::{reset_mock_irq_stats, set_mock_cpu_id, set_mock_interrupted};
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    struct CountingWaker {
        hits: AtomicUsize,
        last_events: AtomicU32,
    }

    impl CountingWaker {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                hits: AtomicUsize::new(0),
                last_events: AtomicU32::new(0),
            })
        }
    }

    impl WakeCallback for CountingWaker {
        fn wake(&self, events: PollEvents) {
            self.hits.fetch_add(1, Ordering::SeqCst);
            self.last_events.store(events.bits(), Ordering::SeqCst);
        }
    }

    struct MockPipe {
        readable: AtomicBool,
        in_gen: AtomicU64,
        wq: WaitQueue,
    }

    impl Pollable for MockPipe {
        fn poll(
            &self,
            events: PollEvents,
            waiter: Option<(&Arc<dyn WakeCallback>, &mut Vec<WaitToken>)>,
        ) -> PollEvents {
            if let Some((cb, tokens)) = waiter {
                tokens.push(self.wq.register_callback(events, Arc::clone(cb)));
            }
            if self.readable.load(Ordering::Acquire) {
                PollEvents::IN & events
            } else {
                PollEvents::empty()
            }
        }

        fn poll_generations(&self) -> (u64, u64) {
            (self.in_gen.load(Ordering::Acquire), 0)
        }
    }

    #[test]
    fn broadcast_excludes_registrations_from_previous_batch() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        struct RegisterOnWake {
            queue: WaitQueue,
            next: Arc<CountingWaker>,
            token: std::sync::Mutex<Option<WaitToken>>,
        }
        impl WakeCallback for RegisterOnWake {
            fn wake(&self, events: PollEvents) {
                *self.token.lock().unwrap() = Some(self.queue.register_oneshot(events, self.next.clone()));
            }
        }
        let queue = WaitQueue::new();
        let late = CountingWaker::new();
        let first = Arc::new(RegisterOnWake {
            queue: queue.clone(), next: late.clone(), token: std::sync::Mutex::new(None),
        });
        let _first = queue.register_oneshot(PollEvents::IN, first.clone());
        let earlier = CountingWaker::new();
        let _tokens: Vec<_> = (0..16)
            .map(|_| queue.register_oneshot(PollEvents::IN, earlier.clone()))
            .collect();
        queue.wake_all(PollEvents::IN);
        assert_eq!(earlier.hits.load(Ordering::SeqCst), 16);
        assert_eq!(late.hits.load(Ordering::SeqCst), 0);
        queue.wake_all(PollEvents::IN);
        assert_eq!(late.hits.load(Ordering::SeqCst), 1);
        assert!(queue.is_empty());
    }

    #[test]
    fn callback_registration_filtering_and_token_drop_cleanup() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        let wq = WaitQueue::new();
        let w_in = CountingWaker::new();
        let w_out = CountingWaker::new();

        let tok_in = wq.register_callback(PollEvents::IN, w_in.clone());
        let tok_out = wq.register_callback(PollEvents::OUT, w_out.clone());
        assert_eq!(wq.len(), 2);

        // Only IN waiter matches PollEvents::IN
        wq.wake_all(PollEvents::IN);
        assert_eq!(w_in.hits.load(Ordering::SeqCst), 1);
        assert_eq!(w_out.hits.load(Ordering::SeqCst), 0);

        // HUP notifies both IN and OUT waiters per POSIX semantics
        wq.wake_all(PollEvents::HUP);
        assert_eq!(w_in.hits.load(Ordering::SeqCst), 2);
        assert_eq!(w_out.hits.load(Ordering::SeqCst), 1);

        // Dropping token automatically removes persistent callback
        tok_in.cancel();
        assert_eq!(wq.len(), 1);
        drop(tok_out);
        assert!(wq.is_empty());
    }

    #[test]
    fn pollable_trait_drives_custom_epoll_like_waiter() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        let pipe = MockPipe {
            readable: AtomicBool::new(false),
            in_gen: AtomicU64::new(1),
            wq: WaitQueue::new(),
        };
        let epoll_cb_concrete = CountingWaker::new();
        let epoll_cb: Arc<dyn WakeCallback> = epoll_cb_concrete.clone();
        let mut tokens = Vec::new();

        assert_eq!(
            pipe.poll(PollEvents::IN, Some((&epoll_cb, &mut tokens))),
            PollEvents::empty()
        );
        assert_eq!(tokens.len(), 1);

        pipe.readable.store(true, Ordering::Release);
        pipe.in_gen.fetch_add(1, Ordering::Release);
        pipe.wq.wake_all(PollEvents::IN);

        assert_eq!(epoll_cb_concrete.hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            PollEvents::from_bits_truncate(epoll_cb_concrete.last_events.load(Ordering::SeqCst)),
            PollEvents::IN
        );
        assert_eq!(pipe.poll(PollEvents::IN, None), PollEvents::IN);
        assert_eq!(pipe.poll_generations(), (2, 0));

        tokens.clear();
        assert!(pipe.wq.is_empty());
    }

    #[test]
    fn wait_until_wakes_times_out_and_handles_eintr() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        set_mock_cpu_id(0);
        reset_mock_irq_stats(true);
        set_mock_interrupted(false);

        let wq = Arc::new(WaitQueue::new());
        let flag = Arc::new(AtomicBool::new(false));

        // 1. Timeout when condition stays false
        assert_eq!(
            wq.wait_until(Some(5_000_000), || flag.load(Ordering::Acquire)),
            Err(Errno::ETIMEDOUT)
        );
        assert!(wq.is_empty());

        // 2. EINTR when signal is pending
        set_mock_interrupted(true);
        assert_eq!(
            wq.wait_until(None, || flag.load(Ordering::Acquire)),
            Err(Errno::EINTR)
        );
        set_mock_interrupted(false);

        // 3. Cross-thread producer wakes consumer cleanly
        let wq_bg = Arc::clone(&wq);
        let flag_bg = Arc::clone(&flag);
        let producer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            flag_bg.store(true, Ordering::Release);
            wq_bg.wake_one(PollEvents::IN);
        });

        assert_eq!(
            wq.wait_until(Some(2_000_000_000), || flag.load(Ordering::Acquire)),
            Ok(())
        );
        producer.join().unwrap();
        assert!(wq.is_empty());
    }
}
