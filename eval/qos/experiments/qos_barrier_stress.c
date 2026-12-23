// Concurrent same-inode fsync/truncate + global/dir sync barrier stress for
// HeXiXi OS.  One Critical thread uses the metadata-stable inline fast path
// while a Normal writer, a truncator, sync()/syncfs() barrier thread and a
// background dirty-page writer contend on the same filesystem.
//
// Build: riscv64-linux-gnu-gcc -static -O2 -pthread qos_barrier_stress.c -o qos_barrier_stress
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_sched_setattr
#define SYS_sched_setattr 274
#endif
#ifndef SYS_sync
#define SYS_sync 81
#endif
#ifndef SYS_syncfs
#define SYS_syncfs 267
#endif
#define SCHED_FLAG_LATENCY_NICE 0x80
#define SHARED "/stress_shared.bin"
#define BG "/stress_bg.bin"
#define BG_SIZE (72ull * 1024 * 1024)
#define DURATION_MS 8000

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

static volatile int g_ready;
static volatile int g_stop;
static volatile unsigned long long g_crit_ops;
static volatile unsigned long long g_norm_ops;
static volatile unsigned long long g_trunc_ops;
static volatile unsigned long long g_sync_ops;
static volatile unsigned long long g_syncfs_ops;
static volatile unsigned long long g_bg_ops;
static volatile unsigned long long g_errors;

static void sleep_ms(int ms) {
    struct timespec req = { ms / 1000, (long)(ms % 1000) * 1000000L };
    while (nanosleep(&req, &req) != 0 && errno == EINTR) {}
}

static long set_attr(uint32_t policy, int32_t latency_nice, uint64_t flags) {
    struct sched_attr attr;
    memset(&attr, 0, sizeof(attr));
    attr.size = 60;
    attr.sched_policy = policy;
    attr.sched_flags = flags;
    attr.sched_latency_nice = latency_nice;
    return syscall(SYS_sched_setattr, 0, &attr, 0);
}

static int write_all(int fd, const void *p, size_t len, off_t off) {
    const char *s = p;
    while (len > 0) {
        ssize_t n = pwrite(fd, s, len, off);
        if (n <= 0) return -1;
        s += n; off += n; len -= (size_t)n;
    }
    return 0;
}

static void *critical_thread(void *arg) {
    (void)arg;
    if (set_attr(0, -20, SCHED_FLAG_LATENCY_NICE) != 0)
        __sync_fetch_and_add(&g_errors, 1);
    int fd = open(SHARED, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_errors, 1); return NULL; }
    char buf[256];
    memset(buf, 0xC3, sizeof(buf));
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_stop) {
        if (write_all(fd, buf, sizeof(buf), 0) != 0 || fsync(fd) != 0)
            __sync_fetch_and_add(&g_errors, 1);
        __sync_fetch_and_add(&g_crit_ops, 1);
    }
    close(fd);
    return NULL;
}

static void *normal_thread(void *arg) {
    (void)arg;
    int fd = open(SHARED, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_errors, 1); return NULL; }
    char buf[256];
    memset(buf, 0x4E, sizeof(buf));
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_stop) {
        if (write_all(fd, buf, sizeof(buf), 256) != 0 || fsync(fd) != 0)
            __sync_fetch_and_add(&g_errors, 1);
        __sync_fetch_and_add(&g_norm_ops, 1);
    }
    close(fd);
    return NULL;
}

static void *truncate_thread(void *arg) {
    (void)arg;
    int fd = open(SHARED, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_errors, 1); return NULL; }
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_stop) {
        if (ftruncate(fd, 0) != 0 || ftruncate(fd, 4096) != 0 ||
            ftruncate(fd, 512) != 0 || ftruncate(fd, 4096) != 0 ||
            fsync(fd) != 0)
            __sync_fetch_and_add(&g_errors, 1);
        __sync_fetch_and_add(&g_trunc_ops, 1);
        sleep_ms(1);
    }
    close(fd);
    return NULL;
}

