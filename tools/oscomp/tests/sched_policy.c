#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_sched_setattr
#define SYS_sched_setattr 274
#endif
#ifndef SYS_sched_getattr
#define SYS_sched_getattr 275
#endif
#ifndef SYS_sched_rr_get_interval
#define SYS_sched_rr_get_interval 127
#endif

#define SCHED_FLAG_LATENCY_NICE 0x80

struct sched_attr {
	uint32_t size;
	uint32_t sched_policy;
	uint64_t sched_flags;
	int32_t sched_nice;
	uint32_t sched_priority;
	uint64_t sched_runtime;
	uint64_t sched_deadline;
	uint64_t sched_period;
	uint32_t sched_util_min;
	uint32_t sched_util_max;
	int32_t sched_latency_nice;
};

struct shared_state {
	volatile unsigned long long count[4];
	volatile int stop;
	volatile int child_policy;
};

static struct shared_state *shared;

static void check(int condition, const char *operation)
{
	if (!condition) {
		fprintf(stderr, "sched-policy: %s failed (errno=%d)\n", operation, errno);
		_exit(1);
	}
}

static void pin_cpu0(void)
{
	unsigned long mask = 1;
	check(syscall(SYS_sched_setaffinity, 0, sizeof(mask), &mask) == 0, "pin cpu0");
}

static long set_attr(pid_t tid, uint32_t policy, int32_t nice,
		     int32_t latency_nice, uint64_t runtime, uint64_t flags,
		     uint32_t size)
{
	struct sched_attr attr;
	memset(&attr, 0, sizeof(attr));
	attr.size = size;
	attr.sched_policy = policy;
	attr.sched_flags = flags;
	attr.sched_nice = nice;
	attr.sched_latency_nice = latency_nice;
	attr.sched_runtime = runtime;
	return syscall(SYS_sched_setattr, tid, &attr, 0);
}

static long get_attr(pid_t tid, struct sched_attr *attr, uint32_t size)
{
	memset(attr, 0, sizeof(*attr));
	return syscall(SYS_sched_getattr, tid, attr, size, 0);
}

static void nanosleep_ns(long seconds, long nanos)
{
	struct timespec req = {.tv_sec = seconds, .tv_nsec = nanos};
	check(nanosleep(&req, NULL) == 0, "nanosleep");
}

