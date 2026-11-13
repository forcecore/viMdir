// Test-only LD_PRELOAD gate: block one exact directory, never its contents.
// Real directory reads and PTY output remain independent ground truth.
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

DIR *opendir(const char *path) {
    DIR *(*real_opendir)(const char *) = dlsym(RTLD_NEXT, "opendir");
    const char *slow = getenv("VIMDIR_PROBE_SLOW_DIR");
    if (slow && strcmp(path, slow) == 0) {
        const char *entered = getenv("VIMDIR_PROBE_ENTERED");
        const char *release = getenv("VIMDIR_PROBE_RELEASE");
        int fd = open(entered, O_CREAT | O_WRONLY, 0600);
        if (fd < 0) abort();
        close(fd);
        struct timespec pause = { .tv_nsec = 10000000 };
        // Bound even a failed test: never leave a worker blocked indefinitely.
        for (int i = 0; i < 1000 && access(release, F_OK) != 0; ++i)
            nanosleep(&pause, NULL);
    }
    return real_opendir(path);
}
