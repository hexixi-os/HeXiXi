#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
int main(void)
{
    int fd = open("/crash.dat", O_RDWR);
    if (fd < 0) { printf("UNSYNCED_ERROR open\n"); return 1; }
    unsigned char rec[512];
    memset(rec, 0x55, sizeof(rec));
    memcpy(rec, "UNSYNCED-TEST", 13);
    ssize_t n = pwrite(fd, rec, sizeof(rec), 0);
    if (n != (ssize_t)sizeof(rec)) { printf("UNSYNCED_ERROR pwrite\n"); return 1; }
    printf("UNSYNCED_WROTE\n");
    fflush(stdout);
    // Deliberately no fsync/fdatasync/close: only a volatile cache has it.
    for (;;) sleep(1);
}
