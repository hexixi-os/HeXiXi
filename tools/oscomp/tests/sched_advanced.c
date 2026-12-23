#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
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

#define SCHED_GROUP 1050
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
	volatile unsigned long long count[8];
	volatile int stop;
	volatile long long group_result;
};

static struct shared_state *shared;

static void check(int condition, const char *operation)
{
	if (!condition) {
		fprintf(stderr, "sched-advanced: %s failed (errno=%d)\n", operation, errno);
		_exit(1);
	}
}

static void pin_cpu0(void)
{
	unsigned long mask = 1;
	check(syscall(SYS_sched_setaffinity, 0, sizeof(mask), &mask) == 0, "pin cpu0");
}

static void sleep_ms(long ms)
{
	struct timespec req = {.tv_sec = ms / 1000, .tv_nsec = (ms % 1000) * 1000000L};
	while (nanosleep(&req, &req) == -1 && errno == EINTR) {
	}
}

static long long elapsed_ns(struct timespec a, struct timespec b)
{
	return (long long)(b.tv_sec - a.tv_sec) * 1000000000LL +
	       (long long)(b.tv_nsec - a.tv_nsec);
}

static long set_attr(pid_t tid, uint32_t policy, uint32_t priority, int32_t nice,
		     int32_t latency_nice, uint64_t runtime, uint64_t deadline,
		     uint64_t period, uint64_t flags, uint32_t size)
{
	struct sched_attr attr;
	memset(&attr, 0, sizeof(attr));
	attr.size = size;
	attr.sched_policy = policy;
	attr.sched_priority = priority;
	attr.sched_nice = nice;
	attr.sched_latency_nice = latency_nice;
	attr.sched_runtime = runtime;
	attr.sched_deadline = deadline;
	attr.sched_period = period;
	attr.sched_flags = flags;
	return syscall(SYS_sched_setattr, tid, &attr, 0);
}

static size_t read_proc(const char *path, char *buf, size_t size)
{
	FILE *file = fopen(path, "r");
	if (!file)
		return 0;
	size_t n = fread(buf, 1, size - 1, file);
	fclose(file);
	buf[n] = '\0';
	return n;
}

static unsigned long long parse_value(const char *buf, const char *key)
{
	const char *p = strstr(buf, key);
	if (!p)
		return ULLONG_MAX;
	p += strlen(key);
	char *end = NULL;
	unsigned long long value = strtoull(p, &end, 10);
	return end == p ? ULLONG_MAX : value;
}

static int write_proc(const char *path, const char *text)
{
	int fd = open(path, O_WRONLY);
	if (fd < 0)
		return -1;
	ssize_t written = write(fd, text, strlen(text));
	int saved = errno;
	close(fd);
	if (written != (ssize_t)strlen(text)) {
		errno = written < 0 ? saved : EIO;
		return -1;
	}
	return 0;
}

static unsigned long long proc_number(const char *path, const char *key)
{
	char buf[4096];
	if (read_proc(path, buf, sizeof(buf)) == 0)
		return ULLONG_MAX;
	return parse_value(buf, key);
}

static int online_cpus(void)
{
	char buf[4096];
	if (read_proc("/proc/schedstat", buf, sizeof(buf)) == 0)
		return 1;
	int cpus = 0;
	for (char *line = strtok(buf, "\n"); line; line = strtok(NULL, "\n")) {
		if (strncmp(line, "cpu", 3) == 0)
			cpus++;
	}
	return cpus > 0 ? cpus : 1;
}

static void spinner(int index)
{
	pin_cpu0();
	while (!shared->stop)
		shared->count[index]++;
	_exit(0);
}

