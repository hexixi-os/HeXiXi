use hx_abi::SysResult;
use super::overlay::SymlinkCharge;
use crate::sync::IrqSpinLock;
use crate::task::current_credentials;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use hx_vfs_core::{FileType, InodeMeta};
use lazy_static::lazy_static;

pub(super) struct Symlink {
    target: Vec<u8>,
    identity: (u64, u64),
    links: AtomicU32,
    uid: AtomicU32,
    gid: AtomicU32,
    xattrs: IrqSpinLock<BTreeMap<String, Vec<u8>>>,
    charge: IrqSpinLock<Option<SymlinkCharge>>,
}

lazy_static! {
    static ref LOWER_LINKS: IrqSpinLock<BTreeMap<(u64, u64), Weak<Symlink>>> =
        IrqSpinLock::new(BTreeMap::new());
}

impl Symlink {
    pub fn new(
        target: Vec<u8>,
        identity: (u64, u64),
        charge: Option<SymlinkCharge>,
    ) -> Self {
        let (fsuid, fsgid) = crate::task::current_task()
            .and_then(|t| t.process.upgrade())
            .map_or((0, 0), |p| {
                let inner = p.inner_exclusive_access();
                (current_credentials().fsuid, current_credentials().fsgid)
            });
        Self {
            target,
            identity,
            links: AtomicU32::new(1),
            uid: AtomicU32::new(fsuid),
            gid: AtomicU32::new(fsgid),
            xattrs: IrqSpinLock::new(BTreeMap::new()),
            charge: IrqSpinLock::new(charge),
        }
    }

    pub fn set_owner_ids(&self, uid: Option<u32>, gid: Option<u32>) {
        if let Some(u) = uid {
            self.uid.store(u, Ordering::Relaxed);
        }
        if let Some(g) = gid {
            self.gid.store(g, Ordering::Relaxed);
        }
    }

    pub fn lower(fs: &super::ext4::Ext4Fs, inode: &super::ext4::Inode) -> SysResult<Arc<Self>> {
        let identity = fs.inode_identity(inode);
        if let Some(link) = LOWER_LINKS.lock().get(&identity).and_then(Weak::upgrade) {
            return Ok(link);
        }
        let link = Arc::new(Self::new(fs.read_symlink(inode)?, identity, None));
        link.set_owner_ids(Some(inode.uid), Some(inode.gid));
        link.links
            .store(u32::from(inode.link_count), Ordering::Relaxed);
        let mut links = LOWER_LINKS.lock();
        if let Some(link) = links.get(&identity).and_then(Weak::upgrade) {
            return Ok(link);
        }
        links.retain(|_, link| link.strong_count() != 0);
        links.insert(identity, Arc::downgrade(&link));
        Ok(link)
    }

    pub fn reserve_copy_up(&self) -> SysResult<Option<SymlinkCharge>> {
        if self.charge.lock().is_some() {
            Ok(None)
        } else {
            SymlinkCharge::new(self.target.len()).map(Some)
        }
    }

    pub fn commit_copy_up(&self, charge: SymlinkCharge) {
        *self.charge.lock() = Some(charge);
    }

    pub fn add_link(&self) {
        self.links.fetch_add(1, Ordering::Relaxed);
    }

    pub fn detach(&self) {
        let _ = self
            .links
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_sub(1)
            });
    }

    pub fn target(&self) -> &[u8] {
        &self.target
    }

    pub fn metadata(&self) -> InodeMeta {
        let (dev, ino) = self.identity;
        let mut meta = InodeMeta::new(ino, dev, FileType::Symlink, 0o777);
        meta.uid = self.uid.load(Ordering::Relaxed);
        meta.gid = self.gid.load(Ordering::Relaxed);
        meta.nlink = self.links.load(Ordering::Relaxed);
        meta.size = self.target.len() as u64;
        meta.blocks = meta.size / 512 + u64::from(meta.size % 512 != 0);
        meta
    }

    pub fn xattr_op(
        &self,
        name: &str,
        set_val: Option<(&[u8], usize)>,
        remove: bool,
    ) -> SysResult<Vec<u8>> {
        super::overlay::apply_xattr_map(&mut self.xattrs.lock(), name, set_val, remove)
    }
}
