//! Only a running task may replace its own credential snapshot. No other
//! task writes it, including during group teardown. Prepare changes outside
//! locks, then publish the complete immutable value under group -> task.
use alloc::{sync::Arc, vec::Vec};
use hx_abi::SysResult;

#[derive(Clone)]
pub(crate) struct Credentials {
    pub(crate) uid: u32,
    pub(crate) euid: u32,
    pub(crate) suid: u32,
    pub(crate) fsuid: u32,
    pub(crate) gid: u32,
    pub(crate) egid: u32,
    pub(crate) sgid: u32,
    pub(crate) fsgid: u32,
    pub(crate) groups: Vec<u32>,
    pub(crate) keepcaps: bool,
    pub(crate) no_new_privs: bool,
    pub(crate) caps: [[u32; 3]; 2],
    pub(crate) cap_bounding: [u32; 2],
}

impl Credentials {
    pub(super) fn initial() -> Arc<Self> {
        Arc::new(Self {
            uid: 0,
            euid: 0,
            suid: 0,
            fsuid: 0,
            gid: 0,
            egid: 0,
            sgid: 0,
            fsgid: 0,
            groups: Vec::new(),
            keepcaps: false,
            no_new_privs: false,
            caps: [[u32::MAX, u32::MAX, 0], [0x1ff, 0x1ff, 0]],
            cap_bounding: [u32::MAX, 0x1ff],
        })
    }

    pub(super) fn for_exec(self: Arc<Self>) -> Arc<Self> {
        // The common case already has the exact post-exec IDs and caps.
        // Reuse the immutable snapshot (including supplementary groups).
        let clear_caps = self.uid != 0 && self.euid != 0;
        if !self.keepcaps && self.suid == self.euid && self.fsuid == self.euid
            && self.sgid == self.egid && self.fsgid == self.egid
            && (!clear_caps || self.caps.iter().all(|cap| cap[0] == 0 && cap[1] == 0))
        {
            return self;
        }
        let mut next = (*self).clone();
        next.suid = next.euid;
        next.sgid = next.egid;
        next.fsuid = next.euid;
        next.fsgid = next.egid;
        next.keepcaps = false;
        if clear_caps {
            for [effective, permitted, _] in &mut next.caps {
                *effective = 0;
                *permitted = 0;
            }
        }
        Arc::new(next)
    }

    pub(crate) fn update_uids(&mut self, uid: u32, euid: u32, suid: u32) {
        let lost_root =
            [self.uid, self.euid, self.suid].contains(&0) && ![uid, euid, suid].contains(&0);
        for [effective, permitted, _] in &mut self.caps {
            if lost_root && !self.keepcaps {
                *permitted = 0;
                *effective = 0;
            } else if self.euid == 0 && euid != 0 {
                *effective = 0;
            } else if self.euid != 0 && euid == 0 {
                *effective = *permitted;
            }
        }
        self.uid = uid;
        self.euid = euid;
        self.suid = suid;
        self.fsuid = euid;
    }
}

impl super::TaskControlBlock {
    pub(crate) fn credentials(&self) -> Arc<Credentials> {
        self.inner_exclusive_access().credentials.clone()
    }
}

pub(crate) fn current_credentials() -> Arc<Credentials> {
    super::current_task().unwrap().credentials()
}

pub(crate) fn update_credentials(change: impl FnOnce(&mut Credentials) -> SysResult) -> SysResult {
    let task = super::current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    let mut next = (*task.credentials()).clone();
    let result = change(&mut next)?;
    let next = Arc::new(next);
    let mut group = process.inner_exclusive_access();
    let leader = task.linux_tid() == process.getpid();
    let old_leader = if leader {
        // Keep the legacy process-level fields in sync for permission checks
        // that have not yet moved to the per-task snapshot (prlimit/mlock/etc.).
        group.uid = next.uid;
        group.euid = next.euid;
        group.suid = next.suid;
        group.fsuid = next.fsuid;
        group.gid = next.gid;
        group.egid = next.egid;
        group.sgid = next.sgid;
        group.fsgid = next.fsgid;
        group.groups = next.groups.clone();
        group.keepcaps = next.keepcaps;
        group.no_new_privs = next.no_new_privs;
        group.caps = next.caps;
        group.cap_bounding = next.cap_bounding;
        Some(core::mem::replace(&mut group.leader_cred, next.clone()))
    } else { None };
    let old = core::mem::replace(&mut task.inner_exclusive_access().credentials, next);
    drop(group);
    drop((old, old_leader));
    Ok(result)
}
