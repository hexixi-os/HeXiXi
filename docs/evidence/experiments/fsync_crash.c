// Abrupt-kill fsync durability probe (guest side).
// First boot: create /crash.dat and append 512-byte records; fsync each; only
// after fsync returns print CRASH_ACK seq=N to the serial console.
// Second boot on the same disk: /crash.dat exists -> verify contiguous records
// and print CRASH_VERIFY valid=K bad_at=B filesize=S.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define PATH "/crash.dat"
#define REC_SIZE 512
#define MAGIC 0x4352415348465331ull
#define MAX_SEQ 1000000ull

static uint32_t crc_simple(const unsigned char *p, size_t n)
{
    uint32_t h = 2166136261u;
    for (size_t i = 0; i < n; i++) {
        h ^= p[i];
        h *= 16777619u;
    }
    return h;
}

static void fill_record(unsigned char *r, uint64_t seq)
{
    memset(r, 0, REC_SIZE);
    uint64_t magic = MAGIC;
    memcpy(r, &magic, 8);
    memcpy(r + 8, &seq, 8);
    for (int i = 16; i < REC_SIZE - 4; i++)
        r[i] = (unsigned char)((seq * 131u + (uint64_t)i * 17u) & 0xff);
    uint32_t crc = crc_simple(r, REC_SIZE - 4);
    memcpy(r + REC_SIZE - 4, &crc, 4);
}

static int check_record(const unsigned char *r, uint64_t seq)
{
    uint64_t magic = 0, rseq = 0;
    memcpy(&magic, r, 8);
    memcpy(&rseq, r + 8, 8);
    if (magic != MAGIC || rseq != seq)
        return 0;
    uint32_t crc = 0, want = 0;
    memcpy(&crc, r + REC_SIZE - 4, 4);
    want = crc_simple(r, REC_SIZE - 4);
    return crc == want;
}

static void print_line(const char *s)
{
    ssize_t r = write(1, s, strlen(s));
    (void)r;
}

static void emit(const char *s, size_t n)
{
    ssize_t r = write(1, s, n);
    (void)r;
}

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    // The image ships an empty /crash.dat so the directory entry/inode are
    // already persisted before the first boot. An empty file -> writer mode;
    // a non-empty file from a previous boot -> verify mode.
    int fd = open(PATH, O_RDWR);
    int writer = 0;
    if (fd >= 0) {
        struct stat pre;
        if (fstat(fd, &pre) == 0 && pre.st_size == 0) writer = 1;
    } else if (errno == ENOENT) {
        fd = open(PATH, O_CREAT | O_EXCL | O_RDWR, 0644);
        if (fd >= 0) writer = 1;
    }
    if (!writer) {
        // verify mode
        int vfd = open(PATH, O_RDONLY);
        if (vfd < 0) {
            char b[128];
            int n = snprintf(b, sizeof(b), "CRASH_VERIFY error=open errno=%d\n", errno);
            emit(b, (size_t)n);
            return 1;
        }
        struct stat st;
        long long size = 0;
        if (fstat(vfd, &st) == 0) size = (long long)st.st_size;
        unsigned char rec[REC_SIZE];
        uint64_t seq = 1;
        for (; seq <= MAX_SEQ; seq++) {
            if (size < (long long)(seq * REC_SIZE)) break;
            ssize_t n = pread(vfd, rec, REC_SIZE, (off_t)((seq - 1) * REC_SIZE));
            if (n != REC_SIZE) break;
            if (!check_record(rec, seq)) break;
        }
        char b[256];
        int n = snprintf(b, sizeof(b), "CRASH_VERIFY valid=%llu bad_at=%llu filesize=%lld\n",
                         (unsigned long long)(seq - 1), (unsigned long long)seq, size);
        emit(b, (size_t)n);
        close(vfd);
        return 0;
    }
    if (fd < 0) {
        char b[128];
        int n = snprintf(b, sizeof(b), "CRASH_ERROR open writer errno=%d\n", errno);
        emit(b, (size_t)n);
        return 2;
    }
    unsigned char rec[REC_SIZE];
    for (uint64_t seq = 1; seq <= MAX_SEQ; seq++) {
        fill_record(rec, seq);
        ssize_t n = pwrite(fd, rec, REC_SIZE, (off_t)((seq - 1) * REC_SIZE));
        if (n != REC_SIZE) {
            char b[128];
            int m = snprintf(b, sizeof(b), "CRASH_ERROR write seq=%llu errno=%d\n", (unsigned long long)seq, errno);
            emit(b, (size_t)m);
            return 3;
        }
        if (fsync(fd) != 0) {
            char b[128];
            int m = snprintf(b, sizeof(b), "CRASH_ERROR fsync seq=%llu errno=%d\n", (unsigned long long)seq, errno);
            emit(b, (size_t)m);
            return 4;
        }
        char ack[64];
        int m = snprintf(ack, sizeof(ack), "CRASH_ACK seq=%llu\n", (unsigned long long)seq);
        emit(ack, (size_t)m);
    }
    print_line("CRASH_WRITER_DONE\n");
    close(fd);
    return 0;
}
