use super::CpuUsage;

pub(crate) const WSTOPPED: usize = 2;
pub(crate) const WEXITED: usize = 4;
pub(crate) const WCONTINUED: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildEventKind {
    Exit,
    Stop,
    Continue,
}

#[derive(Clone, Copy)]
pub(crate) struct ChildEvent {
    pub(crate) pid: usize,
    pub(crate) uid: u32,
    pub(crate) status: i32,
    pub(crate) kind: ChildEventKind,
    pub(crate) usage: CpuUsage,
    pub(crate) seq: u64,
}

#[derive(Default)]
pub(crate) struct ChildEvents {
    seq: u64,
    job: Option<(i32, CpuUsage)>,
    exit: Option<(i32, u32, CpuUsage)>,
}

impl ChildEvents {
    pub(crate) fn publish_exit(&mut self, status: i32, uid: u32, usage: CpuUsage) {
        debug_assert!(self.exit.is_none());
        self.seq += 1;
        self.job = None;
        self.exit = Some((status, uid, usage));
    }

    pub(crate) fn publish_job(&mut self, status: i32, usage: CpuUsage) {
        debug_assert!(self.exit.is_none());
        self.seq += 1;
        self.job = Some((status, usage));
    }

    pub(crate) fn snapshot(&self, pid: usize, uid: u32, options: usize) -> Option<ChildEvent> {
        let (status, uid, usage, kind, flag) = if let Some((status, uid, usage)) = self.exit {
            (status, uid, usage, ChildEventKind::Exit, WEXITED)
        } else {
            let (status, usage) = self.job?;
            if status == 0xffff {
                (status, uid, usage, ChildEventKind::Continue, WCONTINUED)
            } else {
                (status, uid, usage, ChildEventKind::Stop, WSTOPPED)
            }
        };
        (options & flag != 0).then_some(ChildEvent { pid, uid, status, usage, kind, seq: self.seq })
    }

    pub(crate) fn consume_job(&mut self, seq: u64) {
        if self.seq == seq {
            self.job = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_stop_claim_does_not_clear_continue() {
        let mut events = ChildEvents::default();
        events.publish_job(19 << 8 | 0x7f, CpuUsage::default());
        let stopped = events.snapshot(42, 1000, WSTOPPED).unwrap();
        events.publish_job(0xffff, CpuUsage::default());
        events.consume_job(stopped.seq);
        let continued = events.snapshot(42, 1000, WCONTINUED).unwrap();
        assert!(continued.kind == ChildEventKind::Continue);
        assert_eq!((continued.pid, continued.uid, continued.status), (42, 1000, 0xffff));
        events.consume_job(continued.seq);
        assert!(events.snapshot(42, 1000, WCONTINUED).is_none());
    }

    #[test]
    fn old_continue_claim_does_not_clear_new_continue_with_same_status() {
        let mut events = ChildEvents::default();
        events.publish_job(0xffff, CpuUsage::default());
        let old = events.snapshot(42, 0, WCONTINUED).unwrap();
        events.publish_job(19 << 8 | 0x7f, CpuUsage::default());
        events.publish_job(0xffff, CpuUsage::default());
        events.consume_job(old.seq);
        let new = events.snapshot(42, 0, WCONTINUED).unwrap();
        assert_eq!(old.status, new.status);
        assert_ne!(old.seq, new.seq);
    }

    #[test]
    fn exit_replaces_job_and_freezes_uid_and_usage() {
        let mut events = ChildEvents::default();
        events.publish_job(19 << 8 | 0x7f, CpuUsage::default());
        let stopped = events.snapshot(42, 1000, WSTOPPED).unwrap();
        let usage = CpuUsage { user: 34, system: 12 };
        events.publish_exit(7 << 8, 1000, usage);
        events.consume_job(stopped.seq);
        assert!(events.snapshot(42, 2000, WSTOPPED).is_none());
        let exited = events.snapshot(42, 2000, WEXITED).unwrap();
        assert!(exited.kind == ChildEventKind::Exit);
        assert_eq!(exited.usage, usage);
        assert_eq!((exited.pid, exited.uid, exited.status), (42, 1000, 7 << 8));
    }
}
