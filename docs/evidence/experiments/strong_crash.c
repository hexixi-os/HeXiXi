// Stronger crash-consistency probe for the Ext4 transaction/flush work.
// Covers: in-place overwrite in one file, same-inode concurrent writers on
// one page, truncate/shrink metadata, and directory rename metadata.
// Writer mode runs until SIGKILL; verify mode is selected by a marker file
// made non-empty at the start of the writer boot.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#define REC_SIZE 512
#define OVW_SLOTS 256
#define OVW_FILE "/ovw.bin"
#define CONC_FILE "/conc.bin"
#define TRUNC_FILE "/trunc.bin"
#define META_DIR "/meta"
#define META_CUR "/meta/cur"
#define META_TMP "/meta/tmp"
#define MARKER "/strong_empty"
#define MAGIC 0x5354524f4e475231ull

struct record {
    uint64_t magic;
    uint64_t gen;
    uint32_t slot;
    uint32_t tag;
    unsigned char payload[REC_SIZE - 28];
    uint32_t crc;
};

static pthread_mutex_t print_mu = PTHREAD_MUTEX_INITIALIZER;

static uint32_t fnv32(const unsigned char *p, size_t n)
{
    uint32_t h = 2166136261u;
    for (size_t i = 0; i < n; i++) {
        h ^= p[i];
        h *= 16777619u;
    }
    return h;
}

static void fill_record(unsigned char *buf, uint64_t gen, uint32_t slot)
{
    struct record r;
    memset(&r, 0, sizeof(r));
    r.magic = MAGIC;
    r.gen = gen;
    r.slot = slot;
    r.tag = slot ^ (uint32_t)(gen * 17u);
    for (size_t i = 0; i < sizeof(r.payload); i++)
        r.payload[i] = (unsigned char)((gen * 131u + i * 7u + slot) & 0xff);
    r.crc = fnv32((const unsigned char *)&r, REC_SIZE - 4);
    memcpy(buf, &r, REC_SIZE);
}

static int check_record(const unsigned char *buf, uint32_t *slot, uint64_t *gen)
{
    struct record r;
    memcpy(&r, buf, REC_SIZE);
    if (r.magic != MAGIC)
        return 0;
    if (r.crc != fnv32(buf, REC_SIZE - 4))
        return 0;
    *slot = r.slot;
    *gen = r.gen;
    return 1;
}

static void emit_line(const char *line)
{
    pthread_mutex_lock(&print_mu);
    ssize_t n = write(1, line, strlen(line));
    (void)n;
    pthread_mutex_unlock(&print_mu);
}

static void ack_u64(const char *kind, uint64_t value)
{
    char b[128];
    int n = snprintf(b, sizeof(b), "STRONG_ACK,kind=%s,op=%llu\n",
                     kind, (unsigned long long)value);
    pthread_mutex_lock(&print_mu);
    ssize_t w = write(1, b, (size_t)n);
    (void)w;
    pthread_mutex_unlock(&print_mu);
}

static int write_all_at(int fd, const void *buf, size_t len, off_t off)
{
    const unsigned char *p = buf;
    while (len) {
        ssize_t n = pwrite(fd, p, len, off);
        if (n <= 0)
            return -1;
        p += n;
        off += n;
        len -= (size_t)n;
    }
    return 0;
}

static void *ovw_thread(void *unused)
{
    (void)unused;
    int fd = open(OVW_FILE, O_RDWR);
    if (fd < 0)
        return NULL;
    unsigned char rec[REC_SIZE];
    for (uint64_t op = 1;; op++) {
        uint64_t slot = (op - 1) % OVW_SLOTS;
        fill_record(rec, op, (uint32_t)slot);
        if (write_all_at(fd, rec, REC_SIZE, (off_t)(slot * REC_SIZE)) != 0)
            break;
        if (fsync(fd) != 0)
            break;
        ack_u64("ovw", op);
    }
    close(fd);
    return NULL;
}

struct conc_arg { int fd; uint32_t tid; };

