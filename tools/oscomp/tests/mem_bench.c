#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/*
 * mem_bench.c - Pure anonymous memory microbenchmark for OS-competition kernels
 * (RISC-V64 / LoongArch64, musl or glibc static binary).
 *
 * Anonymous memory and fork workloads:
 *   1. anon_fault_unmap : mmap(ANON) + 4KB stride write fault + munmap
 *   2. vma_frag_mmap    : many small disjoint VMAs + checkerboard munmap
 *   3. mprotect_split   : alternating sub-range PROT_READ <-> PROT_RW toggles
 *   4. brk_grow_shrink  : sbrk(+N) + 4KB touch + sbrk(-N)
 *   5. cow_fault        : post-fork read-only scan + CoW write-fault (excludes fork cost)
 *   6. mt_anon_scale    : N-thread concurrent mmap + fault + munmap (no futex in loop)
 *   7. advise           : MADV_DONTNEED on the last of N disjoint VMAs and on resident ranges
 *   8. fork             : parent return time for contiguous, fragmented and sparse mappings
 *   9. zero             : private anonymous reads, sparse writes and full writes
 *  10. find             : first fit for two pages after N isolated mappings
 *  11. restore          : alternate VMA attributes, restore them and fork
 *
 * Build examples (static):
 *   riscv64-linux-musl-gcc -O2 -static -pthread -o mem_bench-rv64 mem_bench.c
 *   loongarch64-linux-musl-gcc -O2 -static -pthread -o mem_bench-la64 mem_bench.c
 *
 * Run examples:
 *   ./mem_bench
 *   ./mem_bench --threads 1 --size-mb 16 --rounds 5
 *   ./mem_bench --only cow
 */

static size_t g_page_size = 4096;
static size_t g_size_mb = 16;
static int g_rounds = 5;
static int g_threads = 4;

static uint64_t now_ns(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        fprintf(stderr, "mem_bench: clock_gettime failed (errno=%d)\n", errno);
        _Exit(1);
    }
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static _Noreturn void die(const char *op)
{
    fprintf(stderr, "mem_bench: %s failed (pid=%ld, errno=%d)\n",
            op, (long)getpid(), errno);
    _Exit(1);
}

static void write_all(int fd, const void *buf, size_t len)
{
    const unsigned char *p = (const unsigned char *)buf;
    while (len > 0) {
        ssize_t n = write(fd, p, len);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0)
            die("pipe write");
        p += (size_t)n;
        len -= (size_t)n;
    }
}

static void read_all(int fd, void *buf, size_t len)
{
    unsigned char *p = (unsigned char *)buf;
    while (len > 0) {
        ssize_t n = read(fd, p, len);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0)
            die("pipe read");
        p += (size_t)n;
        len -= (size_t)n;
    }
}

static void report_metric(const char *name, const char *metric,
                          double value, const char *unit)
{
    printf("  %-22s %-20s %10.2f %s\n", name, metric, value, unit);
    printf("MEMBENCH_CSV,%s,%s,%.2f,%s\n", name, metric, value, unit);
}

/* 1. Anonymous mmap + 4KB stride write page fault + munmap */
static void bench_anon_fault_unmap(void)
{
    size_t bytes = g_size_mb * 1024ULL * 1024ULL;
    size_t pages = bytes / g_page_size;
    uint64_t total_mmap_ns = 0;
    uint64_t total_fault_ns = 0;
    uint64_t total_unmap_ns = 0;
    uint64_t checksum = 0;

    for (int r = -1; r < g_rounds; ++r) {
        uint64_t t0 = now_ns();
        volatile unsigned char *p = (volatile unsigned char *)mmap(
            NULL, bytes, PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED)
            die("anon mmap");
        uint64_t t1 = now_ns();

        for (size_t i = 0; i < pages; ++i) {
            p[i * g_page_size] = (unsigned char)((i + (size_t)r) & 0xff);
        }
        uint64_t t2 = now_ns();

        checksum += p[(pages - 1) * g_page_size];

        if (munmap((void *)p, bytes) != 0)
            die("anon munmap");
        uint64_t t3 = now_ns();

        if (r >= 0) { /* r == -1 is warmup */
            total_mmap_ns += (t1 - t0);
            total_fault_ns += (t2 - t1);
            total_unmap_ns += (t3 - t2);
        }
    }

    (void)checksum;
    double total_pages = (double)pages * (double)g_rounds;
    double fault_ns_per_page = (double)total_fault_ns / total_pages;
    double unmap_ns_per_page = (double)total_unmap_ns / total_pages;
    double total_sec = (double)(total_mmap_ns + total_fault_ns + total_unmap_ns) / 1e9;
    double bw_mb_s = ((double)g_size_mb * (double)g_rounds) / total_sec;

    report_metric("anon_fault_unmap", "fault_latency", fault_ns_per_page, "ns/page");
    report_metric("anon_fault_unmap", "unmap_latency", unmap_ns_per_page, "ns/page");
    report_metric("anon_fault_unmap", "throughput", bw_mb_s, "MB/s");
}

