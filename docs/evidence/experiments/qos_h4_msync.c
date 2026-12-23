// H4: same-inode fsync foreground-priority experiment using mapped tail page + msync.
// All writers share one inode. Background writers (SCHED_BATCH) pwrite over
// [0, region_bytes); Critical maps only the dedicated tail page with MAP_SHARED
// and calls msync(addr, 4096, MS_SYNC), which syncs that range only while
// contending for the same inode writeback reservation against background
// writeback batches. Ablation bit3 (mask 8) disables only the per-page
// foreground priority; bit2 (mask 4) disables the dirty layer entirely.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_sched_setattr
#define SYS_sched_setattr 274
#endif
#define SCHED_FLAG_LATENCY_NICE 0x80
#define MAX_SAMPLES 20000
#define MAX_BG_THREADS 8
#define SHARED_PATH "/h4_shared.dat"
#define MSYNC_LEN 4096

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

struct sample { uint64_t write_ns, fsync_ns, total_ns; int32_t rc; };
static volatile int g_start, g_measure, g_stop, g_ready;
static int g_mask, g_warmup_ms, g_duration_ms, g_bg_threads, g_region_mb, g_period_us, g_latency_stats = 1;
static uint64_t g_region_bytes;
static struct sample g_crit[MAX_SAMPLES];
static volatile int g_crit_n, g_crit_errors, g_setup_errors;
static volatile uint64_t g_bg_bytes, g_bg_errors;
static uint64_t g_bg_gap[MAX_BG_THREADS];
static int g_fd;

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
    attr.sched_latency_nice = latency_nice;
    return syscall(SYS_sched_setattr, 0, &attr, 0);
}

static void sleep_ms(int ms)
{
    struct timespec req = { .tv_sec = ms / 1000, .tv_nsec = (long)(ms % 1000) * 1000000L };
    while (nanosleep(&req, &req) != 0 && errno == EINTR) {}
}

static int write_proc(const char *path, int value)
{
    char text[32];
    int len = snprintf(text, sizeof(text), "%d\n", value);
    int fd = open(path, O_WRONLY);
    if (fd < 0) return -1;
    ssize_t n = write(fd, text, (size_t)len);
    close(fd);
    return n == len ? 0 : -1;
}

static void dump_proc(const char *tag, const char *path)
{
    static char buf[32768];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return;
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n < 0) n = 0;
    buf[n] = 0;
    printf("QOS_PROC_BEGIN,%s,%s\n", tag, path);
    fwrite(buf, 1, (size_t)n, stdout);
    if (n == 0 || buf[n - 1] != '\n') putchar('\n');
    printf("QOS_PROC_END,%s,%s\n", tag, path);
}