static void *conc_thread(void *arg)
{
    struct conc_arg *a = arg;
    unsigned char rec[REC_SIZE];
    for (uint64_t op = 1;; op++) {
        fill_record(rec, op, a->tid);
        if (write_all_at(a->fd, rec, REC_SIZE, (off_t)(a->tid * REC_SIZE)) != 0)
            break;
        if (fsync(a->fd) != 0)
            break;
        char b[128];
        int n = snprintf(b, sizeof(b), "STRONG_ACK,kind=conc,tid=%u,op=%llu\n",
                         a->tid, (unsigned long long)op);
        pthread_mutex_lock(&print_mu);
        ssize_t w = write(1, b, (size_t)n);
        (void)w;
        pthread_mutex_unlock(&print_mu);
    }
    return NULL;
}

static void *trunc_thread(void *unused)
{
    (void)unused;
    int fd = open(TRUNC_FILE, O_RDWR);
    if (fd < 0)
        return NULL;
    unsigned char rec[REC_SIZE];
    for (uint64_t op = 1;; op++) {
        uint64_t pos = (op - 1) % 128;
        off_t target;
        if (pos < 64) {
            target = (off_t)((63 - pos) * REC_SIZE);
            if (ftruncate(fd, target) != 0)
                break;
        } else {
            uint64_t idx = pos - 64; // append record idx (0..63)
            fill_record(rec, op, (uint32_t)idx);
            if (write_all_at(fd, rec, REC_SIZE, (off_t)(idx * REC_SIZE)) != 0)
                break;
            target = (off_t)((idx + 1) * REC_SIZE);
        }
        if (fsync(fd) != 0)
            break;
        char b[128];
        int n = snprintf(b, sizeof(b),
                         "STRONG_ACK,kind=trunc,op=%llu,target=%llu\n",
                         (unsigned long long)op, (unsigned long long)target);
        pthread_mutex_lock(&print_mu);
        ssize_t w = write(1, b, (size_t)n);
        (void)w;
        pthread_mutex_unlock(&print_mu);
    }
    close(fd);
    return NULL;
}

static void *meta_thread(void *unused)
{
    (void)unused;
    unsigned char rec[REC_SIZE];
    for (uint64_t op = 1;; op++) {
        int fd = open(META_TMP, O_CREAT | O_TRUNC | O_RDWR, 0644);
        if (fd < 0)
            break;
        fill_record(rec, op, 0xFFFF);
        if (write_all_at(fd, rec, REC_SIZE, 0) != 0) {
            close(fd);
            break;
        }
        if (fsync(fd) != 0) {
            close(fd);
            break;
        }
        close(fd);
        if (rename(META_TMP, META_CUR) != 0)
            break;
        int dfd = open(META_DIR, O_RDONLY | O_DIRECTORY);
        if (dfd < 0)
            break;
        if (fsync(dfd) != 0) {
            close(dfd);
            break;
        }
        close(dfd);
        ack_u64("meta", op);
    }
    return NULL;
}

