#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#if defined(__riscv) && __riscv_xlen == 64
#define ARCH "riscv64"
#elif defined(__loongarch64) || defined(__loongarch_lp64)
#define ARCH "loongarch64"
#else
#error unsupported target
#endif

enum { PAGE = 4096, WORDS = PAGE / 4, PAGES = 128, LEN = PAGES * PAGE, CACHE = 256 };

static void check(int ok, const char *what)
{
    if (!ok) {
        fprintf(stderr, "populate failed: %s errno=%d\n", what, errno);
        _Exit(1);
    }
}

static unsigned long now_ns(void)
{
    struct timespec ts;
    check(clock_gettime(CLOCK_MONOTONIC, &ts) == 0, "clock");
    return ts.tv_sec * 1000000000UL + ts.tv_nsec;
}

struct stats {
    long free, pinned, hits, misses, evictions, sectors;
};

static long number(const char *buf, const char *key)
{
    const char *p = strstr(buf, key);
    check(p != NULL, key);
    p += strlen(key);
    char *end;
    long n = strtol(p, &end, 10);
    check(end > p && *end == '\n' && n >= 0, key);
    return n;
}

static struct stats snapshot(void)
{
    char buf[1024];
    int fd = open("/proc/page_cache", O_RDONLY);
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    check(n > 0 && close(fd) == 0, "page_cache");
    buf[n] = 0;
    check(strstr(buf, "policy=lru\n") && number(buf, "capacity=") == CACHE, "fixed LRU");
    return (struct stats){
        number(buf, "free_frames="), number(buf, "pinned_pages="),
        number(buf, "hits="), number(buf, "misses="),
        number(buf, "evictions="), number(buf, "ext4_sectors_read=")
    };
}

static int resident(void *addr)
{
    unsigned char vec[PAGES];
    check(mincore(addr, LEN, vec) == 0, "mincore");
    int count = 0;
    for (int i = 0; i < PAGES; i++)
        count += vec[i] & 1;
    return count;
}

static void verify(const uint32_t *data, int page, int written)
{
    for (int i = 0; i < WORDS; i++) {
        uint32_t expected = 0x10000 + page;
        if (written && i == 0)
            expected = ~expected;
        check(data[i] == expected, "page content");
    }
}

static void scan(int fd, int first, int count, int passes)
{
    static _Alignas(PAGE) uint32_t buf[WORDS];
    for (int i = 0; i < count; i++) {
        int p = first + i * 17 % count;
        for (int j = 0; j < passes; j++) {
            check(pread(fd, buf, PAGE, p * PAGE) == PAGE, "pread");
            verify(buf, p, 0);
        }
    }
}