static void *background_thread(void *arg)
{
    int tid = (int)(intptr_t)arg;
    struct sched_param sp;
    memset(&sp, 0, sizeof(sp));
    if (sched_setscheduler(0, SCHED_BATCH, &sp) != 0) __sync_fetch_and_add(&g_setup_errors, 1);
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_start) sleep_ms(1);
    int fd = open(SHARED_PATH, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_bg_errors, 1); return NULL; }
    const size_t chunk = 65536;
    char *buf = NULL;
    if (posix_memalign((void **)&buf, 4096, chunk) != 0 || !buf) return NULL;
    memset(buf, 0x53 + tid, chunk);
    uint64_t per = (g_region_bytes / (uint64_t)g_bg_threads) & ~(uint64_t)65535;
    if (per < chunk) per = chunk;
    uint64_t start = per * (uint64_t)tid, end = start + per;
    if (end > g_region_bytes || tid == g_bg_threads - 1) end = g_region_bytes;
    uint64_t off = start, last = now_ns(), max_gap = 0;
    while (!g_stop) {
        size_t want = chunk;
        if (off + want > end) want = (size_t)(end - off);
        if (want == 0) { off = start; continue; }
        ssize_t n = pwrite(fd, buf, want, (off_t)off);
        uint64_t done_at = now_ns();
        if (n != (ssize_t)want) {
            __sync_fetch_and_add(&g_bg_errors, 1);
            struct timespec tiny = { .tv_sec = 0, .tv_nsec = 1000000L };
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

static volatile unsigned char *g_map;
static void *critical_thread(void *arg)
{
    (void)arg;
    long rc = set_attr(SCHED_OTHER, -20, SCHED_FLAG_LATENCY_NICE);
    if (rc != 0) { printf("QOS_SCHED,critical,set_attr_rc=%ld,errno=%d\n", rc, errno); __sync_fetch_and_add(&g_setup_errors, 1); }
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_start) sleep_ms(1);
    int seq = 0;
    uint64_t period_ns = (uint64_t)g_period_us * 1000ull;
    while (!g_stop) {
        uint64_t cycle = now_ns();
        char rec[256];
        memset(rec, 0x48, sizeof(rec));
        int len = snprintf(rec, sizeof(rec), "critical h4 seq=%d time=%llu", seq, (unsigned long long)cycle);
        (void)len;
        uint64_t w0 = now_ns();
        memcpy((void *)(g_map + 0), rec, sizeof(rec));
        __sync_synchronize();
        uint64_t w1 = now_ns();
        int mrc = msync((void *)g_map, MSYNC_LEN, MS_SYNC);
        int err = mrc == 0 ? 0 : (errno ? errno : -1);
        uint64_t w2 = now_ns();
        if (g_measure) {
            int idx = __sync_fetch_and_add(&g_crit_n, 1);
            if (idx < MAX_SAMPLES) {
                g_crit[idx].write_ns = w1 - w0;
                g_crit[idx].fsync_ns = w2 - w1;
                g_crit[idx].total_ns = w2 - w0;
                g_crit[idx].rc = err;
            }
            if (err) __sync_fetch_and_add(&g_crit_errors, 1);
        } else if (err) {
            __sync_fetch_and_add(&g_crit_errors, 1);
        }
        seq++;
        uint64_t elapsed = w2 - cycle;
        if (elapsed < period_ns) {
            struct timespec req;
            uint64_t rest = period_ns - elapsed;
            req.tv_sec = (time_t)(rest / 1000000000ull);
            req.tv_nsec = (long)(rest % 1000000000ull);
            while (nanosleep(&req, &req) != 0 && errno == EINTR) {}
        }
    }
    return NULL;
}

int main(void)
{
    FILE *cfg = fopen("/qos_config", "r");
    if (!cfg || fscanf(cfg, "%d %d %d %d %d %d %d", &g_mask, &g_warmup_ms, &g_duration_ms,
                       &g_bg_threads, &g_region_mb, &g_period_us, &g_latency_stats) < 6) {
        printf("QOS_ERROR,config\n");
        return 2;
    }
    fclose(cfg);
    if (g_bg_threads < 1 || g_bg_threads > MAX_BG_THREADS) return 2;
    setvbuf(stdout, NULL, _IONBF, 0);
    dump_proc("before", "/proc/page_cache");
    dump_proc("before", "/proc/io_qos");
    if (write_proc("/proc/sys/kernel/qos_ablation", g_mask) != 0) { printf("QOS_ERROR,ablation_write\n"); return 2; }
    if (write_proc("/proc/sys/kernel/sched_latency_stats", g_latency_stats) != 0) { printf("QOS_ERROR,stats_write\n"); return 2; }
    printf("QOS_CONFIG,mask=%d,warmup_ms=%d,duration_ms=%d,bg_threads=%d,region_mb=%d,period_us=%d\n",
           g_mask, g_warmup_ms, g_duration_ms, g_bg_threads, g_region_mb, g_period_us);
    printf("H4_STAGE,config_done\n");
    g_region_bytes = (uint64_t)g_region_mb * 1024ull * 1024ull;
    uint64_t total = g_region_bytes + MSYNC_LEN;
    g_fd = open(SHARED_PATH, O_CREAT | O_RDWR | O_TRUNC, 0644);
    if (g_fd < 0 || ftruncate(g_fd, (off_t)total) != 0) { printf("QOS_ERROR,create errno=%d\n", errno); return 3; }
    printf("H4_STAGE,file_created\n");
    char page[MSYNC_LEN];
    memset(page, 0x41, sizeof(page));
    if (pwrite(g_fd, page, sizeof(page), (off_t)g_region_bytes) != (ssize_t)sizeof(page) || fsync(g_fd) != 0) {
        printf("QOS_ERROR,prefault errno=%d\n", errno);
        return 3;
    }
    printf("H4_STAGE,prefault_synced\n");
    void *map = mmap(NULL, MSYNC_LEN, PROT_READ | PROT_WRITE, MAP_SHARED, g_fd, (off_t)g_region_bytes);
    if (map == MAP_FAILED) { printf("QOS_ERROR,mmap errno=%d\n", errno); return 3; }
    g_map = (volatile unsigned char *)map;
    printf("H4_STAGE,mapped\n");
    pthread_t bg[MAX_BG_THREADS], crit;
    for (int i = 0; i < g_bg_threads; i++)
        if (pthread_create(&bg[i], NULL, background_thread, (void *)(intptr_t)i) != 0) return 4;
    if (pthread_create(&crit, NULL, critical_thread, NULL) != 0) return 4;
    printf("H4_STAGE,threads_created\n");
    int total_threads = g_bg_threads + 1;
    while (g_ready < total_threads) sleep_ms(1);
    printf("H4_STAGE,threads_ready\n");
    sleep_ms(50);
    uint64_t start_at = now_ns();
    g_start = 1;
    printf("H4_STAGE,start\n");
    sleep_ms(g_warmup_ms);
    printf("H4_STAGE,warmup_done\n");
    g_measure = 1;
    sleep_ms(g_duration_ms);
    printf("H4_STAGE,duration_done\n");
    g_stop = 1;
    for (int i = 0; i < g_bg_threads; i++) pthread_join(bg[i], NULL);
    printf("H4_STAGE,bg_joined\n");
    pthread_join(crit, NULL);
    printf("H4_STAGE,crit_joined\n");
    int cn = g_crit_n > MAX_SAMPLES ? MAX_SAMPLES : g_crit_n;
    for (int i = 0; i < cn; i++)
        printf("QOS_RAW,critical,%d,%llu,%llu,%llu,%d\n", i,
               (unsigned long long)g_crit[i].write_ns, (unsigned long long)g_crit[i].fsync_ns,
               (unsigned long long)g_crit[i].total_ns, g_crit[i].rc);
    printf("QOS_SUMMARY,critical,samples=%d,errors=%d\n", cn, g_crit_errors);
    printf("QOS_SUMMARY,normal,samples=0,errors=0\n");
    uint64_t max_gap = 0;
    for (int i = 0; i < g_bg_threads; i++) if (g_bg_gap[i] > max_gap) max_gap = g_bg_gap[i];
    printf("QOS_SUMMARY,background,bytes=%llu,errors=%llu,max_gap_ns=%llu\n",
           (unsigned long long)g_bg_bytes, (unsigned long long)g_bg_errors, (unsigned long long)max_gap);
    printf("QOS_SUMMARY,setup_errors=%d,actual_ms=%llu,measure_start_offset_ms=0\n", g_setup_errors,
           (unsigned long long)(now_ns() - start_at) / 1000000ull);
    dump_proc("after", "/proc/page_cache");
    dump_proc("after", "/proc/io_qos");
    dump_proc("after", "/proc/fs_latency");
    if (unlink(SHARED_PATH) != 0) printf("QOS_ERROR,unlink errno=%d\n", errno);
    munmap(map, MSYNC_LEN);
    close(g_fd);
    printf("QOS_DONE\n");
    fflush(NULL);
    _exit(g_setup_errors || g_crit_errors ? 1 : 0);
}
