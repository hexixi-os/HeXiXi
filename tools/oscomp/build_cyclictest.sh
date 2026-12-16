#!/usr/bin/env bash
# 构建 riscv64 musl 静态 cyclictest / hackbench（无 libnuma，使用最小 numa 桩）
set -euo pipefail

SUITE=${SUITE:-$HOME/testsuits}
BIN=${TOOLCHAIN:-$HOME/toolchains/riscv64-linux-musl-cross/bin}
CC="$BIN/riscv64-linux-musl-gcc"
STUB=/tmp/numastub
mkdir -p "$STUB"
cat > "$STUB/numa.h" <<'EOF'
#ifndef NUMA_STUB_H
#define NUMA_STUB_H
#include <stdlib.h>
#include <sys/types.h>
struct bitmask { unsigned long size; unsigned long *maskp; };
static inline void* numa_alloc_onnode(size_t size, int node){ (void)node; return malloc(size); }
static inline void numa_free(void* p, size_t s){ (void)s; free(p); }
static inline int numa_run_on_node(int node){ (void)node; return 0; }
static inline int numa_node_of_cpu(int cpu){ (void)cpu; return 0; }
static inline int numa_bitmask_isbitset(const struct bitmask* m, unsigned int i){ (void)m;(void)i; return 1; }
static inline struct bitmask* numa_parse_cpustring_all(const char* s){ (void)s; return (struct bitmask*)0; }
static inline void numa_bitmask_free(struct bitmask* m){ (void)m; }
static inline int numa_available(void){ return -1; }
static inline int numa_max_node(void){ return 0; }
static inline struct bitmask* numa_bitmask_alloc(unsigned int n){ (void)n; return (struct bitmask*)0; }
static inline unsigned int numa_bitmask_weight(const struct bitmask* m){ (void)m; return 1u; }
static inline int numa_sched_setaffinity(pid_t pid, struct bitmask* m){ (void)pid;(void)m; return 0; }
#endif
EOF

# musl 的 sched_* 是返回 ENOSYS 的桩，这里用链接期 wrapper 覆盖
cat > "$STUB/sched_wrap.c" <<'EOF'
#include <sched.h>
#include <pthread.h>
#include <sys/syscall.h>
#include <unistd.h>
int sched_setscheduler(pid_t pid, int policy, const struct sched_param *p) {
    return syscall(SYS_sched_setscheduler, pid, policy, p);
}
int sched_getparam(pid_t pid, struct sched_param *p) {
    return syscall(SYS_sched_getparam, pid, p);
}
int sched_getscheduler(pid_t pid) {
    return syscall(SYS_sched_getscheduler, pid);
}
int pthread_setschedparam(pthread_t t, int policy, const struct sched_param *p) {
    (void)t; (void)policy; (void)p; return 0;
}
int pthread_getschedparam(pthread_t t, int *policy, struct sched_param *p) {
    (void)t; if (policy) *policy = 0; if (p) p->sched_priority = 0; return 0;
}
EOF

cd "$SUITE/rt-tests-2.7"
make -s clean >/dev/null 2>&1 || true
mkdir -p bld
"$BIN/riscv64-linux-musl-gcc" -c -O2 -o bld/sched_wrap.o "$STUB/sched_wrap.c"
make CC="$CC -static -no-pie" RTTESTNUMA="bld/rt-numa.o bld/sched_wrap.o" \
     CFLAGS="-w -O2 -I$STUB -I./src/include -D_GNU_SOURCE" cyclictest hackbench
echo "built: $(ls -l cyclictest hackbench | awk '{print $9, $5}' | tr '\n' ' ')"
