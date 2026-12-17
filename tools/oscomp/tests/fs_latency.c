#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef SYS_fsync
#define SYS_fsync 82
#endif

#define PROC_PATH "/proc/fs_latency"
#define FIXTURE_PATH "/latency.bin"
#define FIXTURE_SIZE (512 * 1024)
#define CHUNK_SIZE (64 * 1024)
#define PROBE_PATH "/fsync_probe"
#define PROBE_SIZE (64 * 1024)
#define PROC_BUF_SIZE 16384

static void check(int condition, const char *operation)
{
	if (!condition) {
		fprintf(stderr, "fs-latency: %s failed (errno=%d)\n", operation, errno);
		_exit(1);
	}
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

static unsigned long long parse_count(const char *buf, const char *name)
{
	char key[64];
	snprintf(key, sizeof(key), "%s count=", name);
	const char *p = strstr(buf, key);
	if (!p)
		return ULLONG_MAX;
	p += strlen(key);
	char *end = NULL;
	unsigned long long value = strtoull(p, &end, 10);
	return end == p ? ULLONG_MAX : value;
}

static void check_category(const char *buf, const char *name)
{
	char key[64];
	snprintf(key, sizeof(key), "%s count=", name);
	check(strstr(buf, key) != NULL, name);
}

static void read_fixture(void)
{
	static unsigned char chunk[CHUNK_SIZE];
	int fd = open(FIXTURE_PATH, O_RDONLY);
	check(fd >= 0, "open /latency.bin");
	size_t total = 0;
	for (;;) {
		ssize_t n = read(fd, chunk, sizeof(chunk));
		if (n < 0)
			check(0, "read /latency.bin");
		if (n == 0)
			break;
		total += (size_t)n;
	}
	check(close(fd) == 0, "close /latency.bin");
	check(total == FIXTURE_SIZE, "read /latency.bin size");
}

static void write_and_fsync_probe(void)
{
	static unsigned char block[4096];
	memset(block, 0x5a, sizeof(block));
	int fd = open(PROBE_PATH, O_CREAT | O_RDWR | O_TRUNC, 0644);
	check(fd >= 0, "create /fsync_probe");
	size_t written = 0;
	while (written < PROBE_SIZE) {
		size_t want = PROBE_SIZE - written;
		if (want > sizeof(block))
			want = sizeof(block);
		ssize_t n = write(fd, block, want);
		if (n <= 0)
			check(0, "write /fsync_probe");
		written += (size_t)n;
	}
	check(syscall(SYS_fsync, fd) == 0, "fsync /fsync_probe");
	check(close(fd) == 0, "close /fsync_probe");
}

int main(void)
{
	static char before[PROC_BUF_SIZE];
	static char after_load[PROC_BUF_SIZE];
	static char after_fsync[PROC_BUF_SIZE];

	check(read_proc(PROC_PATH, before, sizeof(before)) > 0, "read /proc/fs_latency");
	const char *categories[4] = {"block_queue", "page_load", "fsync", "dirty_throttle"};
	for (int i = 0; i < 4; ++i)
		check_category(before, categories[i]);
	check(strstr(before, "enabled=") != NULL, "proc enabled field");

	unsigned long long page_before = parse_count(before, "page_load");
	unsigned long long block_before = parse_count(before, "block_queue");
	check(page_before != ULLONG_MAX, "parse page_load before");
	check(block_before != ULLONG_MAX, "parse block_queue before");

	read_fixture();

	check(read_proc(PROC_PATH, after_load, sizeof(after_load)) > 0,
	      "read /proc/fs_latency after file load");
	unsigned long long page_after = parse_count(after_load, "page_load");
	unsigned long long block_after = parse_count(after_load, "block_queue");
	check(page_after != ULLONG_MAX, "parse page_load after");
	check(block_after != ULLONG_MAX, "parse block_queue after");
	check(page_after > page_before, "page_load count increased");
	check(block_after > block_before, "block_queue count increased");

	unsigned long long fsync_before = parse_count(after_load, "fsync");
	check(fsync_before != ULLONG_MAX, "parse fsync before");

	write_and_fsync_probe();

	check(read_proc(PROC_PATH, after_fsync, sizeof(after_fsync)) > 0,
	      "read /proc/fs_latency after fsync");
	unsigned long long fsync_after = parse_count(after_fsync, "fsync");
	check(fsync_after != ULLONG_MAX, "parse fsync after");
	check(fsync_after > fsync_before, "fsync count increased");
	check(parse_count(after_fsync, "dirty_throttle") != ULLONG_MAX,
	      "dirty_throttle key present");

	printf("fs-latency page_load %llu -> %llu, block_queue %llu -> %llu, fsync %llu -> %llu\n",
	       page_before, page_after, block_before, block_after, fsync_before, fsync_after);
	const char *lines[4] = {"block_queue count=", "page_load count=", "fsync count=",
				"dirty_throttle count="};
	for (int i = 0; i < 4; ++i) {
		const char *line = strstr(after_fsync, lines[i]);
		check(line != NULL, "final proc line");
		const char *end = strchr(line, '\n');
		check(end != NULL, "final proc line end");
		char copy[256];
		size_t len = (size_t)(end - line);
		if (len >= sizeof(copy))
			len = sizeof(copy) - 1;
		memcpy(copy, line, len);
		copy[len] = '\0';
		printf("fs-latency proc %s\n", copy);
	}
	printf("fs-latency-ok\n");
	return 0;
}
