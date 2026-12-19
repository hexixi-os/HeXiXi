#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef SYS_ioprio_set
#define SYS_ioprio_set 30
#endif
#ifndef SYS_ioprio_get
#define SYS_ioprio_get 31
#endif

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    errno = 0;
    long r1 = syscall(SYS_ioprio_set, 1 /* IOPRIO_WHO_PROCESS */, 0, (2 << 13) | 4);
    printf("ioprio_set rc=%ld errno=%d (%s)\n", r1, errno, strerror(errno));
    errno = 0;
    long r2 = syscall(SYS_ioprio_get, 1 /* IOPRIO_WHO_PROCESS */, 0);
    printf("ioprio_get rc=%ld errno=%d (%s)\n", r2, errno, strerror(errno));
    printf("ioprio_probe_done\n");
    return 0;
}
