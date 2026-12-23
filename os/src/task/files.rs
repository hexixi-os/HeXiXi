//! Descriptor numbers and their flags belong to a Files table; offsets and
//! status flags belong to the shared OpenFile. Close callbacks run only after detach.
use crate::fs::OpenFile;
use crate::sync::IrqSpinLock;
use alloc::{sync::Arc, vec::Vec};
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};

pub(crate) type Description = Arc<dyn OpenFile>;

/// A record-lock owner, independent of all ABI PID/TID values and Arc addresses.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FilesId(usize);

static NEXT_FILES_ID: AtomicUsize = AtomicUsize::new(1);

/// One Arc per task binding (or child under construction). Transient accesses
/// hold Arc<Files>, not this owner: they cannot keep a dead task's slots alive.
/// Move the binding out before dropping it; final close can call into the VFS.
pub(crate) struct FileBinding {
    files: Arc<Files>,
    installed: bool,
}

impl FileBinding {
    pub(super) fn new(files: Arc<Files>) -> Arc<Self> {
        Arc::new(Self {
            files,
            installed: true,
        })
    }

    pub(crate) fn table(&self) -> &Arc<Files> {
        &self.files
    }

    // Exec-fd escrow is covered by the host fault-injection tests in
    // tools/oscomp/tests/exec_files.rs; the kernel exec path does not call it yet.
    #[allow(dead_code)]
    fn exec_draft(table: Table) -> Arc<Self> {
        Arc::new(Self {
            files: Files::new(table),
            installed: false,
        })
    }

    // Neither the future binding nor its table has been published or cloned.
    #[allow(dead_code)]
    fn uninstalled(&mut self) -> &mut Table {
        debug_assert!(!self.installed);
        Arc::get_mut(&mut self.files).unwrap().0.get_mut()
    }
}

impl Drop for FileBinding {
    fn drop(&mut self) {
        if !self.installed {
            return;
        }
        let files = self.table();
        let closed = files.retire();
        crate::syscall::lock::release_files_locks(files.id());
        for file in closed {
            crate::syscall::lock::on_file_closed(files.id(), &file);
        }
    }
}

/// Constructing a copied table is not binding it. If spawn or unshare rolls
/// back, drop the draft references without delivering fd-close notifications.
pub(crate) enum InheritedFiles {
    Shared(Arc<FileBinding>),
    Copy(Arc<Files>),
}

impl InheritedFiles {
    pub(super) fn bind(self) -> Arc<FileBinding> {
        match self {
            Self::Shared(binding) => binding,
            Self::Copy(draft) => FileBinding::new(draft),
        }
    }
}

enum Slot {
    Free,
    Reserved { generation: u64, cloexec: bool },
    Open { file: Description, cloexec: bool },
}

#[derive(Clone, Copy)]
struct Key {
    fd: usize,
    generation: u64,
}

#[derive(Default)]
struct Table {
    slots: Vec<Slot>,
    // A lower bound on the first free slot. No free slot precedes this index.
    hint: usize,
    used: usize,
    generation: u64,
    retired: bool,
}

impl Table {
    fn next_fd(&self, minimum: usize, limit: usize) -> SysResult<usize> {
        if self.retired {
            return Err(Errno::EBADF);
        }
        let start = minimum.max(self.hint);
        let end = self.slots.len().min(limit);
        if self.used < self.slots.len() {
            if let Some(fd) = (start..end).find(|&fd| matches!(self.slots[fd], Slot::Free)) {
                return Ok(fd);
            }
        }
        let fd = start.max(end);
        if fd >= limit {
            Err(Errno::EMFILE)
        } else {
            Ok(fd)
        }
    }

    fn grow(&mut self, fd: usize) -> SysResult<()> {
        if fd >= self.slots.len() {
            self.slots
                .try_reserve(fd + 1 - self.slots.len())
                .map_err(|_| Errno::ENOMEM)?;
            self.slots.resize_with(fd + 1, || Slot::Free);
        }
        Ok(())
    }

