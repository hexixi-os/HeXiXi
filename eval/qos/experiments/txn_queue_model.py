#!/usr/bin/env python3
"""Host-side order/barrier/priority model for the planned Ext4 job queue (J0).

Pure simulation of scheduling rules; does not claim kernel implementation.
Run: python3 txn_queue_model.py
"""
import random

PRIO = {"critical": 0, "normal": 1, "background": 2}

class Queue:
    def __init__(self):
        self.jobs = []          # dict(order, class, barrier)
        self.next_order = 0
        self.background_streak = 0
        self.max_background_streak = 4

    def submit(self, cls, barrier=False):
        j = dict(order=self.next_order, cls=cls, barrier=barrier)
        self.next_order += 1
        self.jobs.append(j)
        return j

    def done(self, order):
        self.jobs = [j for j in self.jobs if j["order"] != order]

    def dispatchable(self):
        pending_barriers = [j for j in self.jobs if j["barrier"]]
        if pending_barriers:
            oldest = min(j["order"] for j in pending_barriers)
            # only jobs older than the barrier are dispatchable (FIFO drain,
            # no background limit); barrier itself only if no older jobs exist
            old = [j for j in self.jobs if j["order"] < oldest]
            if old:
                return min(old, key=lambda j: j["order"])
            return next(j for j in self.jobs if j["order"] == oldest)
        # no pending barrier: class priority with a bounded background streak
        r = [j for j in self.jobs]
        crit = [j for j in r if j["cls"] == "critical"]
        if crit:
            self.background_streak = 0
            return crit[0]
        normal = [j for j in r if j["cls"] == "normal"]
        if normal:
            self.background_streak = 0
            return normal[0]
        bg = [j for j in r if j["cls"] == "background"]
        if bg and self.background_streak < self.max_background_streak:
            self.background_streak += 1
            return bg[0]
        # bounded background: let any other class run; if only bg, force one
        if bg:
            self.background_streak = 0
            return bg[0]
        return None


def check_random(seed, rounds=2000):
    rng = random.Random(seed)
    q = Queue()
    done_orders = set()
    # model active jobs one-at-a-time for simplicity
    for _ in range(rounds):
        if not q.jobs or rng.random() < 0.55:
            cls = rng.choices(["critical", "normal", "background"], [1, 1, 6])[0]
            q.submit(cls, barrier=(rng.random() < 0.18))
        j = q.dispatchable()
        if j is None:
            continue
        if j["barrier"]:
            # every job accepted before this barrier must already be completed
            assert all(o in done_orders for o in range(j["order"])), ("barrier bypass", seed, j)
        q.done(j["order"])
        done_orders.add(j["order"])
    return True


def main():
    for seed in range(100):
        check_random(seed)
    print("txn_queue_model: 100 seeds x 2000 steps OK (barrier order, no bypass)")
    # deterministic barrier case
    q = Queue()
    a = q.submit("background")
    f = q.submit("critical", barrier=True)
    b = q.submit("critical")
    assert q.dispatchable()["order"] == a["order"]
    q.done(a["order"])
    assert q.dispatchable()["order"] == f["order"]
    q.done(f["order"])
    assert q.dispatchable()["order"] == b["order"]
    print("deterministic barrier case OK")
    # two barriers + jobs between them: F1 must precede C, C must precede F2
    q = Queue()
    a = q.submit("background")
    b = q.submit("background")
    f1 = q.submit("critical", barrier=True)
    c = q.submit("normal")
    f2 = q.submit("critical", barrier=True)
    seq = []
    while q.jobs:
        j = q.dispatchable()
        seq.append(j["order"])
        q.done(j["order"])
    assert seq == [a["order"], b["order"], f1["order"], c["order"], f2["order"]], seq
    # no barrier: critical priority over older normal/background
    q = Queue()
    n = q.submit("normal")
    bg = q.submit("background")
    cr = q.submit("critical")
    assert q.dispatchable()["order"] == cr["order"]
    q.done(cr["order"])
    assert q.dispatchable()["order"] == n["order"]
    q.done(n["order"])
    assert q.dispatchable()["order"] == bg["order"]
    print("multi-barrier and critical-priority cases OK")


if __name__ == "__main__":
    main()