static int verify_mode(void)
{
    unsigned char rec[REC_SIZE];
    int fd = open(OVW_FILE, O_RDONLY);
    if (fd < 0)
        return 1;
    for (uint32_t slot = 0; slot < OVW_SLOTS; slot++) {
        memset(rec, 0, sizeof(rec));
        if (pread(fd, rec, REC_SIZE, (off_t)(slot * REC_SIZE)) != REC_SIZE) {
            close(fd);
            return 1;
        }
        int all_zero = 1;
        for (size_t i = 0; i < REC_SIZE; i++)
            if (rec[i] != 0) { all_zero = 0; break; }
        uint32_t rslot = 0;
        uint64_t gen = 0;
        int ok = all_zero ? 1 : check_record(rec, &rslot, &gen);
        if (!all_zero && !ok)
            gen = 0;
        char b[128];
        int n = snprintf(b, sizeof(b), "STRONG_OVW,%u,%llu,%d\n", slot,
                         (unsigned long long)gen, (ok && (all_zero || rslot == slot)) ? 1 : 0);
        emit_line(b);
        (void)n;
    }
    close(fd);

    fd = open(CONC_FILE, O_RDONLY);
    if (fd < 0)
        return 1;
    for (uint32_t tid = 0; tid < 2; tid++) {
        memset(rec, 0, sizeof(rec));
        if (pread(fd, rec, REC_SIZE, (off_t)(tid * REC_SIZE)) != REC_SIZE) {
            close(fd);
            return 1;
        }
        uint32_t rslot = 0;
        uint64_t gen = 0;
        int ok = check_record(rec, &rslot, &gen) && rslot == tid;
        char b[128];
        int n = snprintf(b, sizeof(b), "STRONG_CONC,%u,%llu,%d\n", tid,
                         (unsigned long long)(ok ? gen : 0), ok ? 1 : 0);
        emit_line(b);
        (void)n;
    }
    close(fd);

    fd = open(TRUNC_FILE, O_RDONLY);
    if (fd < 0)
        return 1;
    struct stat st;
    if (fstat(fd, &st) != 0) {
        close(fd);
        return 1;
    }
    uint64_t valid = 0;
    uint64_t recs = (uint64_t)st.st_size / REC_SIZE;
    for (uint64_t i = 0; i < recs; i++) {
        memset(rec, 0, sizeof(rec));
        if (pread(fd, rec, REC_SIZE, (off_t)(i * REC_SIZE)) != REC_SIZE)
            break;
        uint32_t rslot = 0;
        uint64_t gen = 0;
        if (!check_record(rec, &rslot, &gen))
            break;
        valid++;
    }
    {
        char b[128];
        int n = snprintf(b, sizeof(b), "STRONG_TRUNC,%llu,%llu\n",
                         (unsigned long long)st.st_size, (unsigned long long)valid);
        emit_line(b);
        (void)n;
    }
    close(fd);

    fd = open(META_CUR, O_RDONLY);
    int mexists = fd >= 0;
    uint32_t mslot = 0;
    uint64_t mgen = 0;
    int mvalid = 0;
    if (mexists) {
        memset(rec, 0, sizeof(rec));
        if (pread(fd, rec, REC_SIZE, 0) == REC_SIZE) {
            mvalid = check_record(rec, &mslot, &mgen) && mslot == 0xFFFF;
        }
        close(fd);
    }
    {
        char b[128];
        int n = snprintf(b, sizeof(b), "STRONG_META,%d,%llu,%d\n",
                         mexists, (unsigned long long)(mvalid ? mgen : 0), mvalid);
        emit_line(b);
        (void)n;
    }
    emit_line("STRONG_VERIFY_DONE\n");
    return 0;
}

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    int marker = open(MARKER, O_RDWR);
    if (marker < 0)
        return 2;
    struct stat mst;
    if (fstat(marker, &mst) != 0) {
        close(marker);
        return 2;
    }
    if (mst.st_size > 0) {
        close(marker);
        return verify_mode();
    }
    unsigned char one = '1';
    if (write_all_at(marker, &one, 1, 0) != 0 || fsync(marker) != 0) {
        close(marker);
        return 2;
    }
    close(marker);

    // Setup: 64 valid 512-byte records in trunc file, then fsync once.
    int fd = open(TRUNC_FILE, O_RDWR);
    if (fd < 0)
        return 2;
    unsigned char rec[REC_SIZE];
    for (uint64_t i = 0; i < 64; i++) {
        fill_record(rec, i + 1, (uint32_t)i);
        if (write_all_at(fd, rec, REC_SIZE, (off_t)(i * REC_SIZE)) != 0)
            return 2;
    }
    if (fsync(fd) != 0)
        return 2;
    close(fd);
    ack_u64("trunc_setup", 0);

    fd = open(META_CUR, O_CREAT | O_TRUNC | O_RDWR, 0644);
    if (fd < 0)
        return 2;
    fill_record(rec, 0, 0xFFFF);
    if (write_all_at(fd, rec, REC_SIZE, 0) != 0 || fsync(fd) != 0)
        return 2;
    close(fd);
    fd = open(META_DIR, O_RDONLY | O_DIRECTORY);
    if (fd < 0 || fsync(fd) != 0)
        return 2;
    close(fd);
    ack_u64("meta_setup", 0);

    static struct conc_arg args[2];
    int cfd = open(CONC_FILE, O_RDWR);
    if (cfd < 0)
        return 2;
    pthread_t th[5];
    pthread_create(&th[0], NULL, ovw_thread, NULL);
    args[0].fd = cfd;
    args[0].tid = 0;
    args[1].fd = cfd;
    args[1].tid = 1;
    pthread_create(&th[1], NULL, conc_thread, &args[0]);
    pthread_create(&th[2], NULL, conc_thread, &args[1]);
    pthread_create(&th[3], NULL, trunc_thread, NULL);
    pthread_create(&th[4], NULL, meta_thread, NULL);
    for (;;)
        pause();
    return 0;
}
