use hx_sched::{charge_vruntime, virtual_deadline, GroupQueue, QueueEntry, VtimeKey};

struct Task {
    id: usize,
    group: u64,
    weight: u32,
    slice: u64,
    vruntime: u64,
}

fn initial_task(q: &mut GroupQueue<usize>, task: &Task, group_weight: u32, group_slice: u64) {
    q.enqueue(
        task.group,
        group_weight,
        group_slice,
        task.vruntime,
        virtual_deadline(task.vruntime, task.slice, task.weight),
        task.weight,
        QueueEntry::new(task.id),
    );
}

fn run_round(
    q: &mut GroupQueue<usize>,
    tasks: &mut [Task],
    group_weight: impl Fn(u64) -> u32,
    group_slice: u64,
) -> (u64, usize) {
    let pick = q.dequeue().expect("runnable task");
    let id = *pick.entry.value();
    let group = pick.group;
    q.charge_active(1);
    let task = &mut tasks[id];
    task.vruntime = charge_vruntime(pick.task_key.vruntime, 1, task.weight);
    q.advance_task_floor(group, task.vruntime);
    q.clear_active();
    let vruntime = task.vruntime;
    let deadline = virtual_deadline(vruntime, task.slice, task.weight);
    let weight = task.weight;
    let group = task.group;
    q.enqueue(
        group,
        group_weight(group),
        group_slice,
        vruntime,
        deadline,
        weight,
        pick.entry,
    );
    (pick.group, id)
}

#[test]
fn group_weights_one_to_four_give_four_to_one_cpu_share() {
    let mut q = GroupQueue::new();
    let mut tasks = vec![
        Task {
            id: 0,
            group: 1,
            weight: 1024,
            slice: 1,
            vruntime: 0,
        },
        Task {
            id: 1,
            group: 2,
            weight: 1024,
            slice: 1,
            vruntime: 0,
        },
    ];
    for task in &tasks {
        let weight = if task.group == 1 { 1 } else { 4 };
        initial_task(&mut q, task, weight, 1);
    }
    let mut counts = [0u64; 3];
    for _ in 0..1000 {
        let (group, _) = run_round(&mut q, &mut tasks, |g| if g == 1 { 1 } else { 4 }, 1);
        counts[group as usize] += 1;
    }
    let ratio = counts[2] as f64 / counts[1] as f64;
    assert!(
        (3.0..5.0).contains(&ratio),
        "group weight 4 should get about 4x CPU, got {} vs {} (ratio {})",
        counts[2],
        counts[1],
        ratio
    );
}

#[test]
fn equal_group_weights_share_by_group_not_task_count() {
    let mut q = GroupQueue::new();
    let mut tasks = Vec::new();
    // Group 1 has three tasks, group 2 has one. Both groups have weight 1024.
    for id in 0..4 {
        let group = if id < 3 { 1 } else { 2 };
        let task = Task {
            id,
            group,
            weight: 1024,
            slice: 1,
            vruntime: 0,
        };
        initial_task(&mut q, &task, 1024, 1);
        tasks.push(task);
    }
    let mut group_counts = [0u64; 3];
    let mut task_counts = [0u64; 4];
    for _ in 0..1200 {
        let (group, id) = run_round(&mut q, &mut tasks, |_| 1024, 1);
        group_counts[group as usize] += 1;
        task_counts[id] += 1;
    }
    let group_ratio = group_counts[1] as f64 / group_counts[2] as f64;
    assert!(
        (0.75..1.35).contains(&group_ratio),
        "equal-weight groups should share CPU despite 3:1 task counts: {} vs {}",
        group_counts[1],
        group_counts[2]
    );
    for id in 0..3 {
        assert!(
            task_counts[id] > 80,
            "task {id} was starved: {}",
            task_counts[id]
        );
    }
    let within = task_counts[0].max(task_counts[1]).max(task_counts[2])
        / task_counts[0].min(task_counts[1]).min(task_counts[2]);
    assert!(
        within < 2,
        "tasks within one group should share roughly equally: {:?}",
        task_counts
    );
}

