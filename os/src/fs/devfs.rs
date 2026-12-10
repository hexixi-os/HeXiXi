use super::mount::TMPFS_MAGIC;
use super::opened::{opened_flags, update_flags};
use super::{default_statfs, open_directory_dentry, page_cache, random, stdio};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU32, Ordering};
use hx_abi::{Errno, OpenFlags, SeekFrom, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{
    Dentry, DirEntry, FileSystem, FileSystemType, FileType, Inode, InodeMeta, IoBuffering,
    MountFlags, OpenFile,
};

pub(crate) const DEV_DEVICE: u64 = 1 << 20;

pub(super) struct DevFs {
    fs_id: usize,
    root: Arc<Dentry>,
}

impl DevFs {
    pub(super) fn new() -> Arc<Self> {
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs: Weak<dyn FileSystem> = weak.clone();
            Self {
                fs_id: page_cache::new_fs_id(),
                root: Dentry::new_root(fs, Arc::new(DevNode::Root)),
            }
        })
    }
}

impl FileSystem for DevFs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }

    fn fs_type(&self) -> &'static str {
        "devtmpfs"
    }

    fn magic(&self) -> u64 {
        TMPFS_MAGIC
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        self.root.clone()
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(self.magic()))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) struct DevFsType;

impl FileSystemType for DevFsType {
    fn name(&self) -> &'static str {
        "devtmpfs"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["devfs"]
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        _flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(DevFs::new())
    }
}

#[derive(Clone, Copy)]
enum DevNode {
    Root,
    Misc,
    Shm,
    Device(DeviceKind, u64, (u32, u32)),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceKind {
    Null,
    Zero,
    Terminal,
    Full,
    Random,
    Rtc,
}

const NULL: DevNode = DevNode::Device(DeviceKind::Null, 301, (1, 3));
const RTC: DevNode = DevNode::Device(DeviceKind::Rtc, 308, (254, 0));
const DEVICES: &[(&str, DevNode)] = &[
    ("null", NULL),
    ("zero", DevNode::Device(DeviceKind::Zero, 302, (1, 5))),
    ("tty", DevNode::Device(DeviceKind::Terminal, 303, (0, 0))),
    (
        "console",
        DevNode::Device(DeviceKind::Terminal, 304, (0, 0)),
    ),
    ("full", DevNode::Device(DeviceKind::Full, 305, (1, 7))),
    ("random", DevNode::Device(DeviceKind::Random, 306, (1, 8))),
    ("urandom", DevNode::Device(DeviceKind::Random, 307, (1, 9))),
    ("rtc", RTC),
    ("rtc0", RTC),
    ("misc", DevNode::Misc),
    ("cpu_dma_latency", NULL),
    ("shm", DevNode::Shm),
];

impl DevNode {
    fn children(&self) -> SysResult<&'static [(&'static str, Self)]> {
        match self {
            Self::Root => Ok(DEVICES),
            Self::Misc => Ok(&[("rtc", RTC)]),
            Self::Shm => Ok(&[]),
            Self::Device(..) => Err(Errno::ENOTDIR),
        }
    }

    fn kind(&self) -> FileType {
        match self {
            Self::Root | Self::Misc | Self::Shm => FileType::Directory,
            Self::Device(..) => FileType::CharDevice,
        }
    }
}