/* 2. VMA fragmentation: many disjoint 4KB VMAs + checkerboard unmap */
static void bench_vma_frag_mmap(void)
{
    enum { VMA_COUNT = 512 };
    void *ptrs[VMA_COUNT];
    uint64_t total_map_ns = 0;
    uint64_t total_unmap_ns = 0;

    for (int r = -1; r < g_rounds; ++r) {
        uint64_t t0 = now_ns();
        for (int i = 0; i < VMA_COUNT; ++i) {
            /* Alternate PROT flags so kernels cannot coalesce adjacent VMAs. */
            int prot = (i & 1) ? (PROT_READ | PROT_WRITE)
                               : (PROT_READ | PROT_WRITE | PROT_EXEC);
            void *p = mmap(NULL, g_page_size, prot,
                           MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED) {
                /* Fallback if W^X rejects PROT_EXEC */
                p = mmap(NULL, g_page_size, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
                if (p == MAP_FAILED)
                    die("vma_frag mmap");
            }
            ((volatile unsigned char *)p)[0] = (unsigned char)(i & 0xff);
            ptrs[i] = p;
        }
        uint64_t t1 = now_ns();

        /* Unmap even indices first, then odd indices (non-LIFO tree churn). */
        for (int i = 0; i < VMA_COUNT; i += 2) {
            if (munmap(ptrs[i], g_page_size) != 0)
                die("vma_frag munmap even");
        }
        for (int i = 1; i < VMA_COUNT; i += 2) {
            if (munmap(ptrs[i], g_page_size) != 0)
                die("vma_frag munmap odd");
        }
        uint64_t t2 = now_ns();

        if (r >= 0) {
            total_map_ns += (t1 - t0);
            total_unmap_ns += (t2 - t1);
        }
    }

    double ops = (double)VMA_COUNT * (double)g_rounds;
    report_metric("vma_frag_mmap", "map_touch_latency", (double)total_map_ns / ops, "ns/vma");
    report_metric("vma_frag_mmap", "unmap_latency", (double)total_unmap_ns / ops, "ns/vma");
}

/* 3. mprotect VMA split / merge + PTE permission update + TLB flush */
static void bench_mprotect_split(void)
{
    enum { CHUNKS = 256, PAGES_PER_CHUNK = 4 };
    size_t chunk_bytes = (size_t)PAGES_PER_CHUNK * g_page_size;
    size_t total_bytes = (size_t)CHUNKS * chunk_bytes;
    size_t total_pages = total_bytes / g_page_size;

    unsigned char *base = (unsigned char *)mmap(
        NULL, total_bytes, PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED)
        die("mprotect mmap");

    /* Pre-fault every page so mprotect updates live PTEs. */
    for (size_t i = 0; i < total_pages; ++i)
        ((volatile unsigned char *)base)[i * g_page_size] = 0x5a;

    uint64_t total_ns = 0;
    uint64_t total_calls = 0;

    for (int r = -1; r < g_rounds; ++r) {
        uint64_t t0 = now_ns();
        /* Split into alternating RO / RW chunks */
        for (int i = 0; i < CHUNKS; i += 2) {
            if (mprotect(base + (size_t)i * chunk_bytes, chunk_bytes, PROT_READ) != 0)
                die("mprotect RO");
        }
        /* Restore back to RW (allows VMA merge if kernel supports it) */
        for (int i = 0; i < CHUNKS; i += 2) {
            if (mprotect(base + (size_t)i * chunk_bytes, chunk_bytes,
                         PROT_READ | PROT_WRITE) != 0)
                die("mprotect RW");
        }
        uint64_t t1 = now_ns();

        if (r >= 0) {
            total_ns += (t1 - t0);
            total_calls += CHUNKS; /* CHUNKS/2 RO + CHUNKS/2 RW */
        }
    }

    if (munmap(base, total_bytes) != 0)
        die("mprotect munmap");

    report_metric("mprotect_split", "call_latency",
                  (double)total_ns / (double)total_calls, "ns/call");
    report_metric("mprotect_split", "page_latency",
                  (double)total_ns / ((double)total_calls * (double)PAGES_PER_CHUNK),
                  "ns/page");
}

/* 4. brk grow + 4KB touch + shrink */
static void bench_brk_grow_shrink(void)
{
    size_t bytes = g_size_mb * 1024ULL * 1024ULL;
    if (bytes > 16ULL * 1024ULL * 1024ULL)
        bytes = 16ULL * 1024ULL * 1024ULL; /* stay well within small brk limits */
    size_t pages = bytes / g_page_size;

    uint64_t total_grow_ns = 0;
    uint64_t total_shrink_ns = 0;

    for (int r = -1; r < g_rounds; ++r) {
        uint64_t t0 = now_ns();
        void *old_brk = sbrk((intptr_t)bytes);
        if (old_brk == (void *)-1) {
            fprintf(stderr, "mem_bench: sbrk(+%zu) failed (errno=%d), skipping brk\n",
                    bytes, errno);
            return;
        }
        volatile unsigned char *p = (volatile unsigned char *)old_brk;
        for (size_t i = 0; i < pages; ++i)
            p[i * g_page_size] = (unsigned char)(i & 0xff);
        uint64_t t1 = now_ns();

        if (sbrk(-(intptr_t)bytes) == (void *)-1)
            die("sbrk shrink");
        uint64_t t2 = now_ns();

        if (r >= 0) {
            total_grow_ns += (t1 - t0);
            total_shrink_ns += (t2 - t1);
        }
    }

    double total_pages = (double)pages * (double)g_rounds;
    report_metric("brk_grow_shrink", "grow_fault_latency",
                  (double)total_grow_ns / total_pages, "ns/page");
    report_metric("brk_grow_shrink", "shrink_latency",
                  (double)total_shrink_ns / total_pages, "ns/page");
}

/* 5. Post-fork CoW read-only scan + CoW write-fault (excludes fork() cost) */
struct cow_result {
    uint64_t read_ns;
    uint64_t write_ns;
};

static void bench_cow_fault(void)
{
    size_t bytes = g_size_mb * 1024ULL * 1024ULL;
    size_t pages = bytes / g_page_size;

    volatile unsigned char *buf = (volatile unsigned char *)mmap(
        NULL, bytes, PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (buf == MAP_FAILED)
        die("cow mmap");

    for (size_t i = 0; i < pages; ++i)
        buf[i * g_page_size] = (unsigned char)((i * 7 + 3) & 0xff);

    uint64_t total_read_ns = 0;
    uint64_t total_write_ns = 0;

    for (int r = -1; r < g_rounds; ++r) {
        int fds[2];
        if (pipe(fds) != 0)
            die("cow pipe");

        pid_t pid = fork();
        if (pid < 0)
            die("cow fork");

        if (pid == 0) {
            close(fds[0]);
            struct cow_result res;
            uint64_t sum = 0;

            /* Phase A: read-only scan of CoW pages (should NOT fault on W-cleared CoW) */
            uint64_t t0 = now_ns();
            for (size_t i = 0; i < pages; ++i)
                sum += buf[i * g_page_size];
            uint64_t t1 = now_ns();

            /* Phase B: write every CoW page (triggers CoW copy) */
            for (size_t i = 0; i < pages; ++i)
                buf[i * g_page_size] = (unsigned char)((sum + i) & 0xff);
            uint64_t t2 = now_ns();

            res.read_ns = t1 - t0;
            res.write_ns = t2 - t1;
            write_all(fds[1], &res, sizeof(res));
            close(fds[1]);
            _Exit(0);
        }

        close(fds[1]);
        struct cow_result res;
        read_all(fds[0], &res, sizeof(res));
        close(fds[0]);

        int status = 0;
        if (waitpid(pid, &status, 0) < 0 || !WIFEXITED(status) || WEXITSTATUS(status) != 0)
            die("cow waitpid");

        /* Verify parent's CoW isolation */
        for (size_t i = 0; i < pages; i += 64) {
            if (buf[i * g_page_size] != (unsigned char)((i * 7 + 3) & 0xff)) {
                fprintf(stderr, "mem_bench: CoW isolation broken at page %zu!\n", i);
                _Exit(1);
            }
        }

        if (r >= 0) {
            total_read_ns += res.read_ns;
            total_write_ns += res.write_ns;
        }
    }

    if (munmap((void *)buf, bytes) != 0)
        die("cow munmap");

    double total_pages = (double)pages * (double)g_rounds;
    double write_sec = (double)total_write_ns / 1e9;
    double cow_bw = ((double)g_size_mb * (double)g_rounds) / write_sec;

    report_metric("cow_fault", "ro_scan_latency",
                  (double)total_read_ns / total_pages, "ns/page");
    report_metric("cow_fault", "cow_write_latency",
                  (double)total_write_ns / total_pages, "ns/page");
    report_metric("cow_fault", "cow_throughput", cow_bw, "MB/s");
}

/* 6. Multi-threaded concurrent anonymous mmap + fault + munmap */
struct mt_ctx {
    int nthreads;
    int rounds;
    size_t bytes_per_thread;
    _Atomic int ready;
    _Atomic int go;
    uint64_t *thread_ns;
};

struct mt_arg {
    struct mt_ctx *ctx;
    int tid;
};

static void *mt_worker(void *raw)
{
    struct mt_arg *arg = (struct mt_arg *)raw;
    struct mt_ctx *ctx = arg->ctx;
    size_t bytes = ctx->bytes_per_thread;
    size_t pages = bytes / g_page_size;

    atomic_fetch_add_explicit(&ctx->ready, 1, memory_order_acq_rel);
    while (atomic_load_explicit(&ctx->go, memory_order_acquire) == 0)
        sched_yield();

    uint64_t t0 = now_ns();
    for (int r = 0; r < ctx->rounds; ++r) {
        volatile unsigned char *p = (volatile unsigned char *)mmap(
            NULL, bytes, PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED)
            die("mt mmap");

        for (size_t i = 0; i < pages; ++i)
            p[i * g_page_size] = (unsigned char)((arg->tid + r + i) & 0xff);

        if (munmap((void *)p, bytes) != 0)
            die("mt munmap");
    }
    uint64_t t1 = now_ns();
    ctx->thread_ns[arg->tid] = t1 - t0;
    return NULL;
}

static void bench_mt_anon_scale(void)
{
    int n = g_threads;
    if (n < 1)
        n = 1;
    if (n > 64)
        n = 64;

    /* Keep total concurrent footprint bounded to g_size_mb (min 1MB/thread). */
    size_t per_thread_mb = g_size_mb / (size_t)n;
    if (per_thread_mb < 1)
        per_thread_mb = 1;
    size_t bytes_per_thread = per_thread_mb * 1024ULL * 1024ULL;
    size_t pages_per_thread = bytes_per_thread / g_page_size;

    pthread_t tids[64];
    struct mt_arg args[64];
    uint64_t thread_ns[64];
    struct mt_ctx ctx;
    ctx.nthreads = n;
    ctx.rounds = g_rounds;
    ctx.bytes_per_thread = bytes_per_thread;
    ctx.thread_ns = thread_ns;
    atomic_init(&ctx.ready, 0);
    atomic_init(&ctx.go, 0);

    for (int i = 0; i < n; ++i) {
        args[i].ctx = &ctx;
        args[i].tid = i;
        if (pthread_create(&tids[i], NULL, mt_worker, &args[i]) != 0)
            die("pthread_create");
    }

    while (atomic_load_explicit(&ctx.ready, memory_order_acquire) < n)
        sched_yield();

    uint64_t t_start = now_ns();
    atomic_store_explicit(&ctx.go, 1, memory_order_release);

    for (int i = 0; i < n; ++i) {
        if (pthread_join(tids[i], NULL) != 0)
            die("pthread_join");
    }
    uint64_t t_end = now_ns();

    uint64_t wall_ns = t_end - t_start;
    double total_mb = (double)per_thread_mb * (double)n * (double)g_rounds;
    double total_pages = (double)pages_per_thread * (double)n * (double)g_rounds;
    double agg_bw = total_mb / ((double)wall_ns / 1e9);
    double agg_ns_per_page = (double)wall_ns / total_pages;

    char label[32];
    snprintf(label, sizeof(label), "mt_anon_t%d", n);
    report_metric(label, "agg_throughput", agg_bw, "MB/s");
    report_metric(label, "eff_page_time", agg_ns_per_page, "ns/page");
}

/* 7. Keep the last page nonresident to isolate the VMA lookup. */
static void bench_advise(void)
{
    const size_t counts[] = {64, 512, 4096};
    enum { CALLS = 512 };

    for (size_t i = 0; i < sizeof(counts) / sizeof(counts[0]); ++i) {
        size_t pages = 2 * counts[i] - 1;
        size_t bytes = pages * g_page_size;
        unsigned char *base = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (base == MAP_FAILED)
            die("advise mmap");
        for (size_t j = 1; j < pages; j += 2) {
            if (munmap(base + j * g_page_size, g_page_size) != 0)
                die("advise munmap gap");
        }
        /* Every pair of mapped pages must still have a hole between them. */
        for (size_t j = 0; j < pages; ++j) {
            unsigned char resident;
            int rc = mincore(base + j * g_page_size, g_page_size, &resident);
            if ((j & 1) ? (rc != -1 || errno != ENOMEM) : (rc != 0))
                die("advise VMA layout");
        }

        unsigned char *last = base + bytes - g_page_size;
        uint64_t total_ns = 0;
        for (int r = -1; r < g_rounds; ++r) {
            uint64_t t0 = now_ns();
            for (int j = 0; j < CALLS; ++j) {
                if (madvise(last, g_page_size, MADV_DONTNEED) != 0)
                    die("advise madvise");
            }
            uint64_t elapsed = now_ns() - t0;
            if (r >= 0)
                total_ns += elapsed;
        }
        if (munmap(base, bytes) != 0)
            die("advise munmap");

        char label[32];
        snprintf(label, sizeof(label), "advise_%zu", counts[i]);
        report_metric(label, "call_latency", total_ns / ((double)g_rounds * CALLS), "ns/call");
    }
}

/* Align the resident range to a leaf table, leaving the padding untouched. */
static void bench_advise_range(void)
{
    const size_t counts[] = {512, 4096};
    const size_t leaf = 512 * g_page_size;
    unsigned char resident[4096];

    for (size_t i = 0; i < sizeof(counts) / sizeof(counts[0]); ++i) {
        size_t pages = counts[i];
        size_t bytes = pages * g_page_size;
        unsigned char *base = mmap(NULL, bytes + leaf, PROT_READ | PROT_WRITE,
                                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (base == MAP_FAILED)
            die("advise_range mmap");
        volatile unsigned char *p = (void *)(((uintptr_t)base + leaf - 1) & ~(leaf - 1));
        uint64_t total_ns = 0;
        for (int r = -1; r < g_rounds; ++r) {
            for (size_t j = 0; j < pages; ++j)
                p[j * g_page_size] = 1;
            uint64_t t0 = now_ns();
            int rc = madvise((void *)p, bytes, MADV_DONTNEED);
            uint64_t elapsed = now_ns() - t0;
            if (rc != 0)
                die("advise_range madvise");
            if (mincore((void *)p, bytes, resident) != 0)
                die("advise_range mincore");
            for (size_t j = 0; j < pages; ++j) {
                if ((resident[j] & 1) || p[j * g_page_size] != 0)
                    die("advise_range discard");
            }
            if (r >= 0)
                total_ns += elapsed;
        }
        if (munmap(base, bytes + leaf) != 0)
            die("advise_range munmap");
        char label[32];
        snprintf(label, sizeof(label), "advise_range_%zu", pages);
        report_metric(label, "discard_latency", total_ns / ((double)g_rounds * pages), "ns/page");
    }
}

/* 8. Fresh writable mappings each round so the parent needs write protection. */
static uint64_t fork_return_ns(void)
{
    /* Wall time includes scheduling until the parent runs again. */
    uint64_t t0 = now_ns();
    pid_t pid = fork();
    if (pid == 0)
        _Exit(0);
    uint64_t elapsed = now_ns() - t0;
    if (pid < 0)
        die("fork");
    int status;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0)
        die("fork waitpid");
    return elapsed;
}

static void bench_fork_return(const char *name, size_t pages, size_t chunk_pages, size_t stride)
{
    size_t gaps = (pages - 1) / chunk_pages;
    size_t bytes = (pages + gaps) * g_page_size;
    uint64_t total_ns = 0;

    for (int r = -1; r < g_rounds; ++r) {
        unsigned char *base = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (base == MAP_FAILED)
            die("fork mmap");
        for (size_t i = 1; i <= gaps; ++i) {
            size_t gap = i * (chunk_pages + 1) - 1;
            if (munmap(base + gap * g_page_size, g_page_size) != 0)
                die("fork munmap gap");
        }
        for (size_t i = 0; i < pages; i += stride)
            ((volatile unsigned char *)base)[(i + i / chunk_pages) * g_page_size] = 1;

        uint64_t elapsed = fork_return_ns();
        if (munmap(base, bytes) != 0)
            die("fork munmap");
        if (r >= 0)
            total_ns += elapsed;
    }
    report_metric(name, "fork_return_us", total_ns / (1000.0 * g_rounds), "us");
}

static long free_frames(void)
{
    char buf[1024];
    int fd = open("/proc/page_cache", O_RDONLY);
    if (fd < 0)
        die("open page_cache");
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    if (close(fd) != 0 || n <= 0)
        die("read page_cache");
    buf[n] = '\0';
    const char *field = strstr(buf, "free_frames=");
    long frames;
    if (!field || sscanf(field, "free_frames=%ld", &frames) != 1 || frames < 0)
        die("parse free_frames");
    return frames;
}

/* 9. Count global frame consumption outside both timed loops. */
static void bench_zero(const char *name, int read_first, size_t stride)
{
    const size_t bytes = g_size_mb * 1024ULL * 1024ULL;
    const size_t pages = bytes / g_page_size;
    const size_t writes = (pages + stride - 1) / stride;
    uint64_t read_ns = 0, write_ns = 0;
    long read_frames = 0, write_frames = 0, net_frames = 0;

    for (int r = -1; r < g_rounds; ++r) {
        long before = free_frames();
        volatile unsigned char *p = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED)
            die("zero mmap");
        long mapped = free_frames();
        long scanned = mapped;
        uint64_t elapsed = 0;
        if (read_first) {
            uint64_t start = now_ns();
            for (size_t i = 0; i < pages; ++i) {
                if (p[i * g_page_size] != 0)
                    die("zero initial read");
            }
            elapsed = now_ns() - start;
            scanned = free_frames();
        }
        uint64_t start = now_ns();
        for (size_t i = 0; i < pages; i += stride)
            p[i * g_page_size] = 0x5a;
        uint64_t written_ns = now_ns() - start;
        long written = free_frames();
        for (size_t i = 0; i < pages; ++i) {
            if (p[i * g_page_size] != (i % stride == 0 ? 0x5a : 0))
                die("zero write isolation");
        }
        if (munmap((void *)p, bytes) != 0)
            die("zero munmap");
        long after = free_frames();
        if (r >= 0) {
            printf("%s round=%d free_frames before=%ld mapped=%ld scanned=%ld written=%ld unmapped=%ld\n",
                   name, r, before, mapped, scanned, written, after);
            read_ns += elapsed;
            write_ns += written_ns;
            read_frames += mapped - scanned;
            write_frames += scanned - written;
            net_frames += before - after;
        }
    }
    double rounds = g_rounds;
    if (read_first) {
        report_metric(name, "read_latency", read_ns / (rounds * pages), "ns/page");
        report_metric(name, "read_frames", read_frames / rounds, "frames");
    }
    report_metric(name, "write_latency", write_ns / (rounds * writes), "ns/page");
    report_metric(name, "write_frames", write_frames / rounds, "frames");
    report_metric(name, "net_frames", net_frames / rounds, "frames");
}

/* 10. Fixed mappings leave HeXiXi's mmap_top just above the anchor. */
static void bench_mmap_find(void)
{
    const size_t counts[] = {0, 64, 512, 4096};
    const size_t page = g_page_size;
    const int flags = MAP_PRIVATE | MAP_ANONYMOUS;
    uintptr_t start = 0;
    for (size_t k = 0; k < sizeof(counts) / sizeof(counts[0]); ++k) {
        size_t count = counts[k];
        uint64_t total_ns = 0;
        for (int r = -1; r < g_rounds; ++r) {
            void *anchor = mmap(NULL, page, PROT_NONE, flags, -1, 0);
            if (anchor == MAP_FAILED || (start && (uintptr_t)anchor + page != start))
                die("mmap_find anchor drift");
            start = (uintptr_t)anchor + page;
            for (size_t i = 0; i < count; ++i) {
                void *addr = (void *)(start + 2 * i * page);
                if (mmap(addr, page, PROT_READ, flags | MAP_FIXED_NOREPLACE, -1, 0) != addr)
                    die("mmap_find fixed");
            }
            size_t skip = count ? 2 * count - 1 : 0;
            for (size_t i = 0; i <= skip + 1; ++i) {
                unsigned char resident;
                int rc = mincore((void *)(start + i * page), page, &resident);
                if (i < skip && i % 2 == 0 ? rc != 0 : (rc != -1 || errno != ENOMEM))
                    die("mmap_find layout");
            }

            uint64_t t0 = now_ns();
            void *p = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE, flags, -1, 0);
            uint64_t elapsed = now_ns() - t0;
            if ((uintptr_t)p != start + skip * page)
                die("mmap_find first fit");
            if (r >= 0)
                total_ns += elapsed;
            if (r == 0)
                printf("mmap_find count=%zu start=%p result=%p\n", count, (void *)start, p);
            /* Unmapping through the new top rewinds it to the anchor. */
            if (munmap(anchor, (skip + 3) * page) != 0)
                die("mmap_find munmap");
        }
        char label[32];
        snprintf(label, sizeof(label), "mmap_find_%zu", count);
        report_metric(label, "call_latency", total_ns / (double)g_rounds, "ns/call");
    }
}

