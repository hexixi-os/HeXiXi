use super::{
    overlay::{FileData, OverlayInode},
    page_cache::FramePageBacking,
};
use crate::config::PAGE_SIZE;
use crate::mm::FrameTracker;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use hx_abi::{Errno, SysResult};
use hx_vfs_core::{CacheAccess, Dentry, FileType, Inode};

/// File contents pinned to the object opened by exec, independent of its directory entry.
pub enum Executable {
    #[cfg_attr(not(feature = "oscomp_runner"), allow(dead_code))]
    Embedded(&'static [u8]),
    Snapshot(Vec<u8>),
    Overlay(FileData),
    Inode {
        inode: Arc<dyn Inode>,
        dev: Option<u64>,
        _lease: Option<Box<dyn Send + Sync>>,
    },
}

impl Executable {
    pub(super) fn from_inode(
        inode: Arc<dyn Inode>,
        dev: Option<u64>,
        lease: Option<Box<dyn Send + Sync>>,
    ) -> Self {
        Self::Inode {
            inode,
            dev,
            _lease: lease,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Embedded(data) => data.len(),
            Self::Snapshot(data) => data.len(),
            Self::Overlay(data) => data.len,
            Self::Inode { inode, .. } => inode.metadata().map_or(0, |meta| meta.size as usize),
        }
    }

    pub fn read_at(&self, offset: usize, buffer: &mut [u8]) -> usize {
        let data = match self {
            Self::Embedded(data) => *data,
            Self::Snapshot(data) => data.as_slice(),
            Self::Overlay(data) => return data.read_at(offset, buffer),
            Self::Inode { inode, .. } => return inode.read_at(offset, buffer).unwrap_or(0),
        };
        let count = data.len().saturating_sub(offset).min(buffer.len());
        if count != 0 {
            buffer[..count].copy_from_slice(&data[offset..offset + count]);
        }
        count
    }

    pub(crate) fn device_id(&self) -> Option<u64> {
        match self {
            Self::Inode { dev, .. } => *dev,
            _ => None,
        }
    }

    /// Warms the page cache for `[offset, offset + len)` and returns the frames so the
    /// caller can keep them pinned until a subsequent under-lock lookup hits the cache.
    pub fn prefetch_pages(&self, offset: usize, len: usize) -> Vec<Arc<FrameTracker>> {
        let Self::Inode { inode, .. } = self else {
            return Vec::new();
        };
        if len == 0 {
            return Vec::new();
        }
        let Some(cache) = inode.page_cache() else {
            return Vec::new();
        };
        let first = offset / PAGE_SIZE;
        let last = offset
            .saturating_add(len)
            .saturating_add(PAGE_SIZE - 1)
            / PAGE_SIZE;
        let mut frames = Vec::new();
        for idx in first..last {
            if let Ok(Some(page)) = cache.get_or_load_page(idx as u64, CacheAccess::Fault) {
                if let Some(backing) = page.backing().as_any().downcast_ref::<FramePageBacking>() {
                    frames.push(backing.frame().clone());
                }
            }
        }
        frames
    }

    pub(crate) fn cached_page(&self, offset: usize) -> Option<Arc<FrameTracker>> {
        let Self::Inode { inode, .. } = self else {
            return None;
        };
        if offset >= self.len() || offset % PAGE_SIZE != 0 {
            return None;
        }
        let page = inode
            .page_cache()?
            .get_or_load_page((offset / PAGE_SIZE) as u64, CacheAccess::Fault)
            .ok()
            .flatten()?;
        Some(
            page.backing()
                .as_any()
                .downcast_ref::<FramePageBacking>()?
                .frame()
                .clone(),
        )
    }
}

pub fn open_executable(name: &str) -> SysResult<Executable> {
    let root = super::root_dentry();
    let dentry = hx_vfs_core::resolve_path(&root, &root, name, true)?;
    open_dentry_executable(&dentry)
}

pub fn open_dentry_executable(dentry: &Dentry) -> SysResult<Executable> {
    let inode = super::inode_at(dentry)?;
    let meta = inode.metadata()?;
    if meta.kind != FileType::Regular {
        return Err(Errno::EACCES);
    }
    if let Some(overlay) = inode.as_any().downcast_ref::<OverlayInode>() {
        return overlay.open_executable();
    }
    if let Some(result) = super::persistent::open_executable(&inode) {
        let (dev, lease) = result?;
        return Ok(Executable::from_inode(inode, Some(dev), Some(lease)));
    }
    if inode.page_cache().is_some() {
        return Ok(Executable::from_inode(inode, None, None));
    }
    let mut bytes = alloc::vec![0; usize::try_from(meta.size).map_err(|_| Errno::EFBIG)?];
    let mut offset = 0;
    while offset < bytes.len() {
        let count = inode.read_at(offset, &mut bytes[offset..])?;
        if count == 0 {
            break;
        }
        offset += count;
    }
    bytes.truncate(offset);
    Ok(Executable::Snapshot(bytes))
}
