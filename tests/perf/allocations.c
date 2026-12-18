// Counts the allocations of a program (LD_PRELOAD) for tests/perf/latency.py --allocations. Every process it is loaded
// into writes how often it called malloc and its relatives, how many bytes it asked for and how often it called free
// into $RI3_ALLOCATIONS/<pid>, which the benchmark reads before and after each operation. A fork that does not exec
// counts into its parent's file. Programs that bring their own malloc (Chromium) are not seen.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void __libc_free(void *);
extern void *__libc_memalign(size_t, size_t);
extern void *__libc_valloc(size_t);
extern void *__libc_pvalloc(size_t);

struct counts {
    char name[16];
    uint64_t allocs, bytes, frees;
};

static struct counts early, *counts = &early;

static inline void *counted(void *pointer, size_t size) {
    if (pointer) {
        __atomic_fetch_add(&counts->allocs, 1, __ATOMIC_RELAXED);
        __atomic_fetch_add(&counts->bytes, size, __ATOMIC_RELAXED);
    }
    return pointer;
}

void *malloc(size_t size) { return counted(__libc_malloc(size), size); }
void *calloc(size_t count, size_t size) { return counted(__libc_calloc(count, size), count * size); }
void *memalign(size_t alignment, size_t size) { return counted(__libc_memalign(alignment, size), size); }
void *aligned_alloc(size_t alignment, size_t size) { return counted(__libc_memalign(alignment, size), size); }
void *valloc(size_t size) { return counted(__libc_valloc(size), size); }
void *pvalloc(size_t size) { return counted(__libc_pvalloc(size), size); }

void *realloc(void *old, size_t size) {
    if (old && !size) {
        free(old);
        return NULL;
    }
    return counted(__libc_realloc(old, size), size);
}

int posix_memalign(void **out, size_t alignment, size_t size) {
    if (!alignment || alignment % sizeof(void *) || (alignment & (alignment - 1)))
        return EINVAL;
    void *pointer = counted(__libc_memalign(alignment, size), size);
    if (!pointer)
        return ENOMEM;
    *out = pointer;
    return 0;
}

void free(void *pointer) {
    if (pointer)
        __atomic_fetch_add(&counts->frees, 1, __ATOMIC_RELAXED);
    __libc_free(pointer);
}

__attribute__((constructor)) static void start(void) {
    const char *directory = getenv("RI3_ALLOCATIONS");
    if (!directory)
        return;
    char path[4096];
    snprintf(path, sizeof path, "%s/%d", directory, getpid());
    // After an exec the process starts again: the program before it (taskset, a shell) is gone.
    int file = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (file < 0)
        return;
    struct counts *shared = MAP_FAILED;
    if (ftruncate(file, sizeof *shared) == 0)
        shared = mmap(NULL, sizeof *shared, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    close(file);
    if (shared == MAP_FAILED)
        return;
    int comm = open("/proc/self/comm", O_RDONLY | O_CLOEXEC);
    if (comm >= 0) {
        ssize_t length = read(comm, shared->name, sizeof shared->name - 1);
        if (length > 0 && shared->name[length - 1] == '\n')
            shared->name[length - 1] = 0;
        close(comm);
    }
    shared->allocs = early.allocs;
    shared->bytes = early.bytes;
    shared->frees = early.frees;
    counts = shared;
}