    fn opened(&self, fd: usize) -> Option<&Description> {
        match self.slots.get(fd) {
            Some(Slot::Open { file, .. }) => Some(file),
            _ => None,
        }
    }

    fn occupy(&mut self, fd: usize, slot: Slot) {
        debug_assert!(matches!(self.slots[fd], Slot::Free));
        self.slots[fd] = slot;
        self.used += 1;
        if fd == self.hint {
            self.hint += 1;
        }
    }

    fn free(&mut self, fd: usize) -> Slot {
        debug_assert!(!matches!(self.slots[fd], Slot::Free));
        self.used -= 1;
        self.hint = self.hint.min(fd);
        core::mem::replace(&mut self.slots[fd], Slot::Free)
    }

    fn reserve(&mut self, limit: usize, cloexec: bool) -> SysResult<Key> {
        let fd = self.next_fd(0, limit)?;
        let generation = self.generation.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        self.grow(fd)?;
        self.generation = generation;
        self.occupy(
            fd,
            Slot::Reserved {
                generation,
                cloexec,
            },
        );
        self.hint = fd + 1;
        Ok(Key { fd, generation })
    }

    fn reserved_flags(&self, key: Key) -> Option<bool> {
        match self.slots.get(key.fd) {
            Some(Slot::Reserved {
                generation,
                cloexec,
            }) if *generation == key.generation => Some(*cloexec),
            _ => None,
        }
    }

    fn cancel(&mut self, key: Key) {
        if self.reserved_flags(key).is_some() {
            let reserved = self.free(key.fd);
            debug_assert!(matches!(reserved, Slot::Reserved { .. }));
        }
    }

    fn range(&self, first: usize, last: usize) -> Range<usize> {
        let len = self.slots.len();
        first.min(len)..last.saturating_add(1).min(len)
    }

    fn is_close_candidate(slot: &Slot, cloexec_only: bool) -> bool {
        matches!(slot, Slot::Open { cloexec, .. } if *cloexec || !cloexec_only)
    }

    fn close_count(&self, range: Range<usize>, cloexec_only: bool) -> usize {
        self.slots[range]
            .iter()
            .filter(|slot| Self::is_close_candidate(slot, cloexec_only))
            .count()
    }

    fn detach_into(
        &mut self,
        range: Range<usize>,
        cloexec_only: bool,
        detached: &mut Vec<Description>,
    ) {
        for fd in range {
            if Self::is_close_candidate(&self.slots[fd], cloexec_only) {
                if let Slot::Open { file, .. } = self.free(fd) {
                    detached.push(file);
                }
            }
        }
    }

    fn detach_matching(
        &mut self,
        range: Range<usize>,
        cloexec_only: bool,
    ) -> SysResult<Vec<Description>> {
        let count = self.close_count(range.clone(), cloexec_only);
        let mut detached = Vec::new();
        detached
            .try_reserve_exact(count)
            .map_err(|_| Errno::ENOMEM)?;
        self.detach_into(range, cloexec_only, &mut detached);
        Ok(detached)
    }

    fn open_span(&self) -> usize {
        self.slots
            .iter()
            .rposition(|slot| matches!(slot, Slot::Open { .. }))
            .map_or(0, |fd| fd + 1)
    }

    fn copy_open_prefix(&self, len: usize, copy: &mut Self) {
        debug_assert!(copy.slots.is_empty() && copy.slots.capacity() >= len);
        for (fd, slot) in self.slots[..len].iter().enumerate() {
            copy.slots.push(Slot::Free);
            if let Slot::Open { file, cloexec } = slot {
                copy.occupy(
                    fd,
                    Slot::Open {
                        file: file.clone(),
                        cloexec: *cloexec,
                    },
                );
            }
        }
    }

    #[allow(dead_code)]
    fn exec_capacity(&self, shared: bool) -> ExecFdCapacity {
        let span = self.open_span();
        ExecFdCapacity {
            slots: if shared { span } else { 0 },
            closes: self.close_count(0..span, true),
        }
    }
}

#[derive(Debug)]
#[allow(dead_code)]
pub(super) struct ExecFdCapacity {
    slots: usize,
    closes: usize,
}

