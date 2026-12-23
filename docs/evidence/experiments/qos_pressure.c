// QoS pressure workload for HeXiXi OS (WP2 experiment A/B harness).
//
// Threads (one process, static musl/glibc, pthreads):
//   Critical: SCHED_OTHER + latency_nice=-20 (custom flag 0x80). Every
//             ~20 ms (period_us) writes a small record to its own small file
//             and fsyncs it. Records write/fsync/total ns.
//   Normal:   SCHED_OTHER, latency_nice=0. Every ~50 ms writes its own small
//             record file and fsyncs it.
//   Background: N threads set SCHED_BATCH and continuously pwrite 64 KiB
//             chunks over their slice of one large background file.
//
// Separate inodes keep fsync's semantics honest: POSIX fsync flushes all dirty
// pages of its own inode, so mixing background data into the Critical inode
// would make every fsync flush the whole background backlog by definition.
// This workload exercises the global dirty budget, class-ordered writeback and
// block-layer class queue. Raw samples are printed after stop so serial output
// does not perturb latency.
//
// Build: riscv64-linux-gnu-gcc -static -O2 -pthread qos_pressure.c -o qos_pressure
// Usage: qos_pressure <ablation_mask> <warmup_ms> <duration_ms> <bg_threads> <region_mb> <period_us>

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_sched_setattr
#define SYS_sched_setattr 274
#endif
#ifndef SYS_gettid
#define SYS_gettid 178
#endif

#define SCHED_FLAG_LATENCY_NICE 0x80
#define MAX_SAMPLES 20000
#define MAX_BG_THREADS 8
#define SHARED_PATH "/qos_background.dat"
#define CRITICAL_PATH "/qos_critical.dat"
#define NORMAL_PATH "/qos_normal.dat"

struct sched_attr {
    uint32_t size;
    uint32_t sched_policy;
    uint64_t sched_flags;
    int32_t sched_nice;
    uint32_t sched_priority;
    uint64_t sched_runtime;
    uint64_t sched_deadline;
    uint64_t sched_period;
    uint32_t sched_util_min;
    uint32_t sched_util_max;
    int32_t sched_latency_nice;
};

struct sample {
    uint64_t write_ns;
    uint64_t fsync_ns;
    uint64_t total_ns;
    int32_t rc;
};

static volatile int g_start;
static volatile int g_measure;
static volatile int g_stop;
static volatile int g_ready;

static int g_mask;
static int g_warmup_ms;
static int g_duration_ms;
static int g_bg_threads;
static int g_region_mb;
static int g_period_us;

static uint64_t g_region_bytes;

static struct sample g_crit[MAX_SAMPLES];
static volatile int g_crit_n;
static struct sample g_normal[MAX_SAMPLES];
static volatile int g_normal_n;
static volatile int g_crit_errors;
static volatile int g_normal_errors;
static volatile int g_setup_errors;

static volatile uint64_t g_bg_bytes;
static volatile uint64_t g_bg_errors;
static uint64_t g_bg_gap[MAX_BG_THREADS];
static int g_latency_stats = 1;

static uint64_t now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static long set_attr(uint32_t policy, int32_t latency_nice, uint64_t flags)
{
    struct sched_attr attr;
    memset(&attr, 0, sizeof(attr));
    attr.size = 60;
    attr.sched_policy = policy;
    attr.sched_flags = flags;
    attr.sched_nice = 0;
    attr.sched_latency_nice = latency_nice;
    return syscall(SYS_sched_setattr, 0, &attr, 0);
}

static void show_self_sched(const char *role)
{
    char buf[512];
    int fd = open("/proc/self/sched", O_RDONLY);
    if (fd < 0) {
        printf("QOS_THREAD,%s,tid=%ld,sched-open-error=%d\n", role, syscall(SYS_gettid), errno);
        return;
    }
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n < 0) n = 0;
    buf[n] = 0;
    char *nl = strchr(buf, '\n');
    if (nl) *nl = 0;
    printf("QOS_THREAD,%s,tid=%ld,first=%s\n", role, syscall(SYS_gettid), buf);
}

