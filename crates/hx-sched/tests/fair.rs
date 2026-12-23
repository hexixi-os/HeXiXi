use hx_sched::{
    charge_vruntime, nice_to_weight, virtual_deadline, FifoRunQueue, QueueEntry, RunQueue,
    VtimeKey, VtimeQueue, MAX_NICE, MIN_NICE, NICE_0_WEIGHT,
};

#[test]
fn nice_weights_match_linux_table_and_are_monotonic() {
    assert_eq!(NICE_0_WEIGHT, 1_024);
    assert_eq!(MIN_NICE, -20);
    assert_eq!(MAX_NICE, 19);
    assert_eq!(nice_to_weight(0), NICE_0_WEIGHT);
    assert_eq!(nice_to_weight(-20), 88_761);
    assert_eq!(nice_to_weight(-1), 1_277);
    assert_eq!(nice_to_weight(1), 820);
    assert_eq!(nice_to_weight(19), 15);

    // Out-of-range nice values clamp to the table bounds.
    assert_eq!(nice_to_weight(-1_000), nice_to_weight(MIN_NICE));
    assert_eq!(nice_to_weight(1_000), nice_to_weight(MAX_NICE));

    // Weight decreases strictly as nice increases across -20..=19.
    let mut previous = u32::MAX;
    for nice in MIN_NICE..=MAX_NICE {
        let weight = nice_to_weight(nice);
        assert!(weight > 0);
        assert!(
            weight < previous,
            "weight for nice {nice} ({weight}) must be below {previous}"
        );
        previous = weight;
    }
}

#[test]
fn charge_and_deadline_scale_inversely_with_weight() {
    // A nice-0 task accrues exactly 1024 vruntime units per tick.
    assert_eq!(charge_vruntime(0, 1, NICE_0_WEIGHT), 1_024);
    assert_eq!(charge_vruntime(0, 100, NICE_0_WEIGHT), 102_400);

    // Doubling the weight halves the charge for the same delta.
    let base = charge_vruntime(0, 100, 1_024);
    let heavy = charge_vruntime(0, 100, 2_048);
    assert_eq!(heavy * 2, base);
    assert_eq!(heavy, base / 2);

    // Existing vruntime is preserved and the add saturates.
    assert_eq!(charge_vruntime(7_000, 10, 1_024), 7_000 + 10 * 1_024);
    assert_eq!(charge_vruntime(u64::MAX - 5, 1, 1), u64::MAX);
    assert_eq!(charge_vruntime(0, u64::MAX, 1_024), u64::MAX);

    // Zero weight is outside the contract; it is treated as 1 instead of
    // trapping on division by zero.
    assert_eq!(charge_vruntime(0, 1, 0), charge_vruntime(0, 1, 1));

    // The deadline delta uses the same scaled cost as the charge.
    assert_eq!(virtual_deadline(0, 4, 1_024), charge_vruntime(0, 4, 1_024));
    assert_eq!(virtual_deadline(1_000, 1, 1_024), 1_000 + 1_024);
    assert_eq!(virtual_deadline(0, 4, 2_048), 2_048);
    assert_eq!(
        virtual_deadline(0, 100, 2_048) * 2,
        virtual_deadline(0, 100, 1_024)
    );
    assert_eq!(virtual_deadline(u64::MAX - 10, 3, 32_768), u64::MAX);
}

#[test]
fn empty_queue_and_min_deadline() {
    let mut queue: VtimeQueue<u32> = VtimeQueue::new();
    assert_eq!(queue.len(), 0);
    assert!(queue.is_empty());
    assert_eq!(queue.floor(), 0);
    assert_eq!(queue.min_deadline(), None);
    assert_eq!(queue.min_eligible_deadline(), None);
    assert!(queue.dequeue().is_none());
    assert!(queue.remove(|_| true).is_none());
    assert!(queue.steal_back_matching(|_| true).is_none());

    queue.enqueue(0, 900, NICE_0_WEIGHT, QueueEntry::new(1));
    queue.enqueue(10, 100, NICE_0_WEIGHT, QueueEntry::new(2));
    queue.enqueue(20, 500, NICE_0_WEIGHT, QueueEntry::new(3));
    assert_eq!(queue.len(), 3);
    assert!(!queue.is_empty());
    // Earliest deadline across the whole queue, regardless of vruntime.
    assert_eq!(queue.min_deadline(), Some(100));
}

