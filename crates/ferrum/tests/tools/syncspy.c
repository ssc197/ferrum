// LD_PRELOAD shim: logs fsync / fdatasync / rename / unlink / mkdir / rmdir with a
// monotonic timestamp and the fd's path to $SYNCSPY_LOG (one line per call).
// Build: gcc -shared -fPIC -O2 -o syncspy.so syncspy.c -ldl
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static void logline(const char *what, const char *a, const char *b, int rc) {
    const char *p = getenv("SYNCSPY_LOG");
    if (!p) return;
    int fd = open(p, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (fd < 0) return;
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    char line[4600];
    int n = snprintf(line, sizeof line, "%ld.%06ld %s rc=%d %s %s\n", (long)ts.tv_sec, ts.tv_nsec / 1000, what, rc, a ? a : "", b ? b : "");
    if (n > 0 && write(fd, line, n > (int)sizeof line ? (int)sizeof line : n) < 0) { /* best effort */ }
    close(fd);
}

static void fdpath(int fd, char *out, size_t n) {
    char l[64];
    snprintf(l, sizeof l, "/proc/self/fd/%d", fd);
    ssize_t k = readlink(l, out, n - 1);
    out[k > 0 ? k : 0] = 0;
}

int fsync(int fd) {
    static int (*real)(int);
    if (!real) real = dlsym(RTLD_NEXT, "fsync");
    int rc = real(fd);
    char p[4096];
    fdpath(fd, p, sizeof p);
    logline("fsync", p, NULL, rc);
    return rc;
}

int fdatasync(int fd) {
    static int (*real)(int);
    if (!real) real = dlsym(RTLD_NEXT, "fdatasync");
    int rc = real(fd);
    char p[4096];
    fdpath(fd, p, sizeof p);
    logline("fdatasync", p, NULL, rc);
    return rc;
}

int rename(const char *a, const char *b) {
    static int (*real)(const char *, const char *);
    if (!real) real = dlsym(RTLD_NEXT, "rename");
    int rc = real(a, b);
    logline("rename", a, b, rc);
    return rc;
}

int mkdir(const char *a, mode_t m) {
    static int (*real)(const char *, mode_t);
    if (!real) real = dlsym(RTLD_NEXT, "mkdir");
    int rc = real(a, m);
    logline("mkdir", a, NULL, rc);
    return rc;
}

int rmdir(const char *a) {
    static int (*real)(const char *);
    if (!real) real = dlsym(RTLD_NEXT, "rmdir");
    int rc = real(a);
    logline("rmdir", a, NULL, rc);
    return rc;
}

int unlink(const char *a) {
    static int (*real)(const char *);
    if (!real) real = dlsym(RTLD_NEXT, "unlink");
    int rc = real(a);
    logline("unlink", a, NULL, rc);
    return rc;
}