static void dump_proc(const char *tag, const char *path)
{
    static char buf[32768];
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("QOS_PROC_ERROR,%s,%s,errno=%d\n", tag, path, errno);
        return;
    }
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n < 0) n = 0;
    buf[n] = 0;
    printf("QOS_PROC_BEGIN,%s,%s\n", tag, path);
    fwrite(buf, 1, (size_t)n, stdout);
    if (n == 0 || buf[n - 1] != '\n')
        putchar('\n');
    printf("QOS_PROC_END,%s,%s\n", tag, path);
}

static void set_ablation(int mask)
{
    char text[32];
    int len = snprintf(text, sizeof(text), "%d\n", mask);
    int fd = open("/proc/sys/kernel/qos_ablation", O_WRONLY);
    if (fd < 0) {
        printf("QOS_ERROR,qos_ablation_open,errno=%d\n", errno);
        g_setup_errors++;
        return;
    }
    ssize_t n = write(fd, text, (size_t)len);
    if (n != len) {
        printf("QOS_ERROR,qos_ablation_write,n=%ld,errno=%d\n", (long)n, errno);
        g_setup_errors++;
    }
    close(fd);
}

static void set_latency_stats(int enabled)
{
    char text[16];
    int len = snprintf(text, sizeof(text), "%d\n", enabled ? 1 : 0);
    int fd = open("/proc/sys/kernel/sched_latency_stats", O_WRONLY);
    if (fd < 0) {
        printf("QOS_ERROR,latency_stats_open,errno=%d\n", errno);
        g_setup_errors++;
        return;
    }
    ssize_t n = write(fd, text, (size_t)len);
    if (n != len) {
        printf("QOS_ERROR,latency_stats_write,n=%ld,errno=%d\n", (long)n, errno);
        g_setup_errors++;
    }
    close(fd);
}

static void sleep_ms(int ms)
{
    struct timespec req;
    req.tv_sec = ms / 1000;
    req.tv_nsec = (long)(ms % 1000) * 1000000L;
    while (nanosleep(&req, &req) != 0 && errno == EINTR) {
    }
}

static int prepare_file(const char *path, uint64_t size)
{
    int fd = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
    if (fd < 0) {
        printf("QOS_ERROR,open_%s,errno=%d\n", path, errno);
        return -1;
    }
    if (ftruncate(fd, (off_t)size) != 0) {
        printf("QOS_ERROR,ftruncate_%s,errno=%d\n", path, errno);
        return -1;
    }
    char page[4096];
    memset(page, 0x41, sizeof(page));
    if (pwrite(fd, page, sizeof(page), 0) != (ssize_t)sizeof(page)) {
        printf("QOS_ERROR,prefault_%s,errno=%d\n", path, errno);
        return -1;
    }
    if (fsync(fd) != 0) {
        printf("QOS_ERROR,prefault_fsync_%s,errno=%d\n", path, errno);
        return -1;
    }
    return fd;
}