#[test]
fn dequeue_picks_earliest_deadline_among_eligible() {
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    // V = 100 + (1 + 4) / 3 = 101. Eligible: A (100) and B (101). C holds the
    // earliest deadline in the queue (50) but its vruntime 104 exceeds V, so
    // it is skipped in favor of A's deadline 300 (against B's 500).
    queue.enqueue(100, 300, 1_024, QueueEntry::new("A"));
    queue.enqueue(101, 500, 1_024, QueueEntry::new("B"));
    queue.enqueue(104, 50, 1_024, QueueEntry::new("C"));
    assert_eq!(queue.min_deadline(), Some(50));
    assert_eq!(queue.min_eligible_deadline(), Some(300));

    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "A");
    assert_eq!(key.vruntime, 100);
    assert_eq!(key.deadline, 300);
    assert_eq!(queue.floor(), 100);

    // Remaining B (101) and C (104): V = 102, so only B is eligible.
    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "B");
    assert_eq!(key.vruntime, 101);
    assert_eq!(queue.floor(), 101);

    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "C");
    assert_eq!(key.vruntime, 104);
    assert_eq!(queue.floor(), 104);
    assert!(queue.dequeue().is_none());
}

#[test]
fn dequeue_breaks_ties_by_vruntime_then_sequence() {
    // Identical vruntime and deadline: FIFO by enqueue sequence.
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    queue.enqueue(0, 2_048, 1_024, QueueEntry::new("first"));
    queue.enqueue(0, 2_048, 1_024, QueueEntry::new("second"));
    queue.enqueue(0, 2_048, 1_024, QueueEntry::new("third"));
    for expected in ["first", "second", "third"] {
        let (key, entry) = queue.dequeue().unwrap();
        assert_eq!(*entry.value(), expected);
        assert_eq!(key.vruntime, 0);
        assert_eq!(key.deadline, 2_048);
    }
    assert!(queue.is_empty());

    // Same deadline among eligible entries, different vruntime: the smaller
    // vruntime wins. V = (0 + 2 + 100) / 3 = 34, so vruntime 0 and 2 are both
    // eligible while 100 is not.
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    queue.enqueue(2, 500, 1_024, QueueEntry::new("v2"));
    queue.enqueue(0, 500, 1_024, QueueEntry::new("v0"));
    queue.enqueue(100, 9_999, 1_024, QueueEntry::new("v100"));
    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "v0");
    assert_eq!(key.vruntime, 0);
    assert_eq!(key.deadline, 500);
    assert_eq!(*queue.dequeue().unwrap().1.value(), "v2");
    assert_eq!(*queue.dequeue().unwrap().1.value(), "v100");
}

#[test]
fn virtual_time_average_weights_entities_by_weight() {
    // A weighs 4096; B and C weigh 1024. V = 0 + (100 + 200) * 1024 / 6144 = 50.
    // An unweighted average would be 100 and would let B's deadline 10 win;
    // under the weighted V only A (vruntime 0) is eligible, so its deadline
    // 300 is selected.
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    queue.enqueue(0, 300, 4_096, QueueEntry::new("A"));
    queue.enqueue(100, 10, 1_024, QueueEntry::new("B"));
    queue.enqueue(200, 20, 1_024, QueueEntry::new("C"));
    assert_eq!(queue.min_deadline(), Some(10));
    assert_eq!(queue.min_eligible_deadline(), Some(300));
    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "A");
    assert_eq!(key.vruntime, 0);
    assert_eq!(queue.floor(), 0);
}

