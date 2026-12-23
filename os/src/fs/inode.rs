use super::persistent::{EasyFsStorage, MAGIC};
use crate::drivers::BLOCK_DEVICE;
use alloc::sync::{Arc, Weak};
use core::any::Any;
use hx_abi::{StatFs, SysResult};
use hx_vfs_core::{Dentry, FileSystem};
use lazy_static::lazy_static;

pub(super) struct EasyFsRootFs {
    storage: Arc<EasyFsStorage>,
    root: Arc<Dentry>,
}

impl EasyFsRootFs {
    pub(super) fn new() -> Arc<Self> {
        ROOT_FS.clone()
    }

    fn open_boot_device() -> Arc<Self> {
        let disk = BLOCK_DEVICE.clone();
        let readonly = disk.is_read_only();
        let storage = EasyFsStorage::new(disk, readonly, true).expect("open EasyFS boot device");
        Arc::new_cyclic(|weak: &Weak<Self>| Self {
            root: storage.root_dentry(weak.clone()),
            storage,
        })
    }
}

impl FileSystem for EasyFsRootFs {
    fn fs_id(&self) -> usize {
        self.storage.fs_id()
    }

    fn fs_type(&self) -> &'static str {
        "easyfs"
    }

    fn magic(&self) -> u64 {
        MAGIC
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        self.root.clone()
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(self.storage.statfs())
    }

    fn sync(&self) -> SysResult<()> {
        self.storage.sync()
    }

    fn is_read_only(&self) -> bool {
        self.storage.readonly()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

lazy_static! {
    static ref ROOT_FS: Arc<EasyFsRootFs> = EasyFsRootFs::open_boot_device();
}

pub fn list_apps() {
    println!("/**** APPS ****");
    let inode = ROOT_FS.root_dentry().inode().expect("EasyFS root inode");
    for entry in inode.readdir(0).unwrap_or_default() {
        println!("{}", entry.name);
    }
    println!("**************/");
}