static void test_sched_attr(void)
{
	struct sched_attr attr;
	check(get_attr(0, &attr, sizeof(attr)) == 0, "getattr initial");
	check(attr.sched_policy == SCHED_OTHER, "initial policy is SCHED_OTHER");
	{
		struct timespec ts = {.tv_sec = -1, .tv_nsec = -1};
		check(syscall(SYS_sched_rr_get_interval, 0, &ts) == 0, "fair rr interval");
		check(ts.tv_sec == 0 && ts.tv_nsec == 0, "fair task has no rr quantum");
	}

	check(set_attr(0, SCHED_OTHER, 0, -7, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
	      "set latency_nice -7");
	check(get_attr(0, &attr, 60) == 0, "getattr latency_nice");
	check(attr.sched_latency_nice == -7, "latency_nice roundtrip");

	errno = 0;
	check(set_attr(0, SCHED_OTHER, 0, -21, 0, SCHED_FLAG_LATENCY_NICE, 60) == -1 &&
	      errno == EINVAL, "reject latency_nice -21");
	errno = 0;
	check(set_attr(0, SCHED_OTHER, 0, 20, 0, SCHED_FLAG_LATENCY_NICE, 60) == -1 &&
	      errno == EINVAL, "reject latency_nice 20");

	check(set_attr(0, SCHED_OTHER, 0, 0, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
	      "reset latency_nice");
	check(get_attr(0, &attr, 60) == 0 && attr.sched_latency_nice == 0,
	      "latency_nice reset");

	// A custom fair slice is accepted without privileges and visible through
	// sched_getattr and /proc/<pid>/sched.
	check(set_attr(0, SCHED_OTHER, 0, 0, 1000000, 0, 64) == 0, "set sched_runtime");
	check(get_attr(0, &attr, sizeof(attr)) == 0, "getattr sched_runtime");
	check(attr.sched_runtime == 1000000, "sched_runtime preserved");
	FILE *file = fopen("/proc/self/sched", "r");
	check(file != NULL, "open /proc/self/sched");
	char buf[512];
	size_t n = fread(buf, 1, sizeof(buf) - 1, file);
	check(fclose(file) == 0 && n > 0, "read /proc/self/sched");
	buf[n] = '\0';
	check(strstr(buf, "policy=0\n") != NULL, "proc sched policy");
	check(strstr(buf, "slice_raw_ticks=") != NULL, "proc sched slice");
	// Setting a negative latency_nice classifies this thread as Critical I/O.
	check(set_attr(0, SCHED_OTHER, 0, -5, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
	      "set critical latency_nice");
	FILE *qos = fopen("/proc/io_qos", "r");
	check(qos != NULL, "open /proc/io_qos");
	n = fread(buf, 1, sizeof(buf) - 1, qos);
	check(fclose(qos) == 0 && n > 0, "read /proc/io_qos");
	buf[n] = '\0';
	check(strstr(buf, "critical_requests=") != NULL, "proc io_qos critical counter");
	check(strstr(buf, "critical_max_request=65536\n") != NULL, "proc io_qos critical request cap");
	check(set_attr(0, SCHED_OTHER, 0, 0, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
	      "reset critical latency_nice");
	check(set_attr(0, SCHED_OTHER, 0, 0, 0, 0, 64) == 0, "clear sched_runtime");
	printf("sched-policy attr ok\n");
}

static void spinner(int index, uint32_t policy, int32_t nice)
{
	check(set_attr(0, policy, nice, 0, 0, 0, 64) == 0, "child set policy");
	long actual = syscall(SYS_sched_getscheduler, 0);
	shared->child_policy = (int)actual;
	while (!shared->stop) {
		shared->count[index]++;
	}
	_exit(0);
}

static void wait_children(pid_t *children, int number)
{
	for (int i = 0; i < number; ++i) {
		int status = 0;
		check(waitpid(children[i], &status, 0) == children[i] &&
		      WIFEXITED(status) && WEXITSTATUS(status) == 0,
		      "wait child");
	}
}

static void test_fair_shares(void)
{
	pid_t children[2];
	shared->stop = 0;
	for (int i = 0; i < 4; ++i)
		shared->count[i] = 0;
	children[0] = fork();
	check(children[0] >= 0, "fork nice0");
	if (children[0] == 0)
		spinner(0, SCHED_OTHER, 0);
	children[1] = fork();
	check(children[1] >= 0, "fork nice10");
	if (children[1] == 0)
		spinner(1, SCHED_OTHER, 10);
	nanosleep_ns(0, 200000000);
	unsigned long long begin0 = shared->count[0];
	unsigned long long begin1 = shared->count[1];
	nanosleep_ns(1, 0);
	unsigned long long done0 = shared->count[0] - begin0;
	unsigned long long done1 = shared->count[1] - begin1;
	shared->stop = 1;
	wait_children(children, 2);
	check(done0 > 0 && done1 > 0, "both nice children scheduled");
	check(done0 > done1 * 3, "nice 0 gets more CPU than nice 10");
	check(done0 < done1 * 40, "nice 0 does not starve nice 10");
	printf("sched-policy nice share ok (nice0=%llu nice10=%llu)\n", done0, done1);

	// SCHED_BATCH remains a fair task that makes progress.
	shared->stop = 0;
	shared->count[2] = 0;
	pid_t batch = fork();
	check(batch >= 0, "fork batch");
	if (batch == 0) {
		spinner(2, SCHED_BATCH, 0);
	}
	nanosleep_ns(0, 400000000);
	shared->stop = 1;
	int status = 0;
	check(waitpid(batch, &status, 0) == batch && WIFEXITED(status) &&
	      WEXITSTATUS(status) == 0, "wait batch");
	check(shared->count[2] > 0, "batch child ran");
	check(shared->child_policy == SCHED_BATCH, "batch policy visible");
	printf("sched-policy batch ok\n");

	// SCHED_IDLE runs only with spare CPU but is not starved out of existence
	// once the normal task blocks in waitpid.
	shared->stop = 0;
	shared->count[2] = 0;
	shared->count[3] = 0;
	pid_t normal = fork();
	check(normal >= 0, "fork idle normal");
	if (normal == 0)
		spinner(2, SCHED_OTHER, 0);
	pid_t idle = fork();
	check(idle >= 0, "fork idle");
	if (idle == 0)
		spinner(3, SCHED_IDLE, 0);
	nanosleep_ns(0, 200000000);
	begin0 = shared->count[2];
	begin1 = shared->count[3];
	nanosleep_ns(1, 0);
	done0 = shared->count[2] - begin0;
	done1 = shared->count[3] - begin1;
	shared->stop = 1;
	pid_t pair[2] = {normal, idle};
	wait_children(pair, 2);
	check(done0 > 0, "normal child ran against idle");
	check(done0 > done1 * 10, "idle child gets a small share");
	printf("sched-policy idle share ok (normal=%llu idle=%llu)\n", done0, done1);
}

static void rt_child(void)
{
	struct sched_attr attr;
	memset(&attr, 0, sizeof(attr));
	attr.size = 64;
	attr.sched_policy = SCHED_FIFO;
	attr.sched_priority = 10;
	long result = syscall(SYS_sched_setattr, 0, &attr, 0);
	if (result == -1 && errno == EPERM) {
		_exit(77);
	}
	check(result == 0, "child set SCHED_FIFO");
	check(syscall(SYS_sched_getscheduler, 0) == SCHED_FIFO, "FIFO visible");
	struct timespec start, now;
	check(clock_gettime(CLOCK_MONOTONIC, &start) == 0, "rt clock");
	volatile unsigned long spin = 0;
	do {
		spin++;
		check(clock_gettime(CLOCK_MONOTONIC, &now) == 0, "rt clock loop");
	} while ((now.tv_sec - start.tv_sec) * 1000000000L +
			 (now.tv_nsec - start.tv_nsec) < 200000000L);
	_exit(spin > 0 ? 0 : 1);
}

static void rr_child(void)
{
	struct sched_attr attr;
	memset(&attr, 0, sizeof(attr));
	attr.size = 64;
	attr.sched_policy = SCHED_RR;
	attr.sched_priority = 10;
	long result = syscall(SYS_sched_setattr, 0, &attr, 0);
	if (result == -1 && errno == EPERM) {
		_exit(77);
	}
	check(result == 0, "child set SCHED_RR");
	check(syscall(SYS_sched_getscheduler, 0) == SCHED_RR, "RR visible");
	struct timespec ts;
	check(syscall(SYS_sched_rr_get_interval, 0, &ts) == 0, "rr interval");
	check(ts.tv_sec == 0 && ts.tv_nsec == 100000000L, "rr quantum is 100ms");
	nanosleep_ns(0, 20000000);
	_exit(0);
}

static void test_rr_policy(void)
{
	pid_t child = fork();
	check(child >= 0, "fork rr");
	if (child == 0)
		rr_child();
	int status = 0;
	check(waitpid(child, &status, 0) == child, "wait rr");
	if (WIFEXITED(status) && WEXITSTATUS(status) == 77) {
		printf("sched-policy rr skipped (EPERM)\n");
		return;
	}
	check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "rr child succeeded");
	printf("sched-policy rr ok\n");
}

static void test_rt_policy(void)
{
	pid_t child = fork();
	check(child >= 0, "fork rt");
	if (child == 0)
		rt_child();
	int status = 0;
	check(waitpid(child, &status, 0) == child, "wait rt");
	if (WIFEXITED(status) && WEXITSTATUS(status) == 77) {
		printf("sched-policy rt skipped (EPERM)\n");
		return;
	}
	check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "rt child succeeded");
	printf("sched-policy rt ok\n");
}

int main(void)
{
	shared = mmap(NULL, sizeof(*shared), PROT_READ | PROT_WRITE,
		      MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	check(shared != MAP_FAILED, "mmap shared");
	memset(shared, 0, sizeof(*shared));
	pin_cpu0();
	test_sched_attr();
	test_fair_shares();
	test_rt_policy();
	test_rr_policy();
	printf("sched-policy-ok\n");
	return 0;
}