/// Runs `rounds` dispatch rounds of two CPU-bound tasks that each execute one
/// 1-tick slice, charging vruntime and recomputing the deadline before
/// re-enqueueing. Returns how many times each task was dispatched.
fn run_cpu_bound(weights: [u32; 2], rounds: usize) -> [usize; 2] {
    let mut queue: VtimeQueue<usize> = VtimeQueue::new();
    let mut vruntime = [0u64; 2];
    for (task, weight) in weights.iter().enumerate() {
        let deadline = virtual_deadline(vruntime[task], 1, *weight);
        queue.enqueue(vruntime[task], deadline, *weight, QueueEntry::new(task));
    }
    let mut picks = [0usize; 2];
    for _ in 0..rounds {
        let (key, entry) = queue.dequeue().unwrap();
        let task = *entry.value();
        picks[task] += 1;
        assert_eq!(key.vruntime, vruntime[task]);
        let next = charge_vruntime(key.vruntime, 1, weights[task]);
        vruntime[task] = next;
        let deadline = virtual_deadline(next, 1, weights[task]);
        queue.enqueue(next, deadline, weights[task], QueueEntry::new(task));
    }
    assert_eq!(queue.len(), 2);
    picks
}

#[test]
fn equal_weight_tasks_share_cpu_evenly() {
    let picks = run_cpu_bound([1_024, 1_024], 1_000);
    assert_eq!(picks, [500, 500]);
}

#[test]
fn double_weight_task_gets_about_twice_the_cpu() {
    let picks = run_cpu_bound([2_048, 1_024], 300);
    assert_eq!(picks[0] + picks[1], 300);
    // Weight 2048 costs half the vruntime per tick, so it should be dispatched
    // about twice as often as weight 1024.
    assert!(
        (190..=210).contains(&picks[0]),
        "heavy task should get about 2/3 of rounds, got {picks:?}"
    );
    assert!(
        (90..=110).contains(&picks[1]),
        "light task should get about 1/3 of rounds, got {picks:?}"
    );
}

#[test]
fn short_slice_is_selected_before_long_slice_at_equal_vruntime() {
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    // The long slice is enqueued first; equal vruntime makes both eligible
    // (V = 0), so the short slice's earlier deadline must beat FIFO order.
    queue.enqueue(
        0,
        virtual_deadline(0, 10, 1_024),
        1_024,
        QueueEntry::new("long"),
    );
    queue.enqueue(
        0,
        virtual_deadline(0, 1, 1_024),
        1_024,
        QueueEntry::new("short"),
    );
    assert_eq!(queue.min_eligible_deadline(), Some(1_024));

    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "short");
    assert_eq!(key.vruntime, 0);
    assert_eq!(key.deadline, 1_024);

    let (key, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "long");
    assert_eq!(key.deadline, 10_240);
}

#[test]
fn min_vruntime_reports_queue_minimum() {
    let mut queue = VtimeQueue::new();
    assert_eq!(queue.min_vruntime(), None);
    queue.enqueue(900, 1900, 1024, QueueEntry::new(1u32));
    queue.enqueue(100, 1100, 1024, QueueEntry::new(2u32));
    queue.enqueue(500, 1500, 1024, QueueEntry::new(3u32));
    assert_eq!(queue.min_vruntime(), Some(100));
}

#[test]
fn advance_floor_monotonically_lifts_stale_vruntime() {
    let mut queue = VtimeQueue::new();
    queue.advance_floor(500);
    assert_eq!(queue.floor(), 500);
    queue.advance_floor(400);
    assert_eq!(queue.floor(), 500);
    let key = queue.enqueue(10, 600, 1024, QueueEntry::new(1u32));
    assert_eq!(key.vruntime, 500);
}

