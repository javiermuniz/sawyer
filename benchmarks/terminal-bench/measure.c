// Run only as the init process in a new, private PID and cgroup namespace.
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void fail(const char *operation) {
    perror(operation);
    exit(125);
}

static long long now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) fail("clock_gettime");
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static long long peak(void) {
    long long bytes;
    FILE *file = fopen("/sys/fs/cgroup/memory.peak", "r");
    if (!file || fscanf(file, "%lld", &bytes) != 1) fail("memory.peak");
    fclose(file);
    return bytes;
}

static long long oom_kills(void) {
    char line[256];
    long long count = -1;
    FILE *file = fopen("/sys/fs/cgroup/memory.events", "r");
    if (!file) fail("memory.events");
    while (fgets(line, sizeof(line), file)) {
        if (sscanf(line, "oom_kill %lld", &count) == 1) break;
    }
    fclose(file);
    if (count < 0) fail("oom_kill");
    return count;
}

int main(int argc, char **argv) {
    if (getpid() != 1 || argc < 3) return 125;
    int timeout_ms = atoi(argv[1]);
    if (timeout_ms < 1) return 125;
    long long initial = peak(), kills = oom_kills();
    long long start = now(), deadline = start + timeout_ms * 1000000LL;
    pid_t child = fork();
    if (child < 0) fail("fork");
    if (!child) {
        if (setsid() < 0) fail("setsid");
        execvp(argv[2], argv + 2);
        fail("execvp");
    }
    struct pollfd fd = {.fd = syscall(SYS_pidfd_open, child, 0), .events = POLLIN};
    if (fd.fd < 0) fail("pidfd_open");
    char path[64];
    snprintf(path, sizeof(path), "/proc/%d/status", child);
    int timed_out = 0, status;
    for (;;) {
        long long remaining = deadline - now();
        if (remaining <= 0) {
            timed_out = 1;
            if (kill(child, SIGKILL) && errno != ESRCH) fail("kill");
            break;
        }
        int result = poll(&fd, 1, remaining > 50000000 ? 50 : (int)((remaining + 999999) / 1000000));
        if (result < 0 && errno != EINTR) fail("poll");
        if (result > 0) break;
        FILE *file = fopen(path, "r");
        if (!file) continue;
        char line[256];
        long long kib;
        while (fgets(line, sizeof(line), file)) {
            if (sscanf(line, "VmRSS: %lld kB", &kib) == 1) {
                fprintf(stderr, "\nBENCH_RSS %lld %lld\n", now() - start, kib * 1024);
                break;
            }
        }
        fclose(file);
    }
    if (waitpid(child, &status, 0) < 0) fail("waitpid");
    long long elapsed = now() - start;
    // Stop the process group. PID 1 exit also terminates detached descendants.
    if (kill(-child, SIGKILL) && errno != ESRCH) fail("killpg");
    int code = WIFSIGNALED(status) ? 128 + WTERMSIG(status) : WEXITSTATUS(status);
    fprintf(stderr, "\nBENCH_END %lld %lld %lld %lld %d %d\n", elapsed, peak(), initial,
            oom_kills() - kills, code, timed_out);
    return 0;
}
