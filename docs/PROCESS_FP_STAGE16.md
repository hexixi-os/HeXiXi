# Process stage 16 — scalar floating-point context

RV64GC now saves f0..f31 and fcsr at user trap entry, before a fork,
migration or preemption can occur. Restore always loads all registers after
enabling FS. The initial/exec image starts zeroed. The trampoline uses
explicit STORE-FP / LOAD-FP encodings because the pinned LLVM assembler
diagnoses missing F/D features during release LTO. Confirmed fsd/fld in
the linked image. The Linux RV64D signal context includes all 32 values
and the low eight fcsr bits; the rest of the FP union is zeroed. LA64
already saves scalar FP state, including condition codes. Neither path
claims vector context support.

The fork ABI test keeps a register live across clone and 64 yields, uses
distinct parent and child patterns, checks zero after exec, and clobbers
the register in a signal handler before sigreturn. On the previous RV64
kernel the single-core parent observed the child's pattern. Both targets
passed the stage 15 matrix again (50 QEMU groups and 9 host cases), plus
5 hx-arch tests via cargo test --locked -p hx-arch --target x86_64-unknown-linux-gnu.
No inference from unrelated libc numeric parsing tests.