#[test]
fn floor_advances_monotonically_and_clamps_stale_vruntime() {
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    assert_eq!(queue.floor(), 0);

    // B has the earliest deadline among eligible entries even though A has the
    // smallest vruntime. B is picked and the floor rises to 10 while A
    // (vruntime 0) is still queued. V = (0 + 10 + 100) / 3 = 36, so A and B
    // are eligible and C (vruntime 100) is not.
    queue.enqueue(0, 1_000, 1_024, QueueEntry::new("A"));
    queue.enqueue(10, 10, 1_024, QueueEntry::new("B"));
    queue.enqueue(100, 500, 1_024, QueueEntry::new("C"));

    let (picked, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "B");
    assert_eq!(picked.vruntime, 10);
    assert_eq!(queue.floor(), 10);

    // Dequeuing an entry below the floor keeps floor = max(floor, vruntime)
    // and never lowers it. Remaining A (0) and C (100): V = 50, A is eligible.
    let (picked, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "A");
    assert_eq!(picked.vruntime, 0);
    assert_eq!(queue.floor(), 10);

    // A task waking with stale vruntime 3 is clamped up to floor 10; the
    // caller-supplied deadline is preserved unchanged.
    let key = queue.enqueue(3, 2_000, 1_024, QueueEntry::new("sleeper"));
    assert_eq!(key.vruntime, 10);
    assert_eq!(key.deadline, 2_000);
    assert_eq!(queue.floor(), 10);

    // Remaining sleeper (vruntime 10) and C (vruntime 100): V = 55, so only
    // the sleeper is eligible and is picked before C.
    let (picked, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "sleeper");
    assert_eq!(picked.vruntime, 10);
    assert_eq!(queue.floor(), 10);

    let (picked, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "C");
    assert_eq!(picked.vruntime, 100);
    assert_eq!(queue.floor(), 100);

    assert!(queue.dequeue().is_none());
    assert_eq!(queue.floor(), 100);
}

#[test]
fn min_eligible_deadline_ignores_entries_above_weighted_average() {
    let mut queue: VtimeQueue<&str> = VtimeQueue::new();
    assert_eq!(queue.min_eligible_deadline(), None);

    // Equal vruntime 0: long-slice (deadline 10240) and short-slice (1024)
    // are both eligible, so the short slice's deadline is reported.
    queue.enqueue(
        0,
        virtual_deadline(0, 10, 1_024),
        1_024,
        QueueEntry::new("long"),
    );
    queue.enqueue(
        0,
        virtual_deadline(0, 1, 1_024),
        1_024,
        QueueEntry::new("short"),
    );
    assert_eq!(queue.min_eligible_deadline(), Some(1_024));
    assert_eq!(queue.min_deadline(), Some(1_024));

    // A high-vruntime entry holding the earliest deadline in the queue (5) is
    // above V = (0 + 0 + 1000) / 3 = 333 and must not be counted.
    queue.enqueue(1_000, 5, 1_024, QueueEntry::new("above-v"));
    assert_eq!(queue.min_deadline(), Some(5));
    assert_eq!(queue.min_eligible_deadline(), Some(1_024));

    // Querying does not dequeue or advance the floor.
    assert_eq!(queue.len(), 3);
    assert_eq!(queue.floor(), 0);

    // Dequeue still selects the short slice first.
    let (_, entry) = queue.dequeue().unwrap();
    assert_eq!(*entry.value(), "short");
}

#[test]
fn cancel_key_removes_exact_entry() {
    let mut queue: VtimeQueue<u32> = VtimeQueue::new();
    let k1 = queue.enqueue(10, 100, 1_024, QueueEntry::new(1));
    let k2 = queue.enqueue(20, 200, 1_024, QueueEntry::new(2));
    let k3 = queue.enqueue(30, 300, 1_024, QueueEntry::new(3));
    assert_eq!(queue.len(), 3);

    // The exact key is required; a near miss must not remove anything.
    let near_miss = VtimeKey {
        deadline: k2.deadline + 1,
        ..k2
    };
    assert!(queue.cancel_key(near_miss).is_none());
    assert_eq!(queue.len(), 3);

    assert_eq!(*queue.cancel_key(k2).unwrap().value(), 2);
    assert!(queue.cancel_key(k2).is_none());
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.floor(), 0);

    assert_eq!(*queue.cancel_key(k1).unwrap().value(), 1);
    assert_eq!(*queue.cancel_key(k3).unwrap().value(), 3);
    assert!(queue.is_empty());
    assert_eq!(queue.floor(), 0);
}

