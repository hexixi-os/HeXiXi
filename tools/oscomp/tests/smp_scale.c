#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum {
    MAX_CPUS = 8,
    WORKERS = 16,
    PROCESS_ROUNDS = 24,
    THREAD_ROUNDS = 16,
    SHOOTDOWN_ROUNDS = 8,
    FILE_FAULT_PAGES = 16,
    GROUP_EXIT_ROUNDS = 8,
    ITERATIONS = 256,
    COW_PAGES = 32,
    PIPE_BYTES = 64 * 1024 + 13,
};

static pthread_barrier_t start;
static pthread_mutex_t counter_lock = PTHREAD_MUTEX_INITIALIZER;
static unsigned counter;
static _Atomic unsigned thread_cpus;
static _Atomic unsigned exit_ready;
static _Thread_local unsigned tls;
static size_t page_size;

static void check(int condition, const char *operation)
{
    if (!condition) {
        fprintf(stderr, "smp-scale: %s failed (pid=%ld, errno=%d)\n",
                operation, (long)getpid(), errno);
        _Exit(1);
    }
}

static unsigned cpu_id(void)
{
    unsigned cpu = MAX_CPUS;
    check(syscall(SYS_getcpu, &cpu, NULL, NULL) == 0 && cpu < MAX_CPUS, "getcpu");
    return cpu;
}

static void transfer(int fd, void *buffer, size_t length, int sending)
{
    unsigned char *bytes = buffer;
    while (length > 0) {
        ssize_t n = sending ? write(fd, bytes, length) : read(fd, bytes, length);
        if (n < 0 && errno == EINTR)
            continue;
        check(n > 0, sending ? "pipe write" : "pipe read");
        bytes += n;
        length -= n;
    }
}

static unsigned char pipe_byte(unsigned round, unsigned worker, size_t offset)
{
    return (unsigned char)(round + 31 * worker + 17 * offset + (offset >> 8));
}