static pid_t spawn_spinner(int index)
{
	pid_t pid = fork();
	check(pid >= 0, "fork spinner");
	if (pid == 0)
		spinner(index);
	return pid;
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

static void test_subtick(void)
{
	char buf[1024];
	check(read_proc("/proc/self/sched", buf, sizeof(buf)) > 0, "read /proc/self/sched");
	unsigned long long base = parse_value(buf, "slice_raw_ticks=");
	check(base != ULLONG_MAX && base > 0, "default slice");
	check(set_attr(0, SCHED_OTHER, 0, 0, 0, 200000, 0, 0, 0, 64) == 0,
	      "set 200us sched_runtime");
	check(read_proc("/proc/self/sched", buf, sizeof(buf)) > 0, "read /proc/self/sched 2");
	unsigned long long sub = parse_value(buf, "slice_raw_ticks=");
	check(sub != ULLONG_MAX && sub > 0 && sub * 10 < base,
	      "sub-tick slice is represented in raw ticks");
	check(set_attr(0, SCHED_OTHER, 0, 0, 0, 0, 0, 0, 0, 64) == 0,
	      "clear sched_runtime");
	printf("sched-advanced subtick ok (default=%llu sub=%llu)\n", base, sub);
}

static void test_cbs(void)
{
	shared->stop = 0;
	pid_t child = spawn_spinner(0);
	sleep_ms(300);
	unsigned long long before = shared->count[0];
	sleep_ms(1000);
	unsigned long long normal_delta = shared->count[0] - before;
	check(normal_delta > 0, "normal spinner ran");

	check(set_attr(child, 6, 0, 0, 0, 20000000, 50000000, 100000000, 0, 64) == 0,
	      "set child SCHED_DEADLINE");
	sleep_ms(300);
	before = shared->count[0];
	sleep_ms(1000);
	unsigned long long dl_delta = shared->count[0] - before;
	check(dl_delta > 0, "deadline spinner ran");
	check(dl_delta * 20 > normal_delta, "deadline utilisation not too low");
	check(dl_delta * 2 < normal_delta, "deadline utilisation capped");

	int cpus = online_cpus();
	if (cpus == 1) {
		errno = 0;
		long result = set_attr(0, 6, 0, 0, 0, 90000000, 100000000, 100000000, 0, 64);
		check(result == -1 && errno == EBUSY,
		      "deadline admission rejects over-utilisation");
	}
	check(set_attr(child, 0, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "reset child normal");
	shared->stop = 1;
	wait_children(&child, 1);
	shared->stop = 0;

	if (cpus == 1) {
		check(set_attr(0, 6, 0, 0, 0, 90000000, 100000000, 100000000, 0, 64) == 0,
		      "deadline admission released after task exit");
		check(set_attr(0, 0, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "reset parent normal");
	}
	printf("sched-advanced cbs ok (normal=%llu deadline=%llu cpus=%d)\n",
	       normal_delta, dl_delta, cpus);
}

static void rt_phase(long milliseconds, unsigned long long *spin_out,
		     unsigned long long *child_out)
{
	shared->stop = 0;
	pid_t child = spawn_spinner(0);
	sleep_ms(200);
	unsigned long long child_before = shared->count[0];
	check(set_attr(0, 1, 10, 0, 0, 0, 0, 0, 0, 64) == 0, "self SCHED_FIFO");
	struct timespec start, now;
	check(clock_gettime(CLOCK_MONOTONIC, &start) == 0, "rt clock start");
	unsigned long long spin = 0;
	do {
		for (int i = 0; i < 4096; ++i)
			spin++;
		check(clock_gettime(CLOCK_MONOTONIC, &now) == 0, "rt clock loop");
	} while (elapsed_ns(start, now) < milliseconds * 1000000LL);
	*child_out = shared->count[0] - child_before;
	*spin_out = spin;
	check(set_attr(0, 0, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "reset self normal");
	shared->stop = 1;
	wait_children(&child, 1);
	shared->stop = 0;
}

static void rt_starve_phase(long milliseconds, unsigned long long *spin_out,
			    unsigned long long *child_out)
{
	shared->stop = 0;
	check(set_attr(0, 1, 10, 0, 0, 0, 0, 0, 0, 64) == 0, "self SCHED_FIFO before fork");
	pid_t child = fork();
	check(child >= 0, "fork starved spinner");
	if (child == 0)
		spinner(0);
	unsigned long long before = shared->count[0];
	struct timespec start, now;
	check(clock_gettime(CLOCK_MONOTONIC, &start) == 0, "starve clock start");
	unsigned long long spin = 0;
	do {
		for (int i = 0; i < 4096; ++i)
			spin++;
		check(clock_gettime(CLOCK_MONOTONIC, &now) == 0, "starve clock loop");
	} while (elapsed_ns(start, now) < milliseconds * 1000000LL);
	*child_out = shared->count[0] - before;
	*spin_out = spin;
	check(set_attr(0, 0, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "reset self normal");
	shared->stop = 1;
	wait_children(&child, 1);
	shared->stop = 0;
}

static void test_rt_throttle(void)
{
	unsigned long long spin = 0, child_delta = 0;
	rt_phase(1500, &spin, &child_delta);
	check(child_delta > 0, "fair child ran during RT throttling");
	check(child_delta * 4 < spin, "RT throttling still leaves most CPU to RT");
	printf("sched-advanced rt-throttle ok (rt=%llu fair=%llu)\n", spin, child_delta);
}

static void test_rt_tunables(void)
{
	check(proc_number("/proc/sys/kernel/sched_rt_runtime_us", "") == 950000,
	      "default rt runtime");
	check(proc_number("/proc/sys/kernel/sched_rt_period_us", "") == 1000000,
	      "default rt period");

	errno = 0;
	check(write_proc("/proc/sys/kernel/sched_rt_runtime_us", "2000000") == -1 &&
		      errno == EINVAL,
	      "runtime above period rejected");
	errno = 0;
	check(write_proc("/proc/sys/kernel/sched_rt_period_us", "0") == -1 && errno == EINVAL,
	      "zero period rejected");
	check(proc_number("/proc/sys/kernel/sched_rt_runtime_us", "") == 950000,
	      "rejected write leaves runtime unchanged");
	check(proc_number("/proc/sys/kernel/sched_rt_period_us", "") == 1000000,
	      "rejected write leaves period unchanged");

	check(write_proc("/proc/sys/kernel/sched_rt_runtime_us", "-1\n") == 0,
	      "disable rt throttling");
	check(proc_number("/proc/sys/kernel/sched_rt_runtime_us", "") ==
		      (unsigned long long)-1,
	      "runtime -1 readable");
	unsigned long long spin = 0, starved = 0, child_delta = 0;
	rt_starve_phase(500, &spin, &starved);
	check(starved * 100 < spin, "runtime -1 lets RT starve fair tasks");

	check(write_proc("/proc/sys/kernel/sched_rt_runtime_us", "50000\n") == 0,
	      "set 5% rt runtime");
	check(proc_number("/proc/sys/kernel/sched_rt_runtime_us", "") == 50000,
	      "runtime 5% readable");
	rt_phase(1000, &spin, &child_delta);
	check(child_delta > spin, "5% rt quota leaves most CPU to fair tasks");

	check(write_proc("/proc/sys/kernel/sched_rt_period_us", "2000000\n") == 0,
	      "set 2s rt period");
	check(proc_number("/proc/sys/kernel/sched_rt_period_us", "") == 2000000,
	      "period readable");
	check(write_proc("/proc/sys/kernel/sched_rt_period_us", "1000000\n") == 0,
	      "restore 1s rt period");
	check(write_proc("/proc/sys/kernel/sched_rt_runtime_us", "950000\n") == 0,
	      "restore rt runtime");
	check(proc_number("/proc/sys/kernel/sched_rt_runtime_us", "") == 950000,
	      "runtime restored");
	check(proc_number("/proc/sys/kernel/sched_rt_period_us", "") == 1000000,
	      "period restored");
	printf("sched-advanced rt-tunables ok (starved=%llu fair_at_5pct=%llu rt=%llu)\n",
	       starved, child_delta, spin);
}

static long group_op(int op, unsigned long a, unsigned long b)
{
	return syscall(SCHED_GROUP, op, a, b, 0, 0, 0);
}

static void test_groups(void)
{
	long g1 = group_op(0, 100, 0);
	check(g1 > 0, "create group g1");
	long g2 = group_op(0, 400, 0);
	check(g2 > 0, "create group g2");

	check(group_op(1, 0, g1) == 0, "attach self to g1");
	pid_t inherit = fork();
	check(inherit >= 0, "fork group inherit");
	if (inherit == 0) {
		shared->group_result = group_op(4, 0, 0);
		_exit(0);
	}
	wait_children(&inherit, 1);
	check(shared->group_result == g1, "group inherited on fork");
	errno = 0;
	check(group_op(3, g1, 0) == -1 && errno == EBUSY, "destroy busy group");
	check(group_op(1, 0, 0) == 0, "attach self back to root");

	shared->stop = 0;
	pid_t children[2];
	children[0] = spawn_spinner(1);
	children[1] = spawn_spinner(2);
	check(group_op(1, children[0], g1) == 0, "attach child1 to g1");
	check(group_op(1, children[1], g2) == 0, "attach child2 to g2");
	check(group_op(4, children[0], 0) == g1, "get child1 group");
	check(group_op(4, children[1], 0) == g2, "get child2 group");

	char path[64];
	char buf[4096];
	snprintf(path, sizeof(path), "/proc/%d/sched", (int)children[0]);
	check(read_proc(path, buf, sizeof(buf)) > 0, "read child sched");
	snprintf(path, sizeof(path), "sched_group=%ld\n", g1);
	check(strstr(buf, path) != NULL, "proc sched reports group");
	check(read_proc("/proc/sched_groups", buf, sizeof(buf)) > 0, "read /proc/sched_groups");
	snprintf(path, sizeof(path), "group=%ld weight=100 members=1\n", g1);
	check(strstr(buf, path) != NULL, "proc sched_groups reports g1");
	snprintf(path, sizeof(path), "group=%ld weight=400 members=1\n", g2);
	check(strstr(buf, path) != NULL, "proc sched_groups reports g2");

	sleep_ms(300);
	unsigned long long b1 = shared->count[1], b2 = shared->count[2];
	sleep_ms(1000);
	unsigned long long d1 = shared->count[1] - b1;
	unsigned long long d2 = shared->count[2] - b2;
	check(d1 > 0 && d2 > 0, "group spinners ran");
	check(d2 > d1 * 2 && d2 < d1 * 8, "group weight 1:4 ratio");
	unsigned long long first_g1 = d1, first_g2 = d2;
	check(group_op(2, g1, 400) == 0, "set g1 weight 400");
	check(group_op(2, g2, 100) == 0, "set g2 weight 100");
	sleep_ms(200);
	b1 = shared->count[1];
	b2 = shared->count[2];
	sleep_ms(1000);
	d1 = shared->count[1] - b1;
	d2 = shared->count[2] - b2;
	check(d1 > d2 * 2 && d1 < d2 * 8, "group weight swap 4:1 ratio");
	shared->stop = 1;
	wait_children(children, 2);
	shared->stop = 0;
	check(group_op(3, g1, 0) == 0, "destroy g1 after exit");
	check(group_op(3, g2, 0) == 0, "destroy g2 after exit");
	printf("sched-advanced groups ok (g2/g1=%llu/%llu swapped_g1/g2=%llu/%llu)\n",
	       first_g2, first_g1, d1, d2);
}

static void test_latency(void)
{
	shared->stop = 0;
	pid_t critical = fork();
	check(critical >= 0, "fork critical");
	if (critical == 0) {
		pin_cpu0();
		check(set_attr(0, 0, 0, 0, -20, 0, 0, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
		      "child critical latency_nice");
		while (!shared->stop)
			shared->count[4]++;
		_exit(0);
	}
	pid_t background = fork();
	check(background >= 0, "fork background");
	if (background == 0) {
		pin_cpu0();
		check(set_attr(0, 3, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "child SCHED_BATCH");
		while (!shared->stop)
			shared->count[5]++;
		_exit(0);
	}
	pid_t normal = spawn_spinner(6);
	sleep_ms(600);
	shared->stop = 1;
	pid_t all[3] = {critical, background, normal};
	wait_children(all, 3);
	shared->stop = 0;

	char buf[8192];
	check(read_proc("/proc/sched_latency", buf, sizeof(buf)) > 0, "read /proc/sched_latency");
	const char *names[3] = {"critical", "normal", "background"};
	for (int i = 0; i < 3; ++i) {
		char key[64];
		snprintf(key, sizeof(key), "%s count=", names[i]);
		unsigned long long count = parse_value(buf, key);
		check(count != ULLONG_MAX && count > 0, "per-class latency count");
		char *line = strstr(buf, names[i]);
		check(line != NULL, "latency line");
		char *end = strchr(line, '\n');
		*end = '\0';
		printf("sched-advanced latency %s\n", line);
		*end = '\n';
	}
}

static void critical_spin(void)
{
	pin_cpu0();
	check(set_attr(0, 0, 0, 0, -20, 0, 0, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
	      "critical spinner latency_nice");
	while (!shared->stop)
		shared->count[7]++;
	_exit(0);
}

static void run_critical_pair(long milliseconds)
{
	shared->stop = 0;
	pid_t first = fork();
	check(first >= 0, "fork critical pair 1");
	if (first == 0)
		critical_spin();
	pid_t second = fork();
	check(second >= 0, "fork critical pair 2");
	if (second == 0)
		critical_spin();
	sleep_ms(milliseconds);
	shared->stop = 1;
	pid_t all[2] = {first, second};
	wait_children(all, 2);
	shared->stop = 0;
}

static void test_latency_toggle(void)
{
	check(proc_number("/proc/sys/kernel/sched_latency_stats", "") == 1,
	      "latency stats enabled by default");
	errno = 0;
	check(write_proc("/proc/sys/kernel/sched_latency_stats", "2") == -1 &&
		      errno == EINVAL,
	      "invalid latency stats value rejected");
	check(write_proc("/proc/sys/kernel/sched_latency_stats", "0\n") == 0,
	      "disable latency stats");
	check(proc_number("/proc/sys/kernel/sched_latency_stats", "") == 0,
	      "latency stats disabled readable");
	unsigned long long off_before = proc_number("/proc/sched_latency", "critical count=");
	check(off_before != ULLONG_MAX, "read critical count");
	run_critical_pair(250);
	unsigned long long off_after = proc_number("/proc/sched_latency", "critical count=");
	check(off_after == off_before, "disabled histogram records nothing");

	check(write_proc("/proc/sys/kernel/sched_latency_stats", "1\n") == 0,
	      "re-enable latency stats");
	run_critical_pair(250);
	unsigned long long on_after = proc_number("/proc/sched_latency", "critical count=");
	check(on_after > off_after, "enabled histogram records waits");
	printf("sched-advanced latency-toggle ok (disabled=%llu enabled=%llu)\n",
	       off_after, on_after);
}

static void bench_latency(int seconds)
{
	shared->stop = 0;
	pid_t background[2], normal[2], critical[2];
	for (int i = 0; i < 2; ++i) {
		background[i] = fork();
		check(background[i] >= 0, "bench fork background");
		if (background[i] == 0) {
			pin_cpu0();
			check(set_attr(0, 3, 0, 0, 0, 0, 0, 0, 0, 64) == 0, "bench batch");
			while (!shared->stop)
				shared->count[0]++;
			_exit(0);
		}
		normal[i] = spawn_spinner(1 + i);
		critical[i] = fork();
		check(critical[i] >= 0, "bench fork critical");
		if (critical[i] == 0) {
			pin_cpu0();
			check(set_attr(0, 0, 0, 0, -20, 0, 0, 0, SCHED_FLAG_LATENCY_NICE, 60) == 0,
			      "bench critical");
			while (!shared->stop)
				shared->count[3 + i]++;
			_exit(0);
		}
	}
	sleep_ms(seconds * 1000L);
	shared->stop = 1;
	pid_t all[6];
	for (int i = 0; i < 2; ++i) {
		all[i * 3] = background[i];
		all[i * 3 + 1] = normal[i];
		all[i * 3 + 2] = critical[i];
	}
	wait_children(all, 6);
	shared->stop = 0;

	char buf[8192];
	check(read_proc("/proc/sched_latency", buf, sizeof(buf)) > 0, "bench read latency");
	const char *names[3] = {"critical", "normal", "background"};
	for (int i = 0; i < 3; ++i) {
		char *line = strstr(buf, names[i]);
		check(line != NULL, "bench latency line");
		char *end = strchr(line, '\n');
		*end = '\0';
		printf("BENCH %s\n", line);
		*end = '\n';
	}
}

#ifndef BENCH_SECONDS_DEFAULT
#define BENCH_SECONDS_DEFAULT 5
#endif

#ifdef BENCH_ONLY
int main(void)
{
	shared = mmap(NULL, sizeof(*shared), PROT_READ | PROT_WRITE,
		      MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	check(shared != MAP_FAILED, "mmap shared");
	memset(shared, 0, sizeof(*shared));
	pin_cpu0();
	bench_latency(BENCH_SECONDS_DEFAULT);
	printf("sched-advanced-bench-ok\n");
	return 0;
}
#else
int main(int argc, char **argv)
{
	shared = mmap(NULL, sizeof(*shared), PROT_READ | PROT_WRITE,
		      MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	check(shared != MAP_FAILED, "mmap shared");
	memset(shared, 0, sizeof(*shared));
	pin_cpu0();
	if (argc > 1 && strcmp(argv[1], "bench") == 0) {
		int seconds = argc > 2 ? atoi(argv[2]) : BENCH_SECONDS_DEFAULT;
		bench_latency(seconds);
		printf("sched-advanced-bench-ok\n");
		return 0;
	}
	test_subtick();
	test_cbs();
	test_rt_throttle();
	test_rt_tunables();
	test_groups();
	test_latency();
	test_latency_toggle();
	printf("sched-advanced-ok\n");
	return 0;
}
#endif
