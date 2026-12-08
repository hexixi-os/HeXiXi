#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static _Atomic int worker_tid;
static _Atomic int worker_move;
static _Atomic int worker_at_gate;
static int gate[2];
static unsigned long initial_mask;
static unsigned long remote_mask;

static void check(int condition, const char *operation)
{
    if (!condition) {
        fprintf(stderr, "sched-affinity: %s failed (errno=%d)\n", operation, errno);
        _Exit(1);
    }
}

static unsigned long cpu_mask(void)
{
    unsigned cpu;
    check(syscall(SYS_getcpu, &cpu, NULL, NULL) == 0 &&
          cpu < sizeof(unsigned long) * 8, "getcpu");
    return 1ul << cpu;
}

static unsigned long get_mask(int tid)
{
    unsigned long mask = 0;
    check(syscall(SYS_sched_getaffinity, tid, sizeof(mask), &mask) == sizeof(mask),
          "sched_getaffinity");
    return mask;
}

static void set_mask(int tid, unsigned long mask)
{
    check(syscall(SYS_sched_setaffinity, tid, sizeof(mask), &mask) == 0,
          "sched_setaffinity");
}

static void check_mask(unsigned long expected)
{
    check(get_mask(0) == expected, "effective mask");
    for (int i = 0; i < 8; ++i) {
        check(cpu_mask() == expected, "execution on pinned CPU");
        sched_yield();
    }
}

static void *worker(void *arg)
{
    (void)arg;
    check_mask(remote_mask);
    atomic_store_explicit(&worker_tid, (int)syscall(SYS_gettid), memory_order_release);
    while (!atomic_load_explicit(&worker_move, memory_order_acquire))
        atomic_signal_fence(memory_order_seq_cst);
    // The update must take effect by the next return to userspace.
    for (int i = 0; i < 64 && cpu_mask() != initial_mask; ++i)
        sched_yield();
    check_mask(initial_mask);

    char byte;
    atomic_store_explicit(&worker_at_gate, 1, memory_order_release);
    check(read(gate[0], &byte, 1) == 1 && byte == 'x', "pipe wake");
    check_mask(remote_mask);
    return NULL;
}

static void check_schedstat(unsigned long online)
{
    FILE *stat = fopen("/proc/schedstat", "r");
    check(stat != NULL, "open /proc/schedstat");
    unsigned long seen = 0, migrated = 0, wakes = 0;
    char line[256];
    while (fgets(line, sizeof(line), stat)) {
        unsigned cpu;
        unsigned long dispatches, steals, ipi, migrations, idle;
        check(sscanf(line, "cpu%u dispatches=%lu steals=%lu ipi_wakes=%lu migrations=%lu idle_entries=%lu",
                     &cpu, &dispatches, &steals, &ipi, &migrations, &idle) == 6 &&
              cpu < sizeof(online) * 8, "schedstat row");
        check(!(seen & (1ul << cpu)), "unique schedstat row");
        seen |= 1ul << cpu;
        migrated += migrations;
        wakes += ipi;
    }
    check(!ferror(stat) && fclose(stat) == 0, "read schedstat");
    check(seen == online && migrated >= 2 && wakes > 0, "schedstat counters");
}

int main(void)
{
    unsigned long online = get_mask(0);
    initial_mask = cpu_mask();
    unsigned long other = online & ~initial_mask;
    check(other != 0, "SMP online mask");
    remote_mask = other & -other;

    unsigned long offline = ~online;
    errno = 0;
    check(syscall(SYS_sched_setaffinity, 0, sizeof(offline), &offline) == -1 &&
          errno == EINVAL && get_mask(0) == online, "reject offline-only mask");
    set_mask(0, remote_mask);
    check(cpu_mask() == remote_mask, "immediate self migration");
    check_mask(remote_mask);

    pid_t child = fork();
    check(child >= 0, "fork");
    if (child == 0) {
        check_mask(remote_mask);
        _Exit(0);
    }
    int status;
    check(waitpid(child, &status, 0) == child && WIFEXITED(status) &&
          WEXITSTATUS(status) == 0, "fork inherited affinity");

    pthread_t thread;
    check(pipe(gate) == 0, "pipe");
    check(pthread_create(&thread, NULL, worker, NULL) == 0, "pthread_create");
    set_mask(0, initial_mask);

    int tid;
    while ((tid = atomic_load_explicit(&worker_tid, memory_order_acquire)) == 0)
        sched_yield();
    check(get_mask(tid) == remote_mask, "clone inherited affinity");
    set_mask(tid, initial_mask);
    check(get_mask(tid) == initial_mask, "targeted thread mask");
    atomic_store_explicit(&worker_move, 1, memory_order_release);

    while (!atomic_load_explicit(&worker_at_gate, memory_order_acquire))
        sched_yield();
    // Both threads are pinned here. Yield so the worker can park in read.
    for (int i = 0; i < 16; ++i)
        sched_yield();
    set_mask(tid, remote_mask);
    check(write(gate[1], "x", 1) == 1, "wake pinned thread");
    check(pthread_join(thread, NULL) == 0, "pthread_join");
    check_mask(initial_mask);
    set_mask(0, online);
    check(get_mask(0) == online, "restore online mask");
    check_schedstat(online);
    puts("sched-affinity-ok");
    return 0;
}