/// Capacity only: no open descriptions are copied until convergence. The
/// optional binding shell keeps Arc allocation out of the commit path too.
#[allow(dead_code)]
pub(super) struct ExecFiles {
    draft: Option<Arc<FileBinding>>,
    closed: Vec<Description>,
}

#[allow(dead_code)]
impl ExecFiles {
    pub(super) fn prepare(files: &Files, shared: bool) -> SysResult<Self> {
        let capacity = files.0.lock().exec_capacity(shared);
        let mut closed = Vec::new();
        reserve_empty(&mut closed, capacity.closes)?;
        let draft = if shared {
            let mut table = Table::default();
            reserve_empty(&mut table.slots, capacity.slots)?;
            Some(FileBinding::exec_draft(table))
        } else {
            None
        };
        Ok(Self { draft, closed })
    }

    fn draft_table(&mut self) -> &mut Table {
        Arc::get_mut(self.draft.as_mut().expect("new owner during exec"))
            .unwrap()
            .uninstalled()
    }

    /// The caller drops all spinlocks before allocating or retrying.
    pub(super) fn reserve(&mut self, capacity: ExecFdCapacity) -> SysResult<()> {
        if capacity.slots != 0 {
            reserve_empty(&mut self.draft_table().slots, capacity.slots)?;
        }
        reserve_empty(&mut self.closed, capacity.closes)
    }

    /// Check capacity and take the snapshot under the same table lock. A miss
    /// leaves both the live binding and the draft contents untouched. Only the
    /// exec caller can duplicate its binding, so private cannot become shared.
    pub(super) fn finish(
        &mut self,
        files: &Files,
        shared: bool,
    ) -> Result<Option<Arc<FileBinding>>, ExecFdCapacity> {
        let mut source = files.0.lock();
        let capacity = source.exec_capacity(shared);
        if self.closed.capacity() < capacity.closes
            || shared && self.draft_table().slots.capacity() < capacity.slots
        {
            return Err(capacity);
        }
        if !shared {
            if capacity.closes != 0 {
                let span = source.slots.len();
                source.detach_into(0..span, true, &mut self.closed);
            }
            return Ok(None);
        }
        let span = capacity.slots;
        source.copy_open_prefix(span, self.draft_table());
        drop(source);
        let mut draft = self.draft.take().unwrap();
        let binding = Arc::get_mut(&mut draft).unwrap();
        if capacity.closes != 0 {
            binding
                .uninstalled()
                .detach_into(0..span, true, &mut self.closed);
        }
        binding.installed = true;
        Ok(Some(draft))
    }

    pub(super) fn into_closed(self) -> Vec<Description> {
        self.closed
    }
}

#[allow(dead_code)]
fn reserve_empty<T>(buffer: &mut Vec<T>, capacity: usize) -> SysResult<()> {
    debug_assert!(buffer.is_empty());
    // Geometric growth keeps retries bounded under concurrent slot growth.
    buffer.try_reserve(capacity).map_err(|_| Errno::ENOMEM)
}

/// Lockdep level 4. Slot operations do not acquire PCB or binding locks;
/// return descriptions to the caller for any VFS callback.
pub(crate) struct Files(IrqSpinLock<Table>, FilesId);

impl Files {
    fn new(table: Table) -> Arc<Self> {
        let id = NEXT_FILES_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("FilesId exhausted");
        Arc::new(Self(
            IrqSpinLock::new_leveled(table, 4, "File descriptor table"),
            FilesId(id),
        ))
    }

    pub(crate) fn id(&self) -> FilesId {
        self.1
    }

    pub(super) fn stdio() -> Arc<Self> {
        let mut table = Table::default();
        for file in [
            Arc::new(crate::fs::Stdin) as Description,
            Arc::new(crate::fs::Stdout),
            Arc::new(crate::fs::Stdout),
        ] {
            let fd = table.slots.len();
            table.slots.push(Slot::Free);
            table.occupy(
                fd,
                Slot::Open {
                    file,
                    cloexec: false,
                },
            );
        }
        Self::new(table)
    }