int main(void)
{
    char access[16], mode[16], phase[16];
    FILE *f = fopen("scenario", "r");
    check(f && fscanf(f, "%15s %15s %15s", access, mode, phase) == 3, "scenario");
    fclose(f);
    int write = !strcmp(access, "write");
    int test = !strcmp(phase, "check");
    int map = !strcmp(mode, "map");
    int advice = !strcmp(mode, "read") ? 22 : !strcmp(mode, "write") ? 23 : 0;
    check((write || !strcmp(access, "read")) && (test || !strcmp(phase, "time")) &&
          (map || advice || !strcmp(mode, "lazy")), "parameters");
    printf("populate arch=%s access=%s mode=%s phase=%s pages=%d\n", ARCH, access, mode, phase, PAGES);
    int fd = open("bulk.bin", O_RDONLY);
    check(fd >= 0, "bulk.bin");
    // Fault in libc wrappers before measuring global frame and I/O deltas.
    void *warm = mmap(NULL, LEN, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(warm != MAP_FAILED && !resident(warm) && madvise(warm, LEN, MADV_NORMAL) == 0 &&
          munmap(warm, LEN) == 0, "warmup");
    now_ns();
    snapshot();
    scan(fd, PAGES, CACHE, 1);
    scan(fd, PAGES, 16, 2);
    struct stats base = snapshot(), mapped = base, ready = base;
    int flags = MAP_PRIVATE | (map ? MAP_POPULATE : 0);
    int initial = 0, prepared = 0, rc = 0;
    unsigned long start = test ? 0 : now_ns();
    uint32_t *addr = mmap(NULL, LEN, PROT_READ | PROT_WRITE, flags, fd, 0);
    unsigned long t1 = test ? 0 : now_ns();
    if (test && map && addr == MAP_FAILED && (errno == EINVAL || errno == ENOSYS)) {
        printf("populate-skip errno=%d resident=0\n", errno);
        return 0;
    }
    if (addr == MAP_FAILED)
        check(0, "mmap");
    if (test) {
        initial = resident(addr);
        check(map || initial == 0, "cold mapping");
        mapped = snapshot();
    }
    if (advice)
        rc = madvise(addr, LEN, advice);
    unsigned long t2 = test || !advice ? t1 : now_ns();
    if (test) {
        int err = rc ? errno : 0;
        prepared = resident(addr);
        ready = snapshot();
        if ((map || advice) && !prepared && (!rc || err == EINVAL || err == ENOSYS)) {
            printf("populate-skip errno=%d resident=0\n", err);
            return 0;
        }
        check(!rc && initial == (map ? PAGES : 0) &&
              prepared == (map || advice ? PAGES : 0), "prefault");
        for (int p = 0; p < prepared; p++)
            verify(addr + p * WORDS, p, 0);
    }
    volatile uint32_t *data = addr;
    for (int i = 0; i < PAGES; i++) {
        int p = i * 17 % PAGES;
        if (write)
            data[p * WORDS] = ~(uint32_t)(0x10000 + p);
        else
            (void)data[p * WORDS];
    }
    unsigned long end = test ? 0 : now_ns();
    check(rc == 0, "madvise");
    struct stats touched = snapshot();
    int pages = resident(addr);
    check(pages == PAGES, "first access");
    scan(fd, PAGES, 16, 1);
    struct stats hot = snapshot();
    // Check the original file before eviction, including on private writes.
    scan(fd, 0, PAGES, 1);
    for (int p = 0; p < PAGES; p++)
        verify(addr + p * WORDS, p, write);
    struct stats held = snapshot();
    check(munmap(addr, LEN) == 0, "munmap");
    struct stats released = snapshot();
    // A second read promotes each replacement, displacing even active pages.
    scan(fd, PAGES + CACHE, CACHE, 2);
    struct stats pressure = snapshot();
    scan(fd, 0, PAGES, 1);
    struct stats reload = snapshot();
    check(close(fd) == 0, "close");
    if (test)
        printf("populate-check rc=%d initial=%d prepared=%d map_frames=%ld ready_frames=%ld ready_pins=%ld\n",
               rc, initial, prepared, base.free - mapped.free, base.free - ready.free, ready.pinned - base.pinned);
    else
        printf("populate-ns mmap=%lu advice=%lu first=%lu total=%lu\n",
               t1 - start, t2 - t1, end - t2, end - start);
    printf("populate-ok policy=lru capacity=%d resident=%d frames=%ld hits=%ld misses=%ld sectors=%ld "
           "evictions=%ld hot_hits=%ld hot_misses=%ld file_misses=%ld pins=%ld unpinned=%ld freed=%ld pressure_evictions=%ld "
           "reload_misses=%ld reload_sectors=%ld verified=1\n",
           CACHE, pages, base.free - touched.free, touched.hits - base.hits, touched.misses - base.misses,
           touched.sectors - base.sectors, touched.evictions - base.evictions, hot.hits - touched.hits,
           hot.misses - touched.misses, held.misses - hot.misses,
           held.pinned - base.pinned, held.pinned - released.pinned, released.free - held.free,
           pressure.evictions - released.evictions, reload.misses - pressure.misses, reload.sectors - pressure.sectors);
    return 0;
}
