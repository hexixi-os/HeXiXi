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
    HELD_PAGES = 1792,
    SHARDS = 16,
    READ_WORKERS = 4,
    BATCH_PAGES = 256,
};

struct cache_stats {
    unsigned long capacity;
    unsigned long resident;
    unsigned long pinned;
    unsigned long bypasses;
    unsigned long shards;
    unsigned long active;
    unsigned long inactive;
    unsigned long direct_reclaims;
    unsigned long free_frames;
    unsigned long wmark_min;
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
            else if (strcmp(line, "pinned_pages") == 0) st.pinned = val;
            else if (strcmp(line, "bypasses") == 0) st.bypasses = val;
            else if (strcmp(line, "shards") == 0) st.shards = val;
            else if (strcmp(line, "active_pages") == 0) st.active = val;
            else if (strcmp(line, "inactive_pages") == 0) st.inactive = val;
            else if (strcmp(line, "direct_reclaims") == 0) st.direct_reclaims = val;
            else if (strcmp(line, "free_frames") == 0) st.free_frames = val;
            else if (strcmp(line, "wmark_min") == 0) st.wmark_min = val;
            else if (strcmp(line, "wmark_low") == 0) st.wmark_low = val;
            else if (strcmp(line, "hits") == 0) st.hits = val;
            else if (strcmp(line, "misses") == 0) st.misses = val;
        }
        line = nl ? nl + 1 : NULL;
    }
    return st;
}

struct reader {
    unsigned id;
    int fd;
};