static void *barrier_thread(void *arg) {
    (void)arg;
    int fd = open(SHARED, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_errors, 1); return NULL; }
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_stop) {
        if (syscall(SYS_sync) != 0)
            __sync_fetch_and_add(&g_errors, 1);
        __sync_fetch_and_add(&g_sync_ops, 1);
        if (syscall(SYS_syncfs, fd) != 0)
            __sync_fetch_and_add(&g_errors, 1);
        __sync_fetch_and_add(&g_syncfs_ops, 1);
        sleep_ms(5);
    }
    close(fd);
    return NULL;
}

static void *background_thread(void *arg) {
    (void)arg;
    struct sched_param sp;
    memset(&sp, 0, sizeof(sp));
    if (sched_setscheduler(0, SCHED_BATCH, &sp) != 0)
        __sync_fetch_and_add(&g_errors, 1);
    int fd = open(BG, O_RDWR);
    if (fd < 0) { __sync_fetch_and_add(&g_errors, 1); return NULL; }
    static char buf[65536];
    memset(buf, 0x5A, sizeof(buf));
    uint64_t off = 0;
    __sync_fetch_and_add(&g_ready, 1);
    while (!g_stop) {
        if (pwrite(fd, buf, sizeof(buf), (off_t)off) != (ssize_t)sizeof(buf))
            __sync_fetch_and_add(&g_errors, 1);
        off += sizeof(buf);
        if (off + sizeof(buf) > BG_SIZE) off = 0;
        __sync_fetch_and_add(&g_bg_ops, 1);
    }
    close(fd);
    return NULL;
}

int main(void) {
    unlink(SHARED);
    unlink(BG);
    int fd = open(SHARED, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || ftruncate(fd, 4096) != 0) return 2;
    close(fd);
    fd = open(BG, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || ftruncate(fd, (off_t)BG_SIZE) != 0) return 3;
    close(fd);

    pthread_t crit, norm, trunc, barrier, bg;
    pthread_create(&crit, NULL, critical_thread, NULL);
    pthread_create(&norm, NULL, normal_thread, NULL);
    pthread_create(&trunc, NULL, truncate_thread, NULL);
    pthread_create(&barrier, NULL, barrier_thread, NULL);
    pthread_create(&bg, NULL, background_thread, NULL);
    while (g_ready < 5) sleep_ms(1);
    sleep_ms(DURATION_MS);
    g_stop = 1;
    pthread_join(crit, NULL);
    pthread_join(norm, NULL);
    pthread_join(trunc, NULL);
    pthread_join(barrier, NULL);
    pthread_join(bg, NULL);

    // After stopping the racers, verify that a final ordinary overwrite and
    // fsync still read back byte-for-byte from the same inode.
    int vfd = open(SHARED, O_RDWR);
    if (vfd < 0 || ftruncate(vfd, 4096) != 0) return 4;
    unsigned char want[4096], got[4096];
    for (int i = 0; i < 4096; i++) want[i] = (unsigned char)((i * 29 + 7) & 0xff);
    int verify = 1;
    if (write_all(vfd, want, sizeof(want), 0) != 0 || fsync(vfd) != 0) verify = 0;
    memset(got, 0, sizeof(got));
    if (pread(vfd, got, sizeof(got), 0) != (ssize_t)sizeof(got) ||
        memcmp(want, got, sizeof(got)) != 0) verify = 0;
    close(vfd);

    printf("STRESS_RESULT,crit_ops=%llu,norm_ops=%llu,trunc_ops=%llu,sync_ops=%llu,syncfs_ops=%llu,bg_ops=%llu,errors=%llu,verify=%d\n",
           g_crit_ops, g_norm_ops, g_trunc_ops, g_sync_ops, g_syncfs_ops,
           g_bg_ops, g_errors, verify);
    if (g_errors == 0 && verify && g_crit_ops > 0 && g_trunc_ops > 0 &&
        g_sync_ops > 0 && g_syncfs_ops > 0) {
        printf("STRESS_OK\n");
        return 0;
    }
    printf("STRESS_FAIL\n");
    return 1;
}
