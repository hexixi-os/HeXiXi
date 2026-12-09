#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

enum {
    PAGE_SIZE = 4096,
    FILE_PAGES = 2048, // 8 MiB backing file
    READ_WORKERS = 4,
};

struct cache_stats {
    unsigned long capacity;
    unsigned long resident;
    unsigned long shards;
    unsigned long active;
    unsigned long inactive;
    unsigned long direct_reclaims;
    unsigned long free_frames;
    unsigned long wmark_low;
    unsigned long hits;
    unsigned long misses;
};

static void check(int cond, const char *msg)
{
    if (!cond) {
        fprintf(stderr, "page-cache-reclaim: %s failed (errno=%d)\n", msg, errno);
        _Exit(1);
    }
}

static struct cache_stats read_proc_stats(void)
{
    char buf[2048];
    int fd = open("/proc/page_cache", O_RDONLY);
    check(fd >= 0, "open /proc/page_cache");
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    check(n > 0, "read /proc/page_cache");
    buf[n] = '\0';
    close(fd);

    struct cache_stats st;
    memset(&st, 0, sizeof(st));
    char *line = buf;
    while (line && *line) {
        char *nl = strchr(line, '\n');
        if (nl)
            *nl = '\0';
        char *eq = strchr(line, '=');
        if (eq) {
            *eq = '\0';
            unsigned long val = strtoul(eq + 1, NULL, 10);
            if (strcmp(line, "capacity") == 0) st.capacity = val;
            else if (strcmp(line, "resident_pages") == 0) st.resident = val;
            else if (strcmp(line, "shards") == 0) st.shards = val;
            else if (strcmp(line, "active_pages") == 0) st.active = val;
            else if (strcmp(line, "inactive_pages") == 0) st.inactive = val;
            else if (strcmp(line, "direct_reclaims") == 0) st.direct_reclaims = val;
            else if (strcmp(line, "free_frames") == 0) st.free_frames = val;
            else if (strcmp(line, "wmark_low") == 0) st.wmark_low = val;
            else if (strcmp(line, "hits") == 0) st.hits = val;
            else if (strcmp(line, "misses") == 0) st.misses = val;
        }
        line = nl ? nl + 1 : NULL;
    }
    return st;
}

static void *reader_worker(void *arg)
{
    unsigned id = (unsigned)(uintptr_t)arg;
    int fd = open("bulk.bin", O_RDONLY);
    check(fd >= 0, "worker open bulk.bin");
    unsigned char buf[PAGE_SIZE];
    // Read overlapping hot pages and distinct cold pages concurrently across shards.
    for (unsigned round = 0; round < 3; ++round) {
        for (unsigned p = 0; p < 128; ++p) {
            off_t off = (off_t)((p + id * 32) % FILE_PAGES) * PAGE_SIZE;
            check(pread(fd, buf, PAGE_SIZE, off) == PAGE_SIZE, "worker pread");
            unsigned page = (unsigned)(off / PAGE_SIZE);
            check(buf[0] == (unsigned char)(page & 0xff), "worker data integrity");
        }
    }
    close(fd);
    return NULL;
}

int main(void)
{
    // 1. Verify /proc/meminfo includes Cached.
    {
        char meminfo[512];
        int fd = open("/proc/meminfo", O_RDONLY);
        check(fd >= 0, "open /proc/meminfo");
        ssize_t n = read(fd, meminfo, sizeof(meminfo) - 1);
        check(n > 0, "read /proc/meminfo");
        meminfo[n] = '\0';
        close(fd);
        check(strstr(meminfo, "Cached:") != NULL, "/proc/meminfo has Cached:");
    }

    // 2. Fill dynamic page cache with 8 MiB file (2048 pages).
    int fd = open("bulk.bin", O_RDONLY);
    check(fd >= 0, "open bulk.bin");
    unsigned char page_buf[PAGE_SIZE];
    for (unsigned p = 0; p < FILE_PAGES; ++p) {
        check(pread(fd, page_buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "fill pread");
        check(page_buf[0] == (unsigned char)(p & 0xff), "fill verify");
    }
    // Re-read first 256 pages to promote them to Active.
    for (unsigned p = 0; p < 256; ++p) {
        check(pread(fd, page_buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "hot pread");
    }
    close(fd);

    // 3. Multi-core concurrent shard reads.
    pthread_t workers[READ_WORKERS];
    for (unsigned i = 0; i < READ_WORKERS; ++i)
        check(pthread_create(&workers[i], NULL, reader_worker, (void *)(uintptr_t)i) == 0, "pthread_create");
    for (unsigned i = 0; i < READ_WORKERS; ++i)
        check(pthread_join(workers[i], NULL) == 0, "pthread_join");

    struct cache_stats warm = read_proc_stats();
    check(warm.shards == 16, "shards == 16");
    check(warm.capacity > 256, "dynamic capacity expanded above 256");
    check(warm.resident > 256, "resident pages exceeded 256 in dynamic mode");
    check(warm.active > 0, "active pages populated");

    // 4. Allocate anonymous pages until free_frames dips below wmark_low, forcing direct reclaim.
    size_t target_pages = warm.free_frames > warm.wmark_low
                              ? (warm.free_frames - warm.wmark_low + 256)
                              : 512;
    // LA64's 256 MiB guest has roughly twice the allocator pool of RV64's 128 MiB guest.
    if (target_pages > 32000)
        target_pages = 32000;
    size_t alloc_bytes = target_pages * PAGE_SIZE;
    unsigned char *anon = mmap(NULL, alloc_bytes, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(anon != MAP_FAILED, "mmap anonymous pressure");
    for (size_t p = 0; p < target_pages; ++p) {
        anon[p * PAGE_SIZE] = (unsigned char)(p ^ 0xa5);
    }

    struct cache_stats after = read_proc_stats();
    check(after.direct_reclaims > warm.direct_reclaims, "direct reclaim triggered under memory pressure");
    check(after.capacity < warm.capacity, "dynamic capacity shrank under memory pressure");
    check(munmap(anon, alloc_bytes) == 0, "munmap anonymous pressure");

    printf("page-cache-reclaim-ok shards=%lu warm_cap=%lu warm_res=%lu active=%lu after_cap=%lu after_res=%lu direct_reclaims=%lu hits=%lu misses=%lu\n",
           warm.shards, warm.capacity, warm.resident, warm.active,
           after.capacity, after.resident, after.direct_reclaims - warm.direct_reclaims,
           after.hits, after.misses);
    return 0;
}
