// LD_PRELOAD volatile write-cache shim for QEMU's raw disk file.
//
// Every pwrite/pwritev to VOLCACHE_FILE goes to an in-process memory copy and
// only dirties 4 KiB bitmap pages. fsync()/fdatasync() commits dirty pages to
// the backing file and calls the real fdatasync. SIGKILL therefore discards
// exactly the writes which QEMU did not flush — a software write-cache loss
// (docs: "no real device" caveat remains: this models a volatile device cache
// on the host, not a physical SSD/SD controller).
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define PAGE 4096
#define MAX_FDS 1024

static ssize_t (*real_pread)(int, void *, size_t, off_t);
static ssize_t (*real_pwrite)(int, const void *, size_t, off_t);
static ssize_t (*real_preadv)(int, const struct iovec *, int, off_t);
static ssize_t (*real_pwritev)(int, const struct iovec *, int, off_t);
static ssize_t (*real_preadv2)(int, const struct iovec *, int, off_t, int);
static ssize_t (*real_pwritev2)(int, const struct iovec *, int, off_t, int);
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);

static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static unsigned char *mem;
static unsigned char *dirty;
static size_t file_size, pages;
static int cache_fd = -1;
static char target_path[1024];
static int target_fds[MAX_FDS];
static int trace_fd = -1;
static unsigned long long n_writes, n_commits, n_pages_committed;

static void init_real(void)
{
    if (real_pwrite) return;
    real_pread = dlsym(RTLD_NEXT, "pread");
    real_pwrite = dlsym(RTLD_NEXT, "pwrite");
    real_preadv = dlsym(RTLD_NEXT, "preadv");
    real_pwritev = dlsym(RTLD_NEXT, "pwritev");
    real_preadv2 = dlsym(RTLD_NEXT, "preadv2");
    real_pwritev2 = dlsym(RTLD_NEXT, "pwritev2");
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
}

static void trace_line(const char *fmt, unsigned long long a, unsigned long long b)
{
    if (trace_fd < 0) return;
    char buf[160];
    int n = snprintf(buf, sizeof(buf), fmt, a, b);
    if (n > 0) {
        ssize_t r = write(trace_fd, buf, (size_t)n);
        (void)r;
    }
}

