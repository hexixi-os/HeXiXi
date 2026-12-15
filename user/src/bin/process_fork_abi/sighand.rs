//! Dispositions may be shared across groups; delivery state is not.
use super::{assert_one_thread, check_child, clone3, spawn, spawn_clone3, syscall};
use core::{ptr, sync::atomic::{AtomicU32, Ordering}};
use user_lib::{exec, exit, fork, get_monotonic_ms, getpid, yield_};

const VM: usize = 0x100;
const SIGHAND: usize = 0x800;
const THREAD: usize = 0x10000;
const CLEAR_SIGHAND: usize = 1 << 32;
const SIGCHLD: usize = 17;
const USR1: usize = 10;
const USR2: usize = 12;
const MASK1: u64 = 1 << (USR1 - 1);
const MASK2: u64 = 1 << (USR2 - 1);
const ONSTACK: usize = 0x0800_0000;
const RESETHAND: usize = 0x8000_0000;
const ELF: &str = "/process_fork_abi\0";
const ALT_SIZE: usize = 8192;
#[repr(align(16))]
struct AltMem([u8; ALT_SIZE]);
static mut ALT: AltMem = AltMem([0; ALT_SIZE]);
static STATE: AtomicU32 = AtomicU32::new(0);
static HANDLED: AtomicU32 = AtomicU32::new(0);
static SEEN: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Action {
    handler: usize,
    flags: usize,
    mask: u64,
}

extern "C" fn handler(signo: usize) {
    HANDLED.store(signo as u32, Ordering::Release);
}

fn caught(flags: usize) -> Action {
    Action { handler: handler as *const () as usize, flags, mask: MASK1 }
}

fn ignored(flags: usize, mask: u64) -> Action {
    Action { handler: 1, flags, mask }
}

fn action(signo: usize, new: Option<&Action>) -> Action {
    let mut old = Action::default();
    let ptr = new.map_or(0, |a| a as *const Action as usize);
    assert_eq!(syscall(134, [signo, ptr, &mut old as *mut Action as usize, 8]), 0);
    old
}

fn mask(new: Option<&u64>) -> u64 {
    let mut old = 0;
    let ptr = new.map_or(0, |m| m as *const u64 as usize);
    assert_eq!(syscall(135, [2, ptr, &mut old as *mut u64 as usize, 8]), 0);
    old
}

fn pending() -> u64 {
    let mut bits = 0;
    assert_eq!(syscall(136, [&mut bits as *mut u64 as usize, 8, 0, 0]), 0);
    bits
}

fn consume_usr1() -> isize {
    let timeout = [0i64; 2];
    syscall(137, [&MASK1 as *const u64 as usize, 0, timeout.as_ptr() as usize, 8])
}

fn altstack(new: Option<&[usize; 3]>) -> [usize; 3] {
    let mut old = [0usize; 3];
    assert_eq!(syscall(132, [new.map_or(0, |s| s.as_ptr() as usize), old.as_mut_ptr() as usize, 0, 0]), 0);
    old
}

fn wait_state(expected: u32) {
    let deadline = get_monotonic_ms() + 4000;
    while STATE.load(Ordering::Acquire) != expected {
        assert!(get_monotonic_ms() < deadline, "sighand handshake timed out");
        yield_();
    }
}

extern "C" fn invalid(_: usize) -> ! {
    exit(91);
}

fn bad_flags() {
    for (flags, signal) in [(SIGHAND, SIGCHLD), (THREAD | VM, 0), (VM | SIGHAND | CLEAR_SIGHAND, SIGCHLD)] {
        assert_eq!(spawn(flags | signal, 0, invalid, 0), -22);
        let mut args = [0; 11];
        args[0] = flags as u64;
        args[4] = signal as u64;
        assert_eq!(spawn_clone3(&mut args, 0, invalid, 0), -22);
    }
    println!("sighand-invalid-flags-ok");
}