    pub(crate) fn contains(&self, fd: usize) -> bool {
        self.0.lock().opened(fd).is_some()
    }

    pub(crate) fn contains_description(&self, fd: usize, file: &Description) -> bool {
        self.0
            .lock()
            .opened(fd)
            .map_or(false, |current| Arc::ptr_eq(current, file))
    }

    pub(crate) fn lookup(&self, fd: usize) -> Option<Description> {
        self.0.lock().opened(fd).cloned()
    }

    /// The filter is only a metadata/type check; it must not acquire other locks.
    #[cfg(feature = "process_probe")]
    pub(super) fn occupied(&self) -> usize { self.0.lock().used }
    pub(crate) fn contains_file(&self, file: &Description) -> bool {
        self.0.lock().slots.iter().any(|slot| match slot {
            Slot::Open { file: current, .. } => Arc::ptr_eq(current, file),
            _ => false,
        })
    }

    pub(crate) fn open_fds(&self) -> Vec<usize> {
        self.0
            .lock()
            .slots
            .iter()
            .enumerate()
            .filter_map(|(fd, slot)| matches!(slot, Slot::Open { .. }).then_some(fd))
            .collect()
    }

    /// The filter is only a metadata/type check; it must not acquire other locks.
    pub(crate) fn open_files(&self, filter: impl Fn(&dyn OpenFile) -> bool) -> Vec<Description> {
        self.0
            .lock()
            .slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::Open { file, .. } if filter(file.as_ref()) => Some(file.clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn select_files(
        &self,
        count: usize,
        want: impl Fn(usize) -> bool,
    ) -> Vec<Option<Description>> {
        let table = self.0.lock();
        (0..count)
            .map(|fd| {
                if want(fd) {
                    table.opened(fd).cloned()
                } else {
                    None
                }
            })
            .collect()
    }

    pub(crate) fn reserve(
        self: &Arc<Self>,
        limit: usize,
        cloexec: bool,
    ) -> SysResult<FdReservation> {
        Ok(Reservation {
            files: self.clone(),
            keys: Some([self.0.lock().reserve(limit, cloexec)?]),
        })
    }

    pub(crate) fn reserve_pair(
        self: &Arc<Self>,
        limit: usize,
        cloexec: bool,
    ) -> SysResult<Reservation<2>> {
        let mut table = self.0.lock();
        let first = table.reserve(limit, cloexec)?;
        let second = match table.reserve(limit, cloexec) {
            Ok(key) => key,
            Err(error) => {
                table.cancel(first);
                return Err(error);
            }
        };
        Ok(Reservation {
            files: self.clone(),
            keys: Some([first, second]),
        })
    }

    pub(crate) fn duplicate_min(
        &self,
        old: usize,
        minimum: Option<usize>,
        limit: usize,
        cloexec: bool,
    ) -> SysResult<usize> {
        let mut table = self.0.lock();
        if table.opened(old).is_none() {
            return Err(Errno::EBADF);
        }
        if minimum.map_or(false, |min| min >= limit) {
            return Err(Errno::EINVAL);
        }
        let minimum = minimum.unwrap_or(0);
        let advance_hint = minimum <= table.hint;
        let fd = table.next_fd(minimum, limit)?;
        table.grow(fd)?;
        let file = table.opened(old).unwrap().clone();
        table.occupy(fd, Slot::Open { file, cloexec });
        if advance_hint {
            table.hint = fd + 1;
        }
        Ok(fd)
    }

    pub(crate) fn replace_at(
        &self,
        old: usize,
        new: usize,
        limit: usize,
        cloexec: bool,
    ) -> SysResult<Option<Description>> {
        let mut table = self.0.lock();
        if new >= limit || table.opened(old).is_none() {
            return Err(Errno::EBADF);
        }
        if matches!(table.slots.get(new), Some(Slot::Reserved { .. })) {
            return Err(Errno::EBUSY);
        }
        table.grow(new)?;
        let file = table.opened(old).unwrap().clone();
        let slot = Slot::Open { file, cloexec };
        if matches!(table.slots[new], Slot::Free) {
            table.occupy(new, slot);
            Ok(None)
        } else {
            match core::mem::replace(&mut table.slots[new], slot) {
                Slot::Open { file, .. } => Ok(Some(file)),
                _ => unreachable!(),
            }
        }
    }

    /// Read or update flags in one lock acquisition. ioctl additionally rejects O_PATH.
    pub(crate) fn fd_flags(&self, fd: usize, set: Option<bool>, ioctl: bool) -> SysResult<usize> {
        let mut table = self.0.lock();
        match table.slots.get_mut(fd) {
            Some(Slot::Open { file, cloexec }) => {
                if ioctl && file.as_any().is::<crate::fs::PathOpenFile>() {
                    return Err(Errno::EBADF);
                }
                if let Some(set) = set {
                    *cloexec = set;
                }
                Ok(*cloexec as usize)
            }
            _ => Err(Errno::EBADF),
        }
    }

    pub(crate) fn detach(&self, fd: usize) -> SysResult<Description> {
        let mut table = self.0.lock();
        if table.opened(fd).is_none() {
            return Err(Errno::EBADF);
        }
        match table.free(fd) {
            Slot::Open { file, .. } => Ok(file),
            _ => unreachable!(),
        }
    }

    pub(crate) fn close_range(
        &self,
        first: usize,
        last: usize,
        cloexec: bool,
    ) -> SysResult<Vec<Description>> {
        let mut table = self.0.lock();
        let range = table.range(first, last);
        if !cloexec {
            return table.detach_matching(range, false);
        }
        for slot in &mut table.slots[range] {
            match slot {
                Slot::Reserved { cloexec, .. } | Slot::Open { cloexec, .. } => *cloexec = true,
                Slot::Free => (),
            }
        }
        Ok(Vec::new())
    }

    pub(crate) fn detach_cloexec(&self) -> SysResult<Vec<Description>> {
        let mut table = self.0.lock();
        let len = table.slots.len();
        table.detach_matching(0..len, true)
    }

    pub(super) fn snapshot(&self) -> SysResult<Arc<Self>> {
        let table = self.0.lock();
        let len = table.open_span();
        let mut copy = Table::default();
        copy.slots
            .try_reserve_exact(len)
            .map_err(|_| Errno::ENOMEM)?;
        table.copy_open_prefix(len, &mut copy);
        drop(table);
        Ok(Self::new(copy))
    }

    /// The last task binding retires the table, even with transient work references.
    fn retire(&self) -> impl Iterator<Item = Description> {
        let slots = {
            let mut table = self.0.lock();
            table.retired = true;
            table.hint = 0;
            table.used = 0;
            core::mem::take(&mut table.slots)
        };
        slots.into_iter().filter_map(|slot| match slot {
            Slot::Open { file, .. } => Some(file),
            _ => None,
        })
    }
}

pub(crate) type FdReservation = Reservation<1>;

/// Not clonable. Only these keys can install or cancel their reserved slots.
#[must_use]
pub(crate) struct Reservation<const N: usize> {
    files: Arc<Files>,
    keys: Option<[Key; N]>,
}

impl<const N: usize> Reservation<N> {
    pub(crate) fn install(mut self, files: [Description; N]) -> SysResult<[usize; N]> {
        let mut table = self.files.0.lock();
        let keys = self.keys.unwrap();
        let mut flags = [false; N];
        for (key, flag) in keys.iter().zip(flags.iter_mut()) {
            *flag = table.reserved_flags(*key).ok_or(Errno::EBADF)?;
        }
        for ((key, cloexec), file) in keys.iter().zip(flags).zip(files) {
            table.slots[key.fd] = Slot::Open { file, cloexec };
        }
        drop(table);
        self.keys = None;
        Ok(keys.map(|key| key.fd))
    }
}

impl<const N: usize> Drop for Reservation<N> {
    fn drop(&mut self) {
        if let Some(keys) = self.keys {
            let mut table = self.files.0.lock();
            for key in keys {
                table.cancel(key);
            }
        }
    }
}
