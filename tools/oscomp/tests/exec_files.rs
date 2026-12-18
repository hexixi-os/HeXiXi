//! Host fault-injection tests of the actual kernel table code. Only lock,
//! file-description and record-lock callback plumbing is replaced.
#![allow(dead_code)]

extern crate alloc;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::Arc,
};

#[path = "../../../os/src/task/files.rs"]
mod files;

mod fs {
    use std::{any::Any, sync::Arc};

    pub(crate) fn open_description(file: Arc<dyn OpenFile>) -> Arc<dyn OpenFile> {
        file
    }

    pub(crate) trait OpenFile: Any + Send + Sync {
        fn as_any(&self) -> &dyn Any;
    }

    macro_rules! file_kind {
        ($name:ident) => {
            pub(crate) struct $name;
            impl OpenFile for $name {
                fn as_any(&self) -> &dyn Any {
                    self
                }
            }
        };
    }
    file_kind!(Stdin);
    file_kind!(Stdout);
    file_kind!(PathOpenFile);
}

mod sync {
    pub(crate) struct IrqSpinLock<T>(std::sync::Mutex<T>);

    impl<T> IrqSpinLock<T> {
        pub(crate) fn new_leveled(value: T, _: usize, _: &str) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
        pub(crate) fn get_mut(&mut self) -> &mut T {
            self.0.get_mut().unwrap()
        }
    }
}

mod syscall {
    pub(crate) mod lock {
        use crate::files::{Description, FilesId};
        use std::cell::Cell;
        thread_local! { pub(crate) static RETIRED: Cell<usize> = const { Cell::new(0) }; }
        pub(crate) fn on_file_closed(_: FilesId, _: &Description) {}
        pub(crate) fn release_files_locks(_: FilesId) {
            RETIRED.with(|count| count.set(count.get() + 1));
        }
    }
}

struct InjectOom;
thread_local! { static NO_ALLOC: Cell<bool> = const { Cell::new(false) }; }

unsafe impl GlobalAlloc for InjectOom {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if NO_ALLOC.try_with(Cell::get).unwrap_or(false) {
            std::ptr::null_mut()
        } else {
            System.alloc(layout)
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }
}

#[global_allocator]
static ALLOCATOR: InjectOom = InjectOom;

fn without_alloc<T>(f: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            NO_ALLOC.with(|flag| flag.set(false));
        }
    }
    NO_ALLOC.with(|flag| flag.set(true));
    let _restore = Restore;
    f()
}

use files::{ExecFiles, Files};
use hx_abi::Errno;

#[test]
fn private_prepare_oom_is_reversible_and_commit_does_not_allocate() {
    let source = Files::stdio();
    let file = source.lookup(2).unwrap();
    source.fd_flags(2, Some(true), false).unwrap();
    assert!(matches!(
        without_alloc(|| ExecFiles::prepare(&source, false)),
        Err(Errno::ENOMEM)
    ));
    assert_eq!(source.fd_flags(2, None, false), Ok(1));
    assert!(source.contains_description(2, &file));

    let mut plan = ExecFiles::prepare(&source, false).unwrap();
    assert!(without_alloc(|| plan.finish(&source, false))
        .unwrap()
        .is_none());
    assert_eq!(source.open_fds(), [0, 1]);
    assert!(Arc::ptr_eq(&plan.into_closed()[0], &file));
}

#[test]
fn shared_growth_retry_never_revives_closed_slots_or_mutates_the_sharer() {
    let source = Files::stdio();
    // Prepare before a peer closes one fd, flips CLOEXEC and opens a high fd.
    source.replace_at(1, 3, 2048, false).unwrap();
    let former = source.lookup(3).unwrap();
    let refs = Arc::strong_count(&former);
    let mut plan = ExecFiles::prepare(&source, true).unwrap();
    assert_eq!(
        Arc::strong_count(&former),
        refs,
        "planning copied descriptions"
    );
    drop(source.detach(3).unwrap());
    let reservation = source.reserve(2048, false).unwrap(); // Occupies slot 3, not an open fd.
    source.fd_flags(2, Some(true), false).unwrap();
    source.replace_at(1, 1023, 2048, false).unwrap();
    let live = source.lookup(1023).unwrap();
    let capacity = match without_alloc(|| plan.finish(&source, true)) {
        Err(capacity) => capacity,
        Ok(_) => panic!("unexpected fit"),
    };
    assert_eq!(without_alloc(|| plan.reserve(capacity)), Err(Errno::ENOMEM));
    assert_eq!(source.open_fds(), [0, 1, 2, 1023]);
    assert_eq!(source.fd_flags(2, None, false), Ok(1));
    let capacity = match plan.finish(&source, true) {
        Err(capacity) => capacity,
        Ok(_) => panic!("unexpected fit after ENOMEM"),
    };
    plan.reserve(capacity).unwrap();
    let private = without_alloc(|| plan.finish(&source, true))
        .unwrap()
        .unwrap();
    assert!(private.table().id() != source.id());
    assert!(private.table().contains_description(1023, &live));
    assert_eq!(private.table().open_fds(), [0, 1, 1023]);
    assert_eq!(source.open_fds(), [0, 1, 2, 1023]);
    assert_eq!(source.fd_flags(2, None, false), Ok(1));
    assert_eq!(plan.into_closed().len(), 1);
    // The old in-flight reservation is still installable in the old table.
    assert_eq!(reservation.install([live]), Ok([3]));
    assert!(!private.table().contains(3));
}

#[test]
fn shared_to_private_preserves_the_existing_owner_without_retiring_the_draft() {
    use syscall::lock::RETIRED;
    let source = Files::stdio();
    let original = files::FileBinding::new(source.clone());
    let sharer = original.clone();
    source.fd_flags(2, Some(true), false).unwrap();
    let mut plan = ExecFiles::prepare(&source, true).unwrap();
    drop(sharer);
    let retired_before = RETIRED.with(Cell::get);
    assert!(without_alloc(|| plan.finish(&source, false))
        .unwrap()
        .is_none());
    assert_eq!(original.table().open_fds(), [0, 1]);
    assert_eq!(plan.into_closed().len(), 1);
    assert_eq!(RETIRED.with(Cell::get), retired_before);
}

#[test]
fn flag_growth_alone_rechecks_the_close_budget() {
    let source = Files::stdio();
    assert!(matches!(
        without_alloc(|| ExecFiles::prepare(&source, true)),
        Err(Errno::ENOMEM)
    ));
    let mut plan = ExecFiles::prepare(&source, true).unwrap();
    source.fd_flags(1, Some(true), false).unwrap();
    let capacity = match without_alloc(|| plan.finish(&source, true)) {
        Err(capacity) => capacity,
        Ok(_) => panic!("new CLOEXEC needs capacity even at the same table size"),
    };
    assert_eq!(source.fd_flags(1, None, false), Ok(1));
    plan.reserve(capacity).unwrap();
    let private = without_alloc(|| plan.finish(&source, true))
        .unwrap()
        .unwrap();
    assert_eq!(source.open_fds(), [0, 1, 2]);
    assert_eq!(private.table().open_fds(), [0, 2]);
    assert_eq!(plan.into_closed().len(), 1);
}
