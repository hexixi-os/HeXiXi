# Process stage 17 — dup3 rejection and fast paths

Both stage 16 kernels failed the new VFS test at the equal-fd dup3 call.
Reject equal source and destination or flags other than O_CLOEXEC before
lookup. Check EINVAL and unchanged source/target flags, followed by EBADF
for an invalid source and the existing shared-offset assertions.

The first paired run showed substantial open/close and dup3 overhead.
Avoid acquiring a process reference for non-TTY closes and avoid metadata
lookup when the locked record table is empty after detach. The latter
check serializes with POSIX grants; grants via the detached fd must
revalidate it, grants on other fds after the check are later operations.
The nonempty path still releases by Files owner and inode, outside Files.
Trap entry accounts and reads syscall registers with one task guard;
return reads the token from the same guarded mapping as the trap context.
No guard crosses dispatch, user memory access or a context switch.

Both SMP lockdep kernels passed all 50 QEMU groups from stage 15 and the
nine host cases. Affinity and smp_scale passed on both targets at 2/4/8
harts, and the RV64 pthread fixture passed on musl and glibc including
dynamic BusyBox. Final paired timings are tracked separately.