static void *reader_worker(void *arg)
{
    const struct reader *reader = arg;
    unsigned id = reader->id;
    int fd = reader->fd;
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

// One cold page per shard, in reverse order to avoid sequential bypass.
static void probe_shards(int fd, unsigned end)
{
    unsigned char buf[PAGE_SIZE];
    for (unsigned p = end; p-- > end - SHARDS;) {
        check(pread(fd, buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "cold admission");
        check(buf[0] == (unsigned char)p && buf[PAGE_SIZE - 1] == (unsigned char)p, "cold data");
    }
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

    // 2. Reserve two cold pages per shard for admissions under pressure.
    int fd = open("bulk.bin", O_RDONLY);
    check(fd >= 0, "open bulk.bin");
    unsigned char page_buf[PAGE_SIZE];
    for (unsigned p = 0; p < FILE_PAGES - 2 * SHARDS; ++p) {
        check(pread(fd, page_buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "fill pread");
        check(page_buf[0] == (unsigned char)(p & 0xff), "fill verify");
    }
    // Re-read first 256 pages to promote them to Active.
    for (unsigned p = 0; p < 256; ++p) {
        check(pread(fd, page_buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "hot pread");
    }

    // 3. Multi-core concurrent shard reads.
    // Give each reader its own descriptor before starting concurrent pread calls.
    struct reader readers[READ_WORKERS];
    pthread_t workers[READ_WORKERS];
    for (unsigned i = 0; i < READ_WORKERS; ++i) {
        readers[i].id = i;
        readers[i].fd = open("bulk.bin", O_RDONLY);
        check(readers[i].fd >= 0, "worker open bulk.bin");
    }
    for (unsigned i = 0; i < READ_WORKERS; ++i)
        check(pthread_create(&workers[i], NULL, reader_worker, &readers[i]) == 0, "pthread_create");
    for (unsigned i = 0; i < READ_WORKERS; ++i)
        check(pthread_join(workers[i], NULL) == 0, "pthread_join");

    size_t held_bytes = HELD_PAGES * PAGE_SIZE;
    const volatile unsigned char *held = mmap(NULL, held_bytes, PROT_READ, MAP_SHARED, fd, 0);
    check(held != MAP_FAILED, "map bulk.bin");
    for (unsigned p = 0; p < HELD_PAGES; ++p)
        check(held[p * PAGE_SIZE] == (unsigned char)p, "fault mapped page");
    struct cache_stats warm = read_proc_stats();
    check(warm.shards == SHARDS, "shards == 16");
    check(warm.pinned >= HELD_PAGES, "file mapping pins cache pages");
    check(warm.capacity > 256, "dynamic capacity expanded above 256");
    check(warm.resident > 256, "resident pages exceeded 256 in dynamic mode");
    check(warm.active > 0, "active pages populated");

    // 4. Bound total pressure by the warm snapshot, even if reclaim frees more frames.
    check(warm.wmark_min > 0 && warm.wmark_low > warm.wmark_min, "valid frame watermarks");
    check(warm.free_frames > warm.wmark_min && warm.free_frames - warm.wmark_min > BATCH_PAGES,
          "enough free frames for pressure above minimum reserve");
    size_t target_pages = warm.free_frames - warm.wmark_min - BATCH_PAGES;
    check(target_pages <= SIZE_MAX / PAGE_SIZE, "pressure mapping size");
    fprintf(stderr, "page-cache-reclaim-warm free_frames=%lu wmark_min=%lu wmark_low=%lu planned=%zu capacity=%lu\n",
            warm.free_frames, warm.wmark_min, warm.wmark_low, target_pages, warm.capacity);
    size_t alloc_bytes = target_pages * PAGE_SIZE;
    volatile unsigned char *anon = mmap(NULL, alloc_bytes, PROT_READ | PROT_WRITE,
                                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(anon != MAP_FAILED, "mmap anonymous pressure");
    size_t touched = 0;
    struct cache_stats after = read_proc_stats();
    const char *stop = "budget-exhausted";
    while (touched < target_pages) {
        // Allow for the next batch, page tables and metadata, and one spare batch.
        if (after.free_frames <= after.wmark_min ||
            after.free_frames - after.wmark_min < 3 * BATCH_PAGES) {
            stop = "min-reserve";
            break;
        }
        size_t end = target_pages - touched > BATCH_PAGES ? touched + BATCH_PAGES : target_pages;
        for (; touched < end; ++touched)
            anon[touched * PAGE_SIZE] = (unsigned char)(touched ^ 0xa5);
        after = read_proc_stats();
        if (after.direct_reclaims > warm.direct_reclaims && after.capacity < warm.capacity) {
            stop = "reclaimed";
            break;
        }
    }

    fprintf(stderr, "page-cache-reclaim-after touched=%zu free_frames=%lu capacity=%lu direct_reclaims_delta=%lu stop=%s\n",
            touched, after.free_frames, after.capacity, after.direct_reclaims - warm.direct_reclaims, stop);
    check(after.direct_reclaims > warm.direct_reclaims, "direct reclaim triggered under memory pressure");
    check(after.capacity < warm.capacity, "dynamic capacity shrank under memory pressure");

    // 5. Keep pressure constant while releasing the file mapping.
    probe_shards(fd, FILE_PAGES);
    struct cache_stats full = read_proc_stats();
    check(full.pinned >= HELD_PAGES && full.bypasses > after.bypasses, "pinned shard bypass");
    for (unsigned p = 0; p < HELD_PAGES; ++p)
        check(held[p * PAGE_SIZE] == (unsigned char)p &&
              held[(p + 1) * PAGE_SIZE - 1] == (unsigned char)p, "mapped data under pressure");
    check(munmap((void *)held, held_bytes) == 0, "unmap bulk.bin");
    probe_shards(fd, FILE_PAGES - SHARDS);
    struct cache_stats released = read_proc_stats();
    check(released.pinned < HELD_PAGES && released.resident < HELD_PAGES, "mapped pages reclaimed");
    check(munmap((void *)anon, alloc_bytes) == 0, "munmap anonymous pressure");
    for (unsigned p = 0; p < HELD_PAGES; ++p) {
        check(pread(fd, page_buf, PAGE_SIZE, (off_t)p * PAGE_SIZE) == PAGE_SIZE, "reload after unmap");
        check(page_buf[0] == (unsigned char)p && page_buf[PAGE_SIZE - 1] == (unsigned char)p,
              "reloaded data");
    }
    close(fd);
    struct cache_stats reload = read_proc_stats();
    check(reload.misses >= released.misses + HELD_PAGES - released.resident, "reload missed reclaimed pages");
    printf("page-cache-mapping-ok pinned=%lu bypasses=%lu released_pinned=%lu resident=%lu reload_misses=%lu\n",
           full.pinned, full.bypasses - after.bypasses, released.pinned, released.resident,
           reload.misses - released.misses);

    printf("page-cache-reclaim-ok shards=%lu warm_cap=%lu warm_res=%lu active=%lu after_cap=%lu after_res=%lu direct_reclaims=%lu hits=%lu misses=%lu\n",
           warm.shards, warm.capacity, warm.resident, warm.active,
           after.capacity, after.resident, after.direct_reclaims - warm.direct_reclaims,
           after.hits, after.misses);
    return 0;
}