#[test]
fn remove_scans_in_key_order_and_reuses_node() {
    let mut queue: VtimeQueue<(u32, char)> = VtimeQueue::new();
    // Arrival order: (1,'a') at v30, (2,'b') at v10, (1,'c') at v20.
    // Key order: (2,'b'), (1,'c'), (1,'a').
    queue.enqueue(30, 300, 1_024, QueueEntry::new((1, 'a')));
    queue.enqueue(10, 100, 1_024, QueueEntry::new((2, 'b')));
    queue.enqueue(20, 200, 1_024, QueueEntry::new((1, 'c')));
    assert!(queue.remove(|task| task.0 == 9).is_none());
    assert_eq!(queue.len(), 3);

    // Linear scan in key order finds (1,'c') before (1,'a').
    let removed = queue.remove(|task| task.0 == 1).unwrap();
    assert_eq!(*removed.value(), (1, 'c'));
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.floor(), 0);

    // The removed node travels to another queue unchanged.
    let mut fifo = FifoRunQueue::new();
    fifo.enqueue(removed);
    assert_eq!(*fifo.dequeue().unwrap().value(), (1, 'c'));

    assert_eq!(*queue.dequeue().unwrap().1.value(), (2, 'b'));
    assert_eq!(*queue.dequeue().unwrap().1.value(), (1, 'a'));
    assert!(queue.is_empty());
    assert_eq!(queue.floor(), 30);
}

#[test]
fn steal_back_matching_takes_least_urgent_match() {
    let mut queue: VtimeQueue<(u32, u32)> = VtimeQueue::new();
    // Stealable (tag 0): v10/d300, v30/d100, v20/d200. The non-matching task
    // has the largest key of all and must be ignored. Among matching entries
    // the largest (vruntime, deadline, seq) is v30/d100.
    queue.enqueue(10, 300, 1_024, QueueEntry::new((0, 1)));
    queue.enqueue(30, 100, 1_024, QueueEntry::new((0, 2)));
    queue.enqueue(20, 200, 1_024, QueueEntry::new((0, 3)));
    queue.enqueue(40, 999, 1_024, QueueEntry::new((1, 4)));
    assert!(queue.steal_back_matching(|task| task.0 == 7).is_none());
    assert_eq!(queue.len(), 4);

    let stolen = queue.steal_back_matching(|task| task.0 == 0).unwrap();
    assert_eq!(*stolen.value(), (0, 2));
    assert_eq!(queue.len(), 3);
    assert_eq!(queue.floor(), 0);

    // Remaining: (0,1) v10/d300, (0,3) v20/d200, (1,4) v40/d999.
    // V = 10 + (10 + 30) / 3 = 23, so (0,1) and (0,3) are eligible and the
    // earlier deadline (0,3) runs first, then (0,1), then (1,4).
    assert_eq!(*queue.dequeue().unwrap().1.value(), (0, 3));
    assert_eq!(*queue.dequeue().unwrap().1.value(), (0, 1));
    assert_eq!(*queue.dequeue().unwrap().1.value(), (1, 4));

    // Equal vruntime, larger deadline is less urgent.
    let mut queue: VtimeQueue<(u32, u32)> = VtimeQueue::new();
    queue.enqueue(5, 400, 1_024, QueueEntry::new((0, 1)));
    queue.enqueue(5, 900, 1_024, QueueEntry::new((1, 2)));
    assert_eq!(
        *queue.steal_back_matching(|_| true).unwrap().value(),
        (1, 2)
    );

    // Full key ties fall back to the largest enqueue sequence number.
    let mut queue: VtimeQueue<u32> = VtimeQueue::new();
    queue.enqueue(5, 500, 1_024, QueueEntry::new(1));
    queue.enqueue(5, 500, 1_024, QueueEntry::new(2));
    queue.enqueue(5, 500, 1_024, QueueEntry::new(3));
    assert_eq!(*queue.steal_back_matching(|_| true).unwrap().value(), 3);
    assert_eq!(*queue.steal_back_matching(|_| true).unwrap().value(), 2);
    assert_eq!(*queue.steal_back_matching(|_| true).unwrap().value(), 1);
    assert!(queue.steal_back_matching(|_| true).is_none());
    assert!(queue.is_empty());
}
