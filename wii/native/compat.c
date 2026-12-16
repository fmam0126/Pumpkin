// OS probes pulled in by std and desktop-only code such as the plugin loader.
// Return the documented unsupported result so callers can take their fallback.
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>

extern int getrandom(void *, size_t, unsigned);
extern int abi_nanosleep(const void *, void *);

void *abi_dlsym(void *handle, const char *name) {
    (void)handle;
    if (!strcmp(name, "getrandom")) return (void *)getrandom;
    return NULL;
}

void *abi_dlopen(const char *name, int flags) { (void)name; (void)flags; return NULL; }
const char *abi_dlerror(void) { return "No dynamic libraries on Wii"; }
int abi_dl_iterate_phdr(void) { return 0; }
const char *abi_gnu_get_libc_version(void) { return "0.0"; }
unsigned long abi_getauxval(unsigned long tag) { (void)tag; errno = ENOENT; return 0; }
int abi_pthread_getattr_np(void) { return 38; }
int abi_pthread_setname_np(void) { return 38; }

int abi_pthread_attr_setstacksize(pthread_attr_t *attr, size_t size) {
    // A desktop worker normally reserves 2 MiB. All Wii stacks are physical.
    return pthread_attr_setstacksize(attr, size > 512 * 1024 ? 512 * 1024 : size);
}

int abi_sched_getaffinity(int pid, size_t len, void *mask) {
    (void)pid;
    if (len < sizeof(unsigned)) { errno = EINVAL; return -1; }
    memset(mask, 0, len);
    *(unsigned *)mask = 1;
    return 0;
}

int abi_clock_nanosleep(int id, int flags, const void *ts, void *left) {
    (void)id;
    if (flags) return 38;
    return abi_nanosleep(ts, left) ? errno : 0;
}

int abi_getaddrinfo(void) { return -2; }
void abi_freeaddrinfo(void *ptr) { (void)ptr; }
const char *abi_gai_strerror(int err) { (void)err; return "DNS unavailable on Wii"; }
void *abi_fdopendir(void) { errno = 38; return NULL; }
int abi_fdatasync(int fd) { return fsync(fd); }
unsigned abi_umask(unsigned mask) { (void)mask; return 0; }

// ENOSYS is 38 in the target ABI. In particular, std::fs::copy falls back to
// buffered file I/O when kernel-only copy operations are unavailable.
#define UNAVAILABLE(name) int abi_##name(void) { errno = 38; return -1; }
UNAVAILABLE(__res_init)
UNAVAILABLE(chown)
UNAVAILABLE(chroot)
UNAVAILABLE(dirfd)
UNAVAILABLE(dlclose)
UNAVAILABLE(fchmodat)
UNAVAILABLE(flock)
UNAVAILABLE(fstatat64)
UNAVAILABLE(inotify_add_watch)
UNAVAILABLE(inotify_init1)
UNAVAILABLE(inotify_rm_watch)
UNAVAILABLE(ioctl)
UNAVAILABLE(lchown)
UNAVAILABLE(linkat)
UNAVAILABLE(mkdirat)
UNAVAILABLE(mkfifo)
UNAVAILABLE(mmap64)
UNAVAILABLE(mprotect)
UNAVAILABLE(munmap)
UNAVAILABLE(openat)
UNAVAILABLE(openat64)
UNAVAILABLE(pause)
UNAVAILABLE(readlinkat)
UNAVAILABLE(renameat)
UNAVAILABLE(select)
UNAVAILABLE(sendfile64)
UNAVAILABLE(sigaction)
UNAVAILABLE(sigaltstack)
UNAVAILABLE(sigemptyset)
UNAVAILABLE(socketpair)
UNAVAILABLE(splice)
UNAVAILABLE(sysinfo)
UNAVAILABLE(tcgetattr)
UNAVAILABLE(tcsetattr)
UNAVAILABLE(uname)
UNAVAILABLE(unlinkat)
UNAVAILABLE(utimensat)