static unsigned char *map_pages(size_t pages)
{
    void *memory = mmap(NULL, pages * page_size, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(memory != MAP_FAILED, "mmap");
    return memory;
}

struct child {
    int gate[2];
    int data[2];
    pid_t pid;
};

static void process_worker(struct child *children, unsigned worker, unsigned round,
                           volatile unsigned char *private)
{
    for (unsigned i = 0; i <= worker; ++i) {
        close(children[i].gate[1]);
        close(children[i].data[0]);
        if (i != worker) {
            close(children[i].gate[0]);
            close(children[i].data[1]);
        }
    }
    const struct child *self = &children[worker];
    unsigned char start_byte;
    transfer(self->gate[0], &start_byte, 1, 0);
    close(self->gate[0]);

    for (unsigned page = 0; page < COW_PAGES; ++page) {
        size_t offset = page * page_size;
        check(private[offset] == (unsigned char)(round + page), "child CoW snapshot");
        private[offset] = (unsigned char)(worker + 37);
    }
    sched_yield();
    for (unsigned page = 0; page < COW_PAGES; ++page)
        check(private[page * page_size] == worker + 37, "child CoW isolation");

    unsigned cpu = cpu_id();
    transfer(self->data[1], &cpu, sizeof(cpu), 1);
    unsigned char payload[PIPE_BYTES];
    for (size_t offset = 0; offset < sizeof(payload); ++offset)
        payload[offset] = pipe_byte(round, worker, offset);
    transfer(self->data[1], payload, sizeof(payload), 1);
    close(self->data[1]);
    _Exit(0);
}

static void run_process_round(unsigned round, unsigned *cpus, unsigned *cross_cpu)
{
    unsigned char *private = map_pages(COW_PAGES);
    struct child children[WORKERS];

    for (unsigned page = 0; page < COW_PAGES; ++page)
        private[page * page_size] = (unsigned char)(round + page);
    for (unsigned worker = 0; worker < WORKERS; ++worker) {
        struct child *child = &children[worker];
        check(pipe(child->gate) == 0 && pipe(child->data) == 0, "pipe");
        child->pid = fork();
        check(child->pid >= 0, "fork");
        if (child->pid == 0)
            process_worker(children, worker, round, private);
        close(child->gate[0]);
        close(child->data[1]);
        // Mark these closed descriptors so children cannot close a reused fd.
        child->gate[0] = child->data[1] = -1;
    }

    for (unsigned page = 0; page < COW_PAGES; ++page)
        private[page * page_size] = (unsigned char)(round + page + 113);
    for (unsigned worker = 0; worker < WORKERS; ++worker) {
        unsigned char start_byte = 1;
        transfer(children[worker].gate[1], &start_byte, 1, 1);
        close(children[worker].gate[1]);
    }

    unsigned char payload[PIPE_BYTES];
    for (unsigned worker = 0; worker < WORKERS; ++worker) {
        const struct child *child = &children[worker];
        unsigned reader = cpu_id();
        unsigned writer;
        transfer(child->data[0], &writer, sizeof(writer), 0);
        check(writer < MAX_CPUS, "writer CPU");
        *cpus |= (1u << reader) | (1u << writer);
        *cross_cpu += reader != writer;
        transfer(child->data[0], payload, sizeof(payload), 0);
        for (size_t offset = 0; offset < sizeof(payload); ++offset)
            check(payload[offset] == pipe_byte(round, worker, offset), "pipe payload");
        char extra;
        check(read(child->data[0], &extra, 1) == 0, "pipe EOF");
        close(child->data[0]);
        int status;
        check(waitpid(child->pid, &status, 0) == child->pid &&
              WIFEXITED(status) && WEXITSTATUS(status) == 0, "waitpid");
    }
    for (unsigned page = 0; page < COW_PAGES; ++page)
        check(private[page * page_size] == (unsigned char)(round + page + 113),
              "parent CoW isolation");
    check(munmap(private, COW_PAGES * page_size) == 0, "CoW munmap");
}

struct shootdown_sync {
    _Atomic unsigned child_cpu;
    _Atomic int truncated;
};

static void run_shootdown(void)
{
    int fd = open("smp-scale-map", O_CREAT | O_RDWR, 0600);
    check(fd >= 0, "open shootdown mapping");
    unsigned cross_cpu = 0;
    for (unsigned round = 0; round < SHOOTDOWN_ROUNDS; ++round) {
        check(ftruncate(fd, 2 * page_size) == 0, "extend mapped file");
        void *mapping = mmap(NULL, 2 * page_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        check(mapping != MAP_FAILED, "shared mmap");
        struct shootdown_sync *sync = mapping;
        atomic_init(&sync->child_cpu, MAX_CPUS);
        atomic_init(&sync->truncated, 0);
        volatile unsigned char *second_page = (unsigned char *)mapping + page_size;
        *second_page = 42;
        pid_t pid = fork();
        check(pid >= 0, "fork shootdown reader");
        if (pid == 0) {
            unsigned cpu = cpu_id();
            check(*second_page == 42, "warm shared translation");
            atomic_store_explicit(&sync->child_cpu, cpu, memory_order_release);
            while (!atomic_load_explicit(&sync->truncated, memory_order_acquire))
                atomic_signal_fence(memory_order_seq_cst);
            // No syscall or explicit yield between the warmed translation and this load.
            (void)*second_page;
            check(0, "truncated page stayed readable");
        }
        unsigned reader;
        while ((reader = atomic_load_explicit(&sync->child_cpu, memory_order_acquire)) == MAX_CPUS)
            sched_yield();
        cross_cpu += cpu_id() != reader;
        check(ftruncate(fd, page_size) == 0, "truncate shared mapping");
        atomic_store_explicit(&sync->truncated, 1, memory_order_release);
        int status;
        check(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) &&
              WTERMSIG(status) == SIGBUS, "truncated page must raise SIGBUS");
        check(munmap(mapping, 2 * page_size) == 0, "shared munmap");
    }
    check(close(fd) == 0, "close shootdown mapping");
    check(cross_cpu > 0, "cross-CPU shootdown coverage");
    printf("smp-scale-shootdown-ok rounds=%u cross_cpu=%u\n", SHOOTDOWN_ROUNDS, cross_cpu);
    fflush(stdout);
}

static void *thread_worker(void *arg)
{
    unsigned id = (unsigned)(uintptr_t)arg;
    tls = id + 1;
    int rc = pthread_barrier_wait(&start);
    check(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD, "pthread barrier");
    for (unsigned i = 0; i < ITERATIONS; ++i) {
        check(pthread_mutex_lock(&counter_lock) == 0, "pthread mutex lock");
        ++counter;
        check(pthread_mutex_unlock(&counter_lock) == 0, "pthread mutex unlock");
        if (i % 32 == 0) {
            atomic_fetch_or_explicit(&thread_cpus, 1u << cpu_id(), memory_order_relaxed);
            volatile unsigned char *mapping = map_pages(2);
            mapping[0] = (unsigned char)tls;
            mapping[page_size] = (unsigned char)i;
            sched_yield();
            check(mapping[0] == tls && mapping[page_size] == i, "thread mapping");
            check(munmap((void *)mapping, 2 * page_size) == 0, "thread munmap");
        }
    }
    check(tls == id + 1, "pthread TLS");
    return (void *)(uintptr_t)tls;
}

static void run_thread_round(void)
{
    pthread_t threads[WORKERS];
    counter = 0;
    check(pthread_barrier_init(&start, NULL, WORKERS) == 0, "pthread barrier init");
    for (unsigned worker = 0; worker < WORKERS; ++worker)
        check(pthread_create(&threads[worker], NULL, thread_worker,
                             (void *)(uintptr_t)worker) == 0, "pthread create");
    for (unsigned worker = 0; worker < WORKERS; ++worker) {
        void *result;
        check(pthread_join(threads[worker], &result) == 0 &&
              (uintptr_t)result == worker + 1, "pthread join");
    }
    check(counter == WORKERS * ITERATIONS, "pthread counter");
    check(pthread_barrier_destroy(&start) == 0, "pthread barrier destroy");
}

static void *exit_worker(void *arg)
{
    int fd = (int)(intptr_t)arg;
    atomic_fetch_add_explicit(&exit_ready, 1, memory_order_release);
    if (fd >= 0) {
        char byte;
        (void)read(fd, &byte, 1);
        check(0, "group exit returned from a blocked read");
    }
    for (;;)
        (void)syscall(SYS_gettid);
    return NULL;
}

static unsigned char *file_fault_shared;
static unsigned char *file_fault_private;
static _Atomic unsigned file_fault_cpus;

static void *file_fault_worker(void *arg)
{
    unsigned id = (unsigned)(uintptr_t)arg;
    int rc = pthread_barrier_wait(&start);
    check(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD, "file fault barrier");
    atomic_fetch_or_explicit(&file_fault_cpus, 1u << cpu_id(), memory_order_relaxed);
    for (unsigned i = 0; i < FILE_FAULT_PAGES; ++i) {
        unsigned page = (id + i) % FILE_FAULT_PAGES;
        unsigned char expected = (unsigned char)(0x5au ^ (page * 17u));
        check(file_fault_shared[page * page_size] == expected, "shared file mmap first fault");
        check(file_fault_private[page * page_size] == expected, "private file mmap first fault");
    }
    return NULL;
}

static void run_file_mmap_fault(void)
{
    int fd = open("smp-scale-file-fault", O_CREAT | O_RDWR | O_TRUNC, 0600);
    check(fd >= 0, "open file fault mapping");
    size_t total = FILE_FAULT_PAGES * page_size;
    unsigned char *buf = malloc(total);
    check(buf != NULL, "malloc file fault buffer");
    for (unsigned page = 0; page < FILE_FAULT_PAGES; ++page) {
        unsigned char val = (unsigned char)(0x5au ^ (page * 17u));
        buf[page * page_size] = val;
        buf[page * page_size + page_size - 1] = val;
    }
    check(write(fd, buf, total) == (ssize_t)total, "write file fault backing");
    free(buf);

    file_fault_shared = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(file_fault_shared != MAP_FAILED, "mmap shared file fault");
    file_fault_private = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(file_fault_private != MAP_FAILED, "mmap private file fault");
    atomic_store_explicit(&file_fault_cpus, 0, memory_order_relaxed);

    pthread_t threads[WORKERS];
    check(pthread_barrier_init(&start, NULL, WORKERS) == 0, "file fault barrier init");
    for (unsigned worker = 0; worker < WORKERS; ++worker)
        check(pthread_create(&threads[worker], NULL, file_fault_worker,
                             (void *)(uintptr_t)worker) == 0, "file fault create");
    for (unsigned worker = 0; worker < WORKERS; ++worker)
        check(pthread_join(threads[worker], NULL) == 0, "file fault join");
    check(pthread_barrier_destroy(&start) == 0, "file fault barrier destroy");

    check(munmap(file_fault_private, total) == 0, "munmap private file fault");
    check(munmap(file_fault_shared, total) == 0, "munmap shared file fault");
    check(close(fd) == 0, "close file fault mapping");
    check(unlink("smp-scale-file-fault") == 0, "unlink file fault mapping");
    printf("smp-scale-file-fault-ok pages=%u cpus=%#x\n",
           FILE_FAULT_PAGES, atomic_load_explicit(&file_fault_cpus, memory_order_relaxed));
    fflush(stdout);
}

static void run_group_exit(void)
{
    for (unsigned round = 0; round < GROUP_EXIT_ROUNDS; ++round) {
        int fds[2];
        check(pipe(fds) == 0, "group exit pipe");
        pid_t pid = fork();
        check(pid >= 0, "fork group exit workload");
        if (pid == 0) {
            atomic_store_explicit(&exit_ready, 0, memory_order_relaxed);
            for (unsigned i = 0; i < WORKERS; ++i) {
                pthread_t thread;
                check(pthread_create(&thread, NULL, exit_worker,
                                     (void *)(intptr_t)(i % 2 == 0 ? fds[0] : -1)) == 0,
                      "create group exit worker");
            }
            while (atomic_load_explicit(&exit_ready, memory_order_acquire) != WORKERS)
                sched_yield();
            _Exit(37);
        }
        close(fds[0]);
        close(fds[1]);
        int status;
        check(waitpid(pid, &status, 0) == pid && WIFEXITED(status) &&
              WEXITSTATUS(status) == 37, "group exit status");
    }
    printf("smp-scale-group-exit-ok rounds=%u\n", GROUP_EXIT_ROUNDS);
}

int main(void)
{
    unsigned long online = 0;
    check(syscall(SYS_sched_getaffinity, 0, sizeof(online), &online) == sizeof(online),
          "sched_getaffinity");
    // Keep this scalar on LA64: some libgcc builds use LSX in __popcountdi2
    // even when the test itself was compiled with -mno-lsx.
    unsigned count = 0;
    for (unsigned long mask = online; mask; mask >>= 1)
        count += mask & 1;
    check(count == 2 || count == 4 || count == 8, "expected CPU count");
    unsigned long expected = (1ul << count) - 1;
    check(online == expected, "online CPU mask");
    long pagesize = sysconf(_SC_PAGESIZE);
    check(pagesize > 0, "page size");
    page_size = (size_t)pagesize;

    struct timespec begin, processes_done, threads_done;
    check(clock_gettime(CLOCK_MONOTONIC, &begin) == 0, "clock_gettime");
    unsigned process_cpus = 0, cross_cpu = 0;
    for (unsigned round = 0; round < PROCESS_ROUNDS; ++round)
        run_process_round(round, &process_cpus, &cross_cpu);
    check(process_cpus == expected && cross_cpu > 0, "cross-CPU pipe and CoW coverage");
    check(clock_gettime(CLOCK_MONOTONIC, &processes_done) == 0, "clock_gettime");
    printf("smp-scale-process-ok rounds=%u forks=%u pipe_bytes=%u cpus=%#x cross_cpu=%u\n",
           PROCESS_ROUNDS, PROCESS_ROUNDS * WORKERS, PROCESS_ROUNDS * WORKERS * PIPE_BYTES,
           process_cpus, cross_cpu);
    fflush(stdout);

    for (unsigned round = 0; round < THREAD_ROUNDS; ++round)
        run_thread_round();
    unsigned observed = atomic_load_explicit(&thread_cpus, memory_order_relaxed);
    check(observed == expected, "pthread CPU coverage");
    check(clock_gettime(CLOCK_MONOTONIC, &threads_done) == 0, "clock_gettime");
    printf("smp-scale-pthread-ok rounds=%u threads=%u mutex_ops=%u cpus=%#x\n",
           THREAD_ROUNDS, THREAD_ROUNDS * WORKERS, THREAD_ROUNDS * WORKERS * ITERATIONS, observed);
    long pipe_ms = (processes_done.tv_sec - begin.tv_sec) * 1000
                 + (processes_done.tv_nsec - begin.tv_nsec) / 1000000;
    long pthread_ms = (threads_done.tv_sec - processes_done.tv_sec) * 1000
                    + (threads_done.tv_nsec - processes_done.tv_nsec) / 1000000;
    run_shootdown();
    run_file_mmap_fault();
    run_group_exit();
    printf("smp-scale-ok cores=%u pipe_cow_ms=%ld pthread_ms=%ld\n", count, pipe_ms, pthread_ms);
    return 0;
}