static void *background_thread(void *arg)
{
    int tid = (int)(intptr_t)arg;
    char role[32];
    snprintf(role, sizeof(role), "background%d", tid);
    struct sched_param sp;
    memset(&sp, 0, sizeof(sp));
    int rc = sched_setscheduler(0, SCHED_BATCH, &sp);
    if (rc != 0) {
        printf("QOS_THREAD,%s,setscheduler_failed,errno=%d\n", role, errno);
        __sync_fetch_and_add(&g_setup_errors, 1);
    }
    show_self_sched(role);
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_start) sched_yield();

    int fd = open(SHARED_PATH, O_RDWR);
    if (fd < 0) {
        __sync_fetch_and_add(&g_bg_errors, 1);
        return NULL;
    }
    const size_t chunk = 65536;
    char *buf = NULL;
    if (posix_memalign((void **)&buf, 4096, chunk) != 0 || buf == NULL)
        return NULL;
    memset(buf, 0x5a + tid, chunk);
    uint64_t per = (g_region_bytes / (uint64_t)g_bg_threads) & ~(uint64_t)65535;
    if (per < chunk) per = chunk;
    uint64_t start = per * (uint64_t)tid;
    uint64_t end = start + per;
    if (end > g_region_bytes || tid == g_bg_threads - 1) end = g_region_bytes;
    uint64_t off = start;
    uint64_t last = now_ns();
    uint64_t max_gap = 0;
    while (!g_stop) {
        size_t want = chunk;
        if (off + want > end) want = (size_t)(end - off);
        if (want == 0) {
            off = start;
            continue;
        }
        ssize_t n = pwrite(fd, buf, want, (off_t)off);
        uint64_t done_at = now_ns();
        if (n != (ssize_t)want) {
            __sync_fetch_and_add(&g_bg_errors, 1);
            struct timespec tiny = {.tv_sec = 0, .tv_nsec = 1000000L};
            nanosleep(&tiny, NULL);
            continue;
        }
        uint64_t gap = done_at - last;
        if (gap > max_gap) max_gap = gap;
        last = done_at;
        __sync_fetch_and_add(&g_bg_bytes, (uint64_t)n);
        off += want;
        if (off >= end) off = start;
    }
    g_bg_gap[tid] = max_gap;
    close(fd);
    free(buf);
    return NULL;
}

static void write_and_fsync_loop(const char *role, int fd, uint64_t offset,
                                 int period_us, int is_critical)
{
    show_self_sched(role);
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_start) sched_yield();
    int seq = 0;
    uint64_t period_ns = (uint64_t)period_us * 1000ull;
    while (!g_stop) {
        uint64_t cycle = now_ns();
        char rec[256];
        memset(rec, is_critical ? 0x43 : 0x4e, sizeof(rec));
        int len = snprintf(rec, sizeof(rec), "%s seq=%d time=%llu\n", role, seq,
                           (unsigned long long)cycle);
        (void)len;
        uint64_t w0 = now_ns();
        ssize_t n = pwrite(fd, rec, sizeof(rec), (off_t)offset);
        uint64_t w1 = now_ns();
        errno = 0;
        int frc = fsync(fd);
        int err = frc == 0 ? 0 : (errno ? errno : -1);
        uint64_t w2 = now_ns();
        if (n != (ssize_t)sizeof(rec)) err = -100 - (int)(n < 0 ? errno : 0);
        int measured = g_measure;
        if (measured) {
            if (is_critical) {
                int idx = __sync_fetch_and_add(&g_crit_n, 1);
                if (idx < MAX_SAMPLES) {
                    g_crit[idx].write_ns = w1 - w0;
                    g_crit[idx].fsync_ns = w2 - w1;
                    g_crit[idx].total_ns = w2 - w0;
                    g_crit[idx].rc = err;
                }
                if (err) __sync_fetch_and_add(&g_crit_errors, 1);
            } else {
                int idx = __sync_fetch_and_add(&g_normal_n, 1);
                if (idx < MAX_SAMPLES) {
                    g_normal[idx].write_ns = w1 - w0;
                    g_normal[idx].fsync_ns = w2 - w1;
                    g_normal[idx].total_ns = w2 - w0;
                    g_normal[idx].rc = err;
                }
                if (err) __sync_fetch_and_add(&g_normal_errors, 1);
            }
        } else if (err) {
            if (is_critical) __sync_fetch_and_add(&g_crit_errors, 1);
            else __sync_fetch_and_add(&g_normal_errors, 1);
        }
        seq++;
        uint64_t elapsed = w2 - cycle;
        if (elapsed < period_ns) {
            struct timespec req;
            uint64_t rest = period_ns - elapsed;
            req.tv_sec = (time_t)(rest / 1000000000ull);
            req.tv_nsec = (long)(rest % 1000000000ull);
            while (nanosleep(&req, &req) != 0 && errno == EINTR) {
            }
        }
    }
}

