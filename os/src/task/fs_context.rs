use alloc::sync::Arc;
use hx_vfs_core::Dentry;
use crate::sync::IrqSpinLock;

/// Shared by tasks only when explicitly inherited with CLONE_FS (or by
/// legacy teaching threads). The lock protects all three fields together.
pub(crate) struct FsContext(IrqSpinLock<FsState>);

#[derive(Clone)]
struct FsState {
    cwd: Arc<Dentry>,
    root: Arc<Dentry>,
    umask: u32,
}

impl FsContext {
    fn new(state: FsState) -> Arc<Self> {
        Arc::new(Self(IrqSpinLock::new_leveled(state, 4, "Filesystem context")))
    }

    pub(super) fn initial() -> Arc<Self> {
        let root = crate::fs::root_dentry();
        Self::new(FsState { cwd: root.clone(), root, umask: 0o022 })
    }

    pub(super) fn snapshot(&self) -> Arc<Self> {
        let state = self.0.lock().clone();
        Self::new(state)
    }

    pub(crate) fn directories(&self) -> (Arc<Dentry>, Arc<Dentry>) {
        let state = self.0.lock();
        (state.cwd.clone(), state.root.clone())
    }

    pub(crate) fn cwd(&self) -> Arc<Dentry> {
        self.0.lock().cwd.clone()
    }

    pub(crate) fn root(&self) -> Arc<Dentry> {
        self.0.lock().root.clone()
    }

    pub(crate) fn set_cwd(&self, cwd: Arc<Dentry>) {
        let old = core::mem::replace(&mut self.0.lock().cwd, cwd);
        drop(old);
    }

    pub(crate) fn set_root(&self, root: Arc<Dentry>) {
        let old = core::mem::replace(&mut self.0.lock().root, root);
        drop(old);
    }

    pub(crate) fn umask(&self) -> u32 {
        self.0.lock().umask
    }

    pub(crate) fn set_umask(&self, umask: u32) -> u32 {
        core::mem::replace(&mut self.0.lock().umask, umask & 0o777)
    }
}