impl Inode for DevNode {
    fn ino(&self) -> u64 {
        match self {
            Self::Root => 300,
            Self::Misc => 309,
            Self::Shm => 311,
            Self::Device(_, ino, _) => *ino,
        }
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        let kind = self.kind();
        let mut meta = InodeMeta::new(
            self.ino(),
            DEV_DEVICE,
            kind,
            if kind == FileType::Directory {
                0o755
            } else {
                0o666
            },
        );
        if let Self::Device(_, _, rdev) = self {
            meta.rdev = *rdev;
        }
        Ok(meta)
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        let (_, node) = self
            .children()?
            .iter()
            .find(|(child, _)| *child == name)
            .ok_or(Errno::ENOENT)?;
        Ok(Arc::new(*node))
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        Ok(self
            .children()?
            .iter()
            .skip(offset)
            .map(|(name, node)| DirEntry {
                name: String::from(*name),
                ino: node.ino(),
                kind: node.kind(),
            })
            .collect())
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        if flags.contains(OpenFlags::CREAT | OpenFlags::EXCL) {
            return Err(Errno::EEXIST);
        }
        let Self::Device(kind, _, _) = *self else {
            return open_directory_dentry(self, dentry, flags);
        };
        if flags.contains(OpenFlags::DIRECTORY) {
            return Err(Errno::ENOTDIR);
        }
        flags.read_write()?;
        let filesystem = dentry.as_ref().and_then(|entry| entry.fs());
        Ok(Arc::new(DeviceOpenFile {
            kind,
            inode: self,
            dentry,
            filesystem,
            flags: AtomicU32::new(opened_flags(flags).bits()),
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct DeviceOpenFile {
    kind: DeviceKind,
    inode: Arc<DevNode>,
    dentry: Option<Arc<Dentry>>,
    filesystem: Option<Arc<dyn FileSystem>>,
    flags: AtomicU32,
}

impl OpenFile for DeviceOpenFile {
    fn dentry(&self) -> Option<Arc<Dentry>> {
        self.dentry.clone()
    }

    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }

    fn filesystem(&self) -> Option<Arc<dyn FileSystem>> {
        self.filesystem.clone()
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::from_bits_retain(self.flags.load(Ordering::Relaxed))
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        update_flags(&self.flags, flags);
        Ok(())
    }

    fn io_buffering(&self) -> IoBuffering {
        if self.kind == DeviceKind::Terminal {
            IoBuffering::Buffered
        } else {
            IoBuffering::Streaming
        }
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        if !self.readable() {
            return Err(Errno::EBADF);
        }
        Ok(match self.kind {
            DeviceKind::Null | DeviceKind::Rtc => 0,
            DeviceKind::Zero | DeviceKind::Full => {
                buf.fill(0);
                buf.len()
            }
            DeviceKind::Random => random::fill_random_bytes(buf),
            DeviceKind::Terminal => return stdio::read_console(buf),
        })
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        if !self.writable() {
            return Err(Errno::EBADF);
        }
        match self.kind {
            DeviceKind::Null | DeviceKind::Zero => Ok(buf.len()),
            DeviceKind::Full => Err(Errno::ENOSPC),
            DeviceKind::Random => Ok(random::write_random_bytes(buf)),
            DeviceKind::Rtc => Err(Errno::EINVAL),
            DeviceKind::Terminal => Ok(stdio::write_console(buf)),
        }
    }

    fn seek(&self, _pos: SeekFrom) -> SysResult<usize> {
        match self.kind {
            DeviceKind::Terminal | DeviceKind::Rtc => Err(Errno::ESPIPE),
            _ => Ok(0),
        }
    }

    fn ioctl(&self, request: usize, arg: usize) -> SysResult<usize> {
        match self.kind {
            DeviceKind::Terminal => crate::syscall::fs::tty_ioctl(request, arg),
            DeviceKind::Rtc => crate::syscall::fs::rtc_ioctl(request, arg),
            _ => Err(Errno::ENOTTY),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn has_device_kind(file: &dyn OpenFile, kind: DeviceKind) -> bool {
    file.as_any()
        .downcast_ref::<DeviceOpenFile>()
        .map_or(false, |device| device.kind == kind)
}

pub(super) fn is_terminal(file: &dyn OpenFile) -> bool {
    has_device_kind(file, DeviceKind::Terminal)
}

pub(crate) fn is_zero_device(file: &dyn OpenFile) -> bool {
    has_device_kind(file, DeviceKind::Zero)
}