fn cross_page_action() {
    #[repr(align(4096))]
    struct Pages([u8; 8192]);
    static mut PAGES: Pages = Pages([0; 8192]);
    // Only this isolated child writes the fixture, before creating peers.
    let action_ptr = unsafe { ptr::addr_of_mut!(PAGES.0).cast::<u8>().add(4088).cast::<Action>() };
    let value = caught(ONSTACK);
    unsafe { action_ptr.write(value) };
    assert_eq!(syscall(134, [USR1, action_ptr as usize, 0, 8]), 0);
    assert_eq!(action(USR1, Some(&Action::default())), value);
    println!("sighand-cross-page-ok");
}

fn inherit_private() {
    cross_page_action();
    let original = caught(ONSTACK);
    let ignore = ignored(ONSTACK, MASK2);
    action(USR1, Some(&original));
    action(USR2, Some(&ignore));
    for clear in [false, true] {
        let pid = if clear {
            let mut args = [0; 11];
            args[0] = CLEAR_SIGHAND as u64;
            args[4] = SIGCHLD as u64;
            clone3(&args)
        } else {
            fork()
        };
        if pid == 0 {
            assert_eq!(action(USR1, None), if clear { Action::default() } else { original });
            assert_eq!(action(USR2, None), if clear { ignored(0, 0) } else { ignore });
            action(USR1, Some(&ignored(0, 0)));
            exit(0);
        }
        check_child(pid);
        assert_eq!(action(USR1, None), original);
        assert_eq!(action(USR2, None), ignore);
    }
    println!("sighand-private-copy-clear-ok");
}

extern "C" fn sharing_peer(_: usize) -> ! {
    assert_eq!(mask(None), MASK1);
    assert_eq!(pending(), 0, "must not inherit either of the two pending queues");
    assert_eq!(altstack(None), [0, 2, 0]);
    assert_eq!(mask(Some(&(MASK1 | MASK2))), MASK1);
    assert_eq!(action(USR1, None), caught(0));
    let oneshot = caught(RESETHAND);
    assert_eq!(syscall(134, [USR2, &oneshot as *const Action as usize, 1, 8]), -14);
    assert_eq!(action(USR2, Some(&oneshot)), Action::default());
    STATE.store(1, Ordering::Release);
    wait_state(2);
    assert_eq!(pending(), MASK2);
    assert_eq!(mask(Some(&MASK1)), MASK1 | MASK2);
    assert_eq!(HANDLED.load(Ordering::Acquire), USR2 as u32);
    assert_eq!(action(USR2, None).handler, 0);
    exit(0);
}

fn cross_group(clone3_abi: bool) {
    action(USR1, Some(&caught(0)));
    mask(Some(&MASK1));
    let stack = [unsafe { ptr::addr_of_mut!(ALT.0) as usize }, 0, ALT_SIZE];
    altstack(Some(&stack));
    let pid = getpid() as usize;
    assert_eq!(syscall(129, [pid, USR1, 0, 0]), 0); // process pending
    assert_eq!(syscall(131, [pid, pid, USR1, 0]), 0); // thread pending
    let child = if clone3_abi {
        let mut args = [0; 11];
        args[0] = (VM | SIGHAND) as u64;
        args[4] = SIGCHLD as u64;
        spawn_clone3(&mut args, 0, sharing_peer, 0)
    } else {
        spawn(VM | SIGHAND | SIGCHLD, 0, sharing_peer, 0)
    };
    assert!(child > 0);
    wait_state(1);
    assert_eq!(action(USR2, None), caught(RESETHAND));
    assert_eq!(mask(None), MASK1);
    assert_eq!(altstack(None), stack);
    assert_eq!(syscall(129, [child as usize, USR2, 0, 0]), 0);
    assert_eq!(pending(), MASK1);
    STATE.store(2, Ordering::Release);
    check_child(child);
    assert_eq!(action(USR2, None).handler, 0, "one-shot reset is shared");
    assert_eq!(consume_usr1(), USR1 as isize);
    assert_eq!(consume_usr1(), USR1 as isize);
    assert_eq!(consume_usr1(), -11);
    println!("sighand-cross-group-{}-ok", if clone3_abi { "clone3" } else { "clone" });
}