static int ensure_loaded(void)
{
    if (mem) return 0;
    const char *path = getenv("VOLCACHE_FILE");
    if (!path) return -1;
    if (!realpath(path, target_path)) return -1;
    cache_fd = open(target_path, O_RDWR);
    if (cache_fd < 0) return -1;
    struct stat st;
    if (fstat(cache_fd, &st) != 0) return -1;
    file_size = (size_t)st.st_size;
    pages = (file_size + PAGE - 1) / PAGE;
    mem = mmap(NULL, file_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    dirty = mmap(NULL, (pages + 7) / 8, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mem == MAP_FAILED || dirty == MAP_FAILED) return -1;
    for (size_t off = 0; off < file_size;) {
        ssize_t n = real_pread(cache_fd, mem + off, file_size - off, (off_t)off);
        if (n <= 0) return -1;
        off += (size_t)n;
    }
    return 0;
}

static int is_target(int fd)
{
    if (fd < 0 || fd >= MAX_FDS) return 0;
    if (target_fds[fd]) return 1;
    char link[64], path[1024];
    snprintf(link, sizeof(link), "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, path, sizeof(path) - 1);
    if (n <= 0) return 0;
    path[n] = 0;
    char real[1024];
    if (!realpath(path, real)) return 0;
    target_path[0] = 0;
    ensure_loaded();
    if (target_path[0] && strcmp(real, target_path) == 0) {
        target_fds[fd] = 1;
        return 1;
    }
    return 0;
}

static void mark_dirty(size_t off, size_t len)
{
    while (len) {
        size_t p = off / PAGE;
        size_t in = off % PAGE;
        size_t take = PAGE - in;
        if (take > len) take = len;
        if (p < pages) dirty[p / 8] |= (unsigned char)(1u << (p % 8));
        off += take;
        len -= take;
    }
}

static ssize_t mem_read(int fd, void *buf, size_t count, off_t off)
{
    (void)fd;
    pthread_mutex_lock(&mu);
    if (ensure_loaded() != 0) { pthread_mutex_unlock(&mu); errno = EIO; return -1; }
    ssize_t r = 0;
    if (off >= 0 && (size_t)off < file_size) {
        size_t avail = file_size - (size_t)off;
        r = (ssize_t)(count < avail ? count : avail);
        memcpy(buf, mem + (size_t)off, (size_t)r);
    }
    pthread_mutex_unlock(&mu);
    return r;
}

static ssize_t mem_readv(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    (void)fd;
    pthread_mutex_lock(&mu);
    if (ensure_loaded() != 0) { pthread_mutex_unlock(&mu); errno = EIO; return -1; }
    ssize_t total = 0;
    for (int i = 0; i < iovcnt; i++) {
        size_t want = iov[i].iov_len;
        if (off + total < 0 || (size_t)(off + total) >= file_size) break;
        size_t avail = file_size - (size_t)(off + total);
        if (want > avail) want = avail;
        memcpy(iov[i].iov_base, mem + (size_t)(off + total), want);
        total += (ssize_t)want;
        if (want < iov[i].iov_len) break;
    }
    pthread_mutex_unlock(&mu);
    return total;
}

static ssize_t mem_write(int fd, const void *buf, size_t count, off_t off)
{
    (void)fd;
    pthread_mutex_lock(&mu);
    if (ensure_loaded() != 0) { pthread_mutex_unlock(&mu); errno = EIO; return -1; }
    n_writes++;
    ssize_t r = 0;
    if (off >= 0 && (size_t)off < file_size) {
        size_t avail = file_size - (size_t)off;
        r = (ssize_t)(count < avail ? count : avail);
        memcpy(mem + (size_t)off, buf, (size_t)r);
        mark_dirty((size_t)off, (size_t)r);
    }
    pthread_mutex_unlock(&mu);
    return r;
}

static ssize_t mem_writev(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    (void)fd;
    pthread_mutex_lock(&mu);
    if (ensure_loaded() != 0) { pthread_mutex_unlock(&mu); errno = EIO; return -1; }
    n_writes++;
    ssize_t total = 0;
    for (int i = 0; i < iovcnt; i++) {
        size_t want = iov[i].iov_len;
        if (off + total < 0 || (size_t)(off + total) >= file_size) break;
        size_t avail = file_size - (size_t)(off + total);
        if (want > avail) want = avail;
        memcpy(mem + (size_t)(off + total), iov[i].iov_base, want);
        mark_dirty((size_t)(off + total), want);
        total += (ssize_t)want;
        if (want < iov[i].iov_len) break;
    }
    pthread_mutex_unlock(&mu);
    return total;
}

static int commit_and_sync(int fd, int use_fdatasync)
{
    pthread_mutex_lock(&mu);
    if (ensure_loaded() != 0) { pthread_mutex_unlock(&mu); errno = EIO; return -1; }
    unsigned long long committed = 0;
    for (size_t p = 0; p < pages; p++) {
        if (!(dirty[p / 8] & (1u << (p % 8)))) continue;
        size_t off = p * PAGE;
        size_t len = file_size - off;
        if (len > PAGE) len = PAGE;
        size_t done = 0;
        while (done < len) {
            ssize_t n = real_pwrite(cache_fd, mem + off + done, len - done, (off_t)(off + done));
            if (n <= 0) { pthread_mutex_unlock(&mu); return -1; }
            done += (size_t)n;
        }
        dirty[p / 8] &= (unsigned char)~(1u << (p % 8));
        committed++;
    }
    int rc = use_fdatasync ? real_fdatasync(fd) : real_fsync(fd);
    n_commits++;
    n_pages_committed += committed;
    trace_line("VOLCACHE_COMMIT flush=%llu pages=%llu\n", n_commits, committed);
    trace_line("VOLCACHE_TOTAL writes=%llu committed_pages=%llu\n", n_writes, n_pages_committed);
    pthread_mutex_unlock(&mu);
    return rc;
}

// Resolve all real symbols lazily but before any interception.
__attribute__((constructor)) static void vc_ctor(void)
{
    init_real();
    memset(target_fds, 0, sizeof(target_fds));
    const char *trace = getenv("VOLCACHE_TRACE");
    if (trace) trace_fd = open(trace, O_WRONLY | O_CREAT | O_APPEND, 0644);
}

ssize_t pread(int fd, void *buf, size_t count, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_read(fd, buf, count, off);
    return real_pread(fd, buf, count, off);
}
ssize_t pread64(int fd, void *buf, size_t count, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_read(fd, buf, count, off);
    return real_pread(fd, buf, count, off);
}
ssize_t pwrite(int fd, const void *buf, size_t count, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_write(fd, buf, count, off);
    return real_pwrite(fd, buf, count, off);
}
ssize_t pwrite64(int fd, const void *buf, size_t count, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_write(fd, buf, count, off);
    return real_pwrite(fd, buf, count, off);
}
ssize_t preadv(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_readv(fd, iov, iovcnt, off);
    return real_preadv(fd, iov, iovcnt, off);
}
ssize_t preadv64(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_readv(fd, iov, iovcnt, off);
    return real_preadv(fd, iov, iovcnt, off);
}
ssize_t pwritev(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_writev(fd, iov, iovcnt, off);
    return real_pwritev(fd, iov, iovcnt, off);
}
ssize_t pwritev64(int fd, const struct iovec *iov, int iovcnt, off_t off)
{
    init_real();
    if (is_target(fd)) return mem_writev(fd, iov, iovcnt, off);
    return real_pwritev(fd, iov, iovcnt, off);
}
ssize_t preadv2(int fd, const struct iovec *iov, int iovcnt, off_t off, int flags)
{
    init_real();
    if (is_target(fd)) return mem_readv(fd, iov, iovcnt, off);
    return real_preadv2 ? real_preadv2(fd, iov, iovcnt, off, flags) : real_preadv(fd, iov, iovcnt, off);
}
ssize_t pwritev2(int fd, const struct iovec *iov, int iovcnt, off_t off, int flags)
{
    init_real();
    if (is_target(fd)) return mem_writev(fd, iov, iovcnt, off);
    return real_pwritev2 ? real_pwritev2(fd, iov, iovcnt, off, flags) : real_pwritev(fd, iov, iovcnt, off);
}
int fsync(int fd)
{
    init_real();
    if (is_target(fd)) return commit_and_sync(fd, 0);
    return real_fsync(fd);
}
int fdatasync(int fd)
{
    init_real();
    if (is_target(fd)) return commit_and_sync(fd, 1);
    return real_fdatasync(fd);
}
