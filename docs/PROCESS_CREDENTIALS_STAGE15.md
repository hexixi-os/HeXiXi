# Process stage 15 — caller credentials and ABI boundaries

Each task holds an immutable credential snapshot (IDs, groups, capability
sets, bounding set, keepcaps and no_new_privs). Only the running task
publishes a replacement, after validation and preparation without locks.
Publication takes group -> task and also updates the leader view when
appropriate. The group retains the leader snapshot after leader exit for
process-level queries and wait UID. Thread status, permission checks and
fork use the actual task. This is raw syscall behavior; a libc may coordinate
set-ID operations across pthreads. No namespace or setuid-ELF support added.

Exec prepares the caller's new snapshot before sibling retirement, uses the
same IDs for auxv, and switches both views with the TGID handoff. The fork
ABI test changes real UID and GID only in the nonleader, compares both proc
status views, forks and changes credentials in the child, then checks the
new leader after execve and execveat. With the old leader gone, /proc/self/fd
must not redirect to the survivor's fd 61; /proc/thread-self/fd/61 works.

The expanded LA64 test also surfaced an EFAULT from rt_sigaction when its
24-byte input crossed a page. The new aligned two-page fixture places the
first word at offset 4088. Both pre-fix kernels returned -14. Use read_abi
for the complete record before disposition replacement.

SMP=1 LOCKDEP=1: 50 QEMU groups passed (RV64 and LA64 process, reaper and
VFS on 1/2/4/8 harts; three extra process runs at 1/2/8; both pipe tests;
both ELF entry tests at 1/2; RV64 basic ABI and fork CoW). Both host suites
passed (9 cases). See test_process_fork.sh for the new required markers.