extern "C" fn exec_worker(_: usize) -> ! {
    const BAD_ELF: &str = "/bad-exec-image\0";
    const MODE: &[u8] = b"sighand-exec\0";
    // Fault the test's input pages in from userspace first. This test is about
    // the exec transaction, not the kernel's try-lock demand-copy path when
    // an otherwise readable argument page is not resident in the shared Mm.
    for bytes in [BAD_ELF.as_bytes(), ELF.as_bytes(), MODE] {
        for byte in bytes {
            unsafe { ptr::read_volatile(byte); }
        }
    }
    let argv = [ELF.as_ptr(), MODE.as_ptr(), ptr::null()];
    assert_eq!(exec(BAD_ELF, &argv), -8);
    assert_eq!(action(USR1, None), caught(ONSTACK));
    action(USR2, Some(&ignored(ONSTACK, MASK2)));
    STATE.store(1, Ordering::Release);
    wait_state(2);
    panic!("shared Sighand exec returned {}", exec(ELF, &argv));
}

extern "C" fn exec_peer(_: usize) -> ! {
    assert!(spawn(VM | THREAD | SIGHAND, 1, exec_worker, 0) > 0);
    loop { yield_(); }
}

fn exec_detaches() {
    action(USR1, Some(&caught(ONSTACK)));
    let child = spawn(VM | SIGHAND | SIGCHLD, 0, exec_peer, 0);
    assert!(child > 0);
    wait_state(1);
    assert_eq!(action(USR2, None), ignored(ONSTACK, MASK2));
    STATE.store(2, Ordering::Release);
    check_child(child);
    assert_eq!(action(USR1, None), caught(ONSTACK));
    assert_eq!(action(USR2, None), ignored(ONSTACK, MASK2));
    println!("sighand-exec-detaches-ok");
}

pub(super) fn check_new_image() {
    assert_one_thread();
    assert_eq!(action(USR1, None), Action::default());
    assert_eq!(action(USR2, Some(&caught(0))), ignored(0, 0));
}

// Every completed replacement must return a unique predecessor, even when
// two groups are changing the same shared disposition on separate CPUs.
fn swaps(start: u32) {
    for value in start..start + 12 {
        let old = action(USR2, Some(&ignored(0, (value as u64) << 24)));
        let bit = 1 << (old.mask >> 24);
        assert_eq!(SEEN.fetch_or(bit, Ordering::AcqRel) & bit, 0);
        yield_();
    }
}

extern "C" fn swap_peer(_: usize) -> ! {
    STATE.store(1, Ordering::Release);
    wait_state(2);
    swaps(13);
    exit(0);
}

fn atomic_swaps() {
    action(USR2, Some(&ignored(0, 0)));
    let child = spawn(VM | SIGHAND | SIGCHLD, 0, swap_peer, 0);
    assert!(child > 0);
    wait_state(1);
    STATE.store(2, Ordering::Release);
    swaps(1);
    check_child(child);
    let final_bit = 1 << (action(USR2, None).mask >> 24);
    assert_eq!(SEEN.load(Ordering::Acquire) & final_bit, 0);
    assert_eq!(SEEN.load(Ordering::Acquire) | final_bit, (1 << 25) - 1);
    println!("sighand-atomic-swaps-ok");
}

pub(super) fn run() {
    bad_flags();
    for mode in 0..5 {
        let pid = fork();
        if pid == 0 {
            match mode {
                0 => cross_group(false),
                1 => cross_group(true),
                2 => inherit_private(),
                3 => exec_detaches(),
                _ => atomic_swaps(),
            }
            exit(0);
        }
        check_child(pid);
    }
}