static int g_crit_fd;
static int g_normal_fd;
static int g_bg_fd;

static void *critical_thread(void *arg)
{
    (void)arg;
    long rc = set_attr(SCHED_OTHER, -20, SCHED_FLAG_LATENCY_NICE);
    printf("QOS_SCHED,critical,set_attr_rc=%ld,errno=%d\n", rc, errno);
    if (rc != 0) __sync_fetch_and_add(&g_setup_errors, 1);
    write_and_fsync_loop("critical", g_crit_fd, 0, g_period_us, 1);
    return NULL;
}

static void *normal_thread(void *arg)
{
    (void)arg;
    long rc = set_attr(SCHED_OTHER, 0, 0);
    printf("QOS_SCHED,normal,set_attr_rc=%ld,errno=%d\n", rc, errno);
    if (rc != 0) __sync_fetch_and_add(&g_setup_errors, 1);
    write_and_fsync_loop("normal", g_normal_fd, 0, 50000, 0);
    return NULL;
}

int main(int argc, char **argv)
{
    if (argc >= 7) {
        g_mask = atoi(argv[1]);
        g_warmup_ms = atoi(argv[2]);
        g_duration_ms = atoi(argv[3]);
        g_bg_threads = atoi(argv[4]);
        g_region_mb = atoi(argv[5]);
        g_period_us = atoi(argv[6]);
        if (argc >= 8) g_latency_stats = atoi(argv[7]);
    } else {
        // oscomp_runner starts the guest binary without custom argv, so the
        // experiment parameters are also accepted from /qos_config.
        FILE *cfg = fopen("/qos_config", "r");
        if (cfg == NULL || fscanf(cfg, "%d %d %d %d %d %d %d", &g_mask, &g_warmup_ms, &g_duration_ms,
                   &g_bg_threads, &g_region_mb, &g_period_us, &g_latency_stats) < 6) {
            printf("usage: qos_pressure <mask> <warmup_ms> <duration_ms> <bg_threads> <region_mb> <period_us> (or /qos_config)\n");
            if (cfg) fclose(cfg);
            return 2;
        }
        fclose(cfg);
    }
    if (g_bg_threads < 1 || g_bg_threads > MAX_BG_THREADS) {
        printf("QOS_ERROR,bg_threads_out_of_range\n");
        return 2;
    }

    setvbuf(stdout, NULL, _IONBF, 0);
    dump_proc("before", "/proc/page_cache");
    dump_proc("before", "/proc/io_qos");
    dump_proc("before", "/proc/fs_latency");
    set_ablation(g_mask);
    set_latency_stats(g_latency_stats);
    dump_proc("after_mask", "/proc/io_qos");
    printf("QOS_OBS,latency_stats=%d\n", g_latency_stats);
    printf("QOS_CONFIG,mask=%d,warmup_ms=%d,duration_ms=%d,bg_threads=%d,region_mb=%d,period_us=%d\n",
           g_mask, g_warmup_ms, g_duration_ms, g_bg_threads, g_region_mb, g_period_us);

    g_region_bytes = (uint64_t)g_region_mb * 1024ull * 1024ull;
    // Keep the background inode pinned by main until the final explicit
    // fsync below, so a worker thread closing its fd cannot trigger inode
    // teardown while the kernel writeback worker is still flushing it.
    g_bg_fd = prepare_file(SHARED_PATH, g_region_bytes);
    if (g_bg_fd < 0) return 3;
    g_crit_fd = prepare_file(CRITICAL_PATH, 4096);
    if (g_crit_fd < 0) return 3;
    g_normal_fd = prepare_file(NORMAL_PATH, 4096);
    if (g_normal_fd < 0) return 3;

    pthread_t bg[MAX_BG_THREADS], crit, norm;
    for (int i = 0; i < g_bg_threads; i++)
        if (pthread_create(&bg[i], NULL, background_thread, (void *)(intptr_t)i) != 0) {
            printf("QOS_ERROR,pthread_create_bg,%d\n", i);
            return 4;
        }
    if (pthread_create(&crit, NULL, critical_thread, NULL) != 0 ||
        pthread_create(&norm, NULL, normal_thread, NULL) != 0) {
        printf("QOS_ERROR,pthread_create_fg\n");
        return 4;
    }
    int total_threads = g_bg_threads + 2;
    while (g_ready < total_threads) sleep_ms(1);
    // Give the scheduler a moment to apply attributes and settle.
    sleep_ms(50);
    uint64_t start_at = now_ns();
    g_start = 1;
    sleep_ms(g_warmup_ms);
    g_measure = 1;
    uint64_t measure_at = now_ns();
    sleep_ms(g_duration_ms);
    uint64_t measure_end = now_ns();
    g_stop = 1;

    for (int i = 0; i < g_bg_threads; i++) pthread_join(bg[i], NULL);
    pthread_join(crit, NULL);
    pthread_join(norm, NULL);

    int cn = g_crit_n > MAX_SAMPLES ? MAX_SAMPLES : g_crit_n;
    int nn = g_normal_n > MAX_SAMPLES ? MAX_SAMPLES : g_normal_n;
    for (int i = 0; i < cn; i++)
        printf("QOS_RAW,critical,%d,%llu,%llu,%llu,%d\n", i,
               (unsigned long long)g_crit[i].write_ns,
               (unsigned long long)g_crit[i].fsync_ns,
               (unsigned long long)g_crit[i].total_ns, g_crit[i].rc);
    for (int i = 0; i < nn; i++)
        printf("QOS_RAW,normal,%d,%llu,%llu,%llu,%d\n", i,
               (unsigned long long)g_normal[i].write_ns,
               (unsigned long long)g_normal[i].fsync_ns,
               (unsigned long long)g_normal[i].total_ns, g_normal[i].rc);
    uint64_t max_gap = 0;
    for (int i = 0; i < g_bg_threads; i++)
        if (g_bg_gap[i] > max_gap) max_gap = g_bg_gap[i];
    printf("QOS_SUMMARY,critical,samples=%d,errors=%d\n", cn, g_crit_errors);
    printf("QOS_SUMMARY,normal,samples=%d,errors=%d\n", nn, g_normal_errors);
    printf("QOS_SUMMARY,background,bytes=%llu,errors=%llu,max_gap_ns=%llu\n",
           (unsigned long long)g_bg_bytes, (unsigned long long)g_bg_errors,
           (unsigned long long)max_gap);
    printf("QOS_SUMMARY,setup_errors=%d,actual_ms=%llu,measure_start_offset_ms=%llu\n",
           g_setup_errors,
           (unsigned long long)(measure_end - start_at) / 1000000ull,
           (unsigned long long)(measure_at - start_at) / 1000000ull);
    dump_proc("after", "/proc/page_cache");
    dump_proc("after", "/proc/io_qos");
    dump_proc("after", "/proc/fs_latency");
    // Drop the background file without flushing its remaining dirty pages:
    // teardown of a still-dirty 24 MiB file through the throttled disk would
    // add tens of seconds after the measurement. Unlinking marks the inode
    // unlinked so its destructor truncates the page cache instead of syncing.
    if (unlink(SHARED_PATH) != 0)
        printf("QOS_ERROR,unlink_background,errno=%d\n", errno);
    close(g_bg_fd);
    close(g_crit_fd);
    close(g_normal_fd);
    printf("QOS_DONE\n");
    fflush(NULL);
    // Use exit_group directly: static glibc's exit path can leave a joined
    // pthread process waiting in this kernel when class writeback is ablated.
    _exit(g_setup_errors ? 1 : 0);
}
