use hx_sched::{select_cpu, FifoRunQueue, QueueEntry, RoundRobin, RunQueue, Scheduler};

#[test]
fn dispatches_fifo_and_preserves_order_after_removal() {
    let mut queue = FifoRunQueue::new();
    for task in 0..5 {
        queue.enqueue(QueueEntry::new(task));
    }
    assert_eq!(*queue.remove(|task| *task == 2).unwrap().value(), 2);
    assert!(queue.remove(|task| *task == 2).is_none());
    assert_eq!(queue.len(), 4);
    for task in [0, 1, 3, 4] {
        assert_eq!(*queue.dequeue().unwrap().value(), task);
    }
    assert!(queue.dequeue().is_none());
}

#[test]
fn steals_the_newest_eligible_task_and_reuses_its_node() {
    let mut queue = FifoRunQueue::new();
    for task in [(1, 0b01), (2, 0b11), (3, 0b01), (4, 0b10), (5, 0b01)] {
        queue.enqueue(QueueEntry::new(task));
    }
    let entry = queue
        .steal_back_matching(|task| task.1 & 0b10 != 0)
        .unwrap();
    assert_eq!(*entry.value(), (4, 0b10));
    let mut peer = FifoRunQueue::new();
    peer.enqueue(entry);
    assert_eq!(*peer.dequeue().unwrap().value(), (4, 0b10));
    assert!(queue
        .steal_back_matching(|task| task.1 & 0b100 != 0)
        .is_none());
    assert_eq!(*queue.dequeue().unwrap().value(), (1, 0b01));
    assert_eq!(*queue.dequeue().unwrap().value(), (2, 0b11));
    assert_eq!(*queue.dequeue().unwrap().value(), (3, 0b01));
    assert_eq!(*queue.dequeue().unwrap().value(), (5, 0b01));
}

#[test]
fn time_slice_expires_across_counter_wrap_and_resets_on_dispatch() {
    let mut scheduler = RoundRobin::new(5);
    scheduler.on_dispatch(usize::MAX - 2);
    assert!(!scheduler.on_tick(1));
    assert!(scheduler.on_tick(2));
    scheduler.on_dispatch(3);
    assert!(!scheduler.on_tick(3));
    assert!(scheduler.on_tick(8));
}

#[test]
fn placement_preserves_locality_but_uses_idle_or_less_loaded_cpus() {
    let load = |cpu: usize| [2, 1, 0, 4][cpu];
    assert_eq!(select_cpu(0b0011, 0, load), Some(0));
    assert_eq!(select_cpu(0b0111, 0, load), Some(2));
    assert_eq!(select_cpu(0b1001, 3, load), Some(0));
    assert_eq!(select_cpu(0b1010, 2, load), Some(1));
    assert_eq!(select_cpu(0, 0, load), None);
}
