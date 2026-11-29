use hx_abi::Errno;
use hx_abi::SysResult;
use super::{
    ext4::Ext4File,
    mount::resolve_mount,
    open_file,
    overlay::FileData,
    persistent::PersistentExecutable,
    OpenFlags,
};
use crate::mm::FrameTracker;
use alloc::{sync::Arc, vec::Vec};

/// File contents pinned to the object opened by exec, independent of its directory entry.
pub enum Executable {
    #[cfg_attr(not(feature = "oscomp_runner"), allow(dead_code))]
    Embedded(&'static [u8]),
    Snapshot(Vec<u8>),
    Overlay(FileData),
    Disk(Ext4File),
    Persistent(PersistentExecutable),
}

impl Executable {
    pub fn len(&self) -> usize {
        match self {
            Self::Embedded(data) => data.len(),
            Self::Snapshot(data) => data.len(),
            Self::Overlay(data) => data.len,
            Self::Disk(file) => file.len(),
            Self::Persistent(file) => file.len(),
        }
    }

    pub fn read_at(&self, offset: usize, buffer: &mut [u8]) -> usize {
        let data = match self {
            Self::Embedded(data) => *data,
            Self::Snapshot(data) => data.as_slice(),
            Self::Overlay(data) => return data.read_at(offset, buffer),
            Self::Disk(file) => return file.read_at(offset, buffer),
            Self::Persistent(file) => return file.read_at(offset, buffer),
        };
        let count = data.len().saturating_sub(offset).min(buffer.len());
        if count != 0 {
            buffer[..count].copy_from_slice(&data[offset..offset + count]);
        }
        count
    }

    pub(crate) fn device_id(&self) -> Option<u64> {
        match self {
            Self::Persistent(file) => Some(file.dev()),
            _ => None,
        }
    }

    pub(crate) fn cached_page(&self, offset: usize) -> Option<Arc<FrameTracker>> {
        match self {
            Self::Disk(file) => file.cached_page(offset),
            Self::Persistent(file) => file.cached_page(offset),
            _ => None,
        }
    }
}

pub fn open_executable(name: &str) -> SysResult<Executable> {
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.open_executable(name, rel);
    }
    open_file(name, OpenFlags::RDONLY)
        .map(|file| Executable::Snapshot(file.read_all()))
        .ok_or(Errno::ENOENT)
}