static size_t count_maps(uintptr_t start, size_t bytes)
{
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps)
        die("open maps");
    char line[256];
    size_t count = 0;
    while (fgets(line, sizeof(line), maps)) {
        char *sep, *end;
        uintptr_t lo = strtoul(line, &sep, 16);
        if (sep == line || *sep != '-')
            die("maps start");
        uintptr_t hi = strtoul(sep + 1, &end, 16);
        if (*end != ' ' || lo >= hi)
            die("maps end");
        if (lo < start + bytes && start < hi)
            ++count;
    }
    if (ferror(maps) || fclose(maps) != 0)
        die("read maps");
    return count;
}

static void bench_restore(const char *kind, int set, int reset)
{
    const size_t page = g_page_size;
    for (size_t pages = 64; pages <= 4096; pages *= 8) {
        size_t bytes = pages * page;
        uint64_t toggle_ns = 0, fork_ns = 0;
        size_t initial = 0, split = 0, restored = 0;
        for (int r = -1; r < g_rounds; ++r) {
            unsigned char *p = mmap(NULL, bytes + 2 * page, PROT_READ | PROT_WRITE,
                                    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED || munmap(p, page) || munmap(p + page + bytes, page))
                die("restore guards");
            p += page;
            for (size_t i = 0; i < pages; ++i)
                p[i * page] = 1;
            initial = count_maps((uintptr_t)p, bytes);
            if (initial != 1)
                die("restore initial layout");
            for (int undo = 0; undo <= 1; ++undo) {
                uint64_t t0 = now_ns();
                for (size_t i = 1; i < pages; i += 2) {
                    void *addr = p + i * page;
                    int rc = set ? madvise(addr, page, undo ? reset : set)
                                 : (undo ? munlock(addr, page) : mlock(addr, page));
                    if (rc != 0)
                        die("restore toggle");
                }
                uint64_t elapsed = now_ns() - t0;
                if (r >= 0)
                    toggle_ns += elapsed;
                size_t count = count_maps((uintptr_t)p, bytes);
                if (!undo) {
                    split = count;
                    if (split != pages)
                        die("restore split layout");
                } else {
                    if (r >= 0 && count != restored)
                        die("restore unstable layout");
                    restored = count;
                }
            }
            unsigned char bits[4096];
            if (mincore(p, bytes, bits))
                die("restore mincore");
            for (size_t i = 0; i < pages; ++i)
                if (!(bits[i] & 1) || p[i * page] != 1)
                    die("restore data");
            uint64_t elapsed = fork_return_ns();
            if (r >= 0)
                fork_ns += elapsed;
            if (munmap(p, bytes))
                die("restore munmap");
        }
        char label[32];
        snprintf(label, sizeof(label), "restore_%s_%zu", kind, pages);
        report_metric(label, "initial", initial, "vmas");
        report_metric(label, "split", split, "vmas");
        report_metric(label, "restored", restored, "vmas");
        report_metric(label, "toggle_us", toggle_ns / (1000.0 * g_rounds), "us");
        report_metric(label, "fork_return_us", fork_ns / (1000.0 * g_rounds), "us");
    }
}