#[test]
fn clear_active_reinserts_group_with_remaining_tasks() {
    let mut q = GroupQueue::new();
    let task_a = Task {
        id: 0,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    let task_b = Task {
        id: 1,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    initial_task(&mut q, &task_a, 100, 1);
    initial_task(&mut q, &task_b, 100, 1);
    assert_eq!(q.top_len(), 1);
    assert_eq!(q.len(), 2);
    let pick = q.dequeue().unwrap();
    assert_eq!(pick.group, 1);
    assert_eq!(q.top_len(), 0, "active group must not be in the top queue");
    assert_eq!(q.active_group(), Some(1));
    q.charge_active(1);
    q.clear_active();
    assert_eq!(q.active_group(), None);
    assert_eq!(
        q.top_len(),
        1,
        "group with one remaining task is reinserted"
    );
    assert_eq!(q.len(), 1);
    let pick = q.dequeue().unwrap();
    assert_eq!(pick.group, 1);
    q.clear_active();
    assert_eq!(q.top_len(), 0);
    assert!(q.is_empty());
}

#[test]
fn active_group_enqueue_is_not_duplicated_in_top_queue() {
    let mut q = GroupQueue::new();
    let task_a = Task {
        id: 0,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    let task_b = Task {
        id: 1,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    initial_task(&mut q, &task_a, 100, 1);
    let _pick = q.dequeue().unwrap();
    assert_eq!(q.top_len(), 0);
    // Enqueue a second task in the active group: it must join the group's
    // task queue without re-adding the group entity to the top queue.
    initial_task(&mut q, &task_b, 100, 1);
    assert_eq!(q.top_len(), 0);
    assert_eq!(q.len(), 1);
    q.clear_active();
    assert_eq!(q.top_len(), 1, "group is inserted once on clear_active");
    let pick = q.dequeue().unwrap();
    assert_eq!(pick.group, 1);
    assert_eq!(*pick.entry.value(), 1);
}

#[test]
fn deadlines_are_visible_per_group_and_globally() {
    let mut q = GroupQueue::new();
    let task_a = Task {
        id: 0,
        group: 1,
        weight: 1024,
        slice: 2,
        vruntime: 0,
    };
    let task_b = Task {
        id: 1,
        group: 2,
        weight: 1024,
        slice: 2,
        vruntime: 0,
    };
    let key_a = q.enqueue(
        1,
        100,
        1,
        task_a.vruntime,
        virtual_deadline(task_a.vruntime, task_a.slice, task_a.weight),
        task_a.weight,
        QueueEntry::new(0),
    );
    let key_b = q.enqueue(
        2,
        100,
        1,
        task_b.vruntime,
        virtual_deadline(task_b.vruntime, task_b.slice, task_b.weight),
        task_b.weight,
        QueueEntry::new(1),
    );
    let group_deadline = virtual_deadline(0, 1, 100);
    assert_eq!(q.min_eligible_deadline(), Some(group_deadline));
    assert_eq!(q.min_task_deadline(1), Some(key_a.deadline));
    assert_eq!(q.min_task_deadline(2), Some(key_b.deadline));
    let pick = q.dequeue().unwrap();
    assert_eq!(pick.group, 1);
    assert_eq!(q.active_deadline(), pick.group_deadline);
}

#[test]
fn advance_task_floor_clamps_a_later_wakeup() {
    let mut q = GroupQueue::new();
    let task = Task {
        id: 0,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    initial_task(&mut q, &task, 100, 1);
    let pick = q.dequeue().unwrap();
    // The running task has advanced far beyond the dequeue floor.
    q.charge_active(1);
    let advanced = charge_vruntime(pick.task_key.vruntime, 500, 1024);
    q.advance_task_floor(1, advanced);
    // A peer waking with stale vruntime 0 must be clamped up to advanced.
    let key = q.enqueue(
        1,
        100,
        1,
        0,
        virtual_deadline(0, 1, 1024),
        1024,
        QueueEntry::new(1),
    );
    assert_eq!(key.vruntime, advanced);
    q.clear_active();
    let next = q.dequeue().unwrap();
    assert_eq!(next.task_key.vruntime, advanced);
}

#[test]
fn remove_cancel_and_steal_cleanup_groups() {
    let mut q = GroupQueue::new();
    let mut keys: Vec<(u64, VtimeKey)> = Vec::new();
    for id in 0..4u64 {
        let group = 1 + (id % 2);
        let key = q.enqueue(
            group,
            100,
            1,
            id * 100,
            virtual_deadline(id * 100, 1, 1024),
            1024,
            QueueEntry::new(id as usize),
        );
        keys.push((group, key));
    }
    assert_eq!(q.len(), 4);
    // Remove the task in group 1 with id 0 (lowest key there).
    let removed = q.remove(|task| *task == 0).unwrap();
    assert_eq!(*removed.value(), 0);
    assert_eq!(q.len(), 3);
    assert_eq!(q.group_task_count(1), 1);
    // Cancel the task in group 2 with id 3 by exact key.
    let (group, key) = keys[3];
    let cancelled = q.cancel_key(group, key).unwrap();
    assert_eq!(*cancelled.value(), 3);
    assert_eq!(q.len(), 2);
    // Steal the least urgent remaining task (largest key), which is id 2.
    let stolen = q.steal_back_matching(|_| true).unwrap();
    assert_eq!(*stolen.value(), 2);
    assert_eq!(q.len(), 1);
    let pick = q.dequeue().unwrap();
    assert_eq!(*pick.entry.value(), 1);
    q.clear_active();
    assert!(q.is_empty());
}

#[test]
fn activate_external_starts_a_group_for_a_stolen_task() {
    let mut q = GroupQueue::new();
    let deadline = q.activate_external(7, 400, 1);
    assert_eq!(q.active_group(), Some(7));
    assert_eq!(q.active_deadline(), deadline);
    q.charge_active(1);
    q.clear_active();
    assert_eq!(q.active_group(), None);
    assert_eq!(q.top_len(), 0);
    let key = q.enqueue(
        7,
        400,
        1,
        0,
        virtual_deadline(0, 1, 1024),
        1024,
        QueueEntry::new(1usize),
    );
    assert_eq!(q.top_len(), 1);
    let pick = q.dequeue().unwrap();
    assert_eq!(pick.group, 7);
    assert_eq!(*pick.entry.value(), 1);
    assert_eq!(pick.task_key, key);
}

#[test]
fn deadline_is_shifted_with_the_clamped_vruntime() {
    let mut q = GroupQueue::new();
    let task = Task {
        id: 0,
        group: 1,
        weight: 1024,
        slice: 1,
        vruntime: 0,
    };
    initial_task(&mut q, &task, 100, 1);
    let pick = q.dequeue().unwrap();
    let advanced = charge_vruntime(pick.task_key.vruntime, 500, 1024);
    q.advance_task_floor(1, advanced);
    let stale_deadline = virtual_deadline(0, 1, 1024);
    let key = q.enqueue(1, 100, 1, 0, stale_deadline, 1024, QueueEntry::new(1));
    assert_eq!(key.vruntime, advanced);
    assert_eq!(key.deadline, stale_deadline + advanced);
}