static void usage(const char *prog)
{
    printf("Usage: %s [--size-mb M] [--rounds R] [--threads N] [--only NAME]\n"
           "  NAME: all | anon | vma | mprotect | brk | cow | mt | advise | fork | zero | find | restore\n",
           prog);
}

int main(int argc, char **argv)
{
    const char *only = "all";
    long ps = sysconf(_SC_PAGESIZE);
    if (ps > 0)
        g_page_size = (size_t)ps;

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--size-mb") == 0 && i + 1 < argc) {
            g_size_mb = (size_t)strtoul(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--rounds") == 0 && i + 1 < argc) {
            g_rounds = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--threads") == 0 && i + 1 < argc) {
            g_threads = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--only") == 0 && i + 1 < argc) {
            only = argv[++i];
        } else if (strcmp(argv[i], "-h") == 0 || strcmp(argv[i], "--help") == 0) {
            usage(argv[0]);
            return 0;
        } else {
            usage(argv[0]);
            return 1;
        }
    }

    if (g_size_mb < 1) g_size_mb = 1;
    if (g_rounds < 1) g_rounds = 1;

    printf("==== mem_bench (page=%zuB, size=%zuMB, rounds=%d, threads=%d) ====\n",
           g_page_size, g_size_mb, g_rounds, g_threads);

    int all = (strcmp(only, "all") == 0);
    if (all || strcmp(only, "anon") == 0)     bench_anon_fault_unmap();
    if (all || strcmp(only, "vma") == 0)      bench_vma_frag_mmap();
    if (all || strcmp(only, "mprotect") == 0) bench_mprotect_split();
    if (all || strcmp(only, "brk") == 0)      bench_brk_grow_shrink();
    if (all || strcmp(only, "cow") == 0)      bench_cow_fault();
    if (all || strcmp(only, "mt") == 0)       bench_mt_anon_scale();
    if (all || strcmp(only, "advise") == 0) {
        bench_advise();
        bench_advise_range();
    }
    if (all || strcmp(only, "fork") == 0) {
        size_t pages = g_size_mb * 1024ULL * 1024ULL / g_page_size;
        bench_fork_return("fork_contiguous", pages, pages, 1);
        bench_fork_return("fork_fragmented", pages, 16, 1);
        bench_fork_return("fork_sparse", pages, pages, 64);
    }

    if (all || strcmp(only, "zero") == 0) {
        bench_zero("zero_sparse", 1, 64);
        bench_zero("zero_direct", 0, 1);
        bench_zero("zero_full", 1, 1);
    }

    if (all || strcmp(only, "find") == 0)     bench_mmap_find();
    if (all || strcmp(only, "restore") == 0) {
        bench_restore("dontfork", MADV_DONTFORK, MADV_DOFORK);
        bench_restore("wipe", MADV_WIPEONFORK, MADV_KEEPONFORK);
        bench_restore("lock", 0, 0);
    }
    printf("==== mem_bench done ====\n");
    return 0;
}
